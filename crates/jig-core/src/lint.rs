//! Everything that can be checked about a suite without a cluster, reported all at once.
//!
//! Walks every case and collects, where `jig render` validates one case and stops at the first
//! problem.
//!
//! Structural only. Whether an assertion could ever fail is not decided here, apart from a pattern
//! that matches any input and a count of 0 under labels nothing earlier found.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
};

use anyhow::Context;
use yaml_serde::Value;

use crate::{
    assertion::{FROM_FILE_KEY, REGEX_KEY},
    config::{Config, Preset, Refusal, Scenario, Step, TestCase, resolve_dimensions},
    executor::MAX_CASE_NAME_LEN,
    manifest::{
        ASSERTION_LABEL_KEY, AssertionSpec, Claim, ManifestDocument, ManifestFileError,
        parse_manifest_documents, read_manifest_file,
    },
    template::{TemplateRenderer, bind_placeholders, var_placeholders},
};

/// What `{{ namespace }}` renders to under lint, where there is no run.
const LINT_NAMESPACE: &str = "jig-lint-ns";

/// What `{{ namespace }}` renders to for the renderer standing in for another cluster.
const OTHER_CLUSTER_NAMESPACE: &str = "jig-lint-other-ns";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// The suite is wrong: this cannot work.
    Error,
    /// The suite works and says less than it looks like it does.
    Warning,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub severity: Severity,
    /// What to look at: a case name, or the config file.
    pub location: String,
    pub message: String,
}

impl Finding {
    pub fn error<L, M>(location: L, message: M) -> Self
    where
        L: Into<String>,
        M: Into<String>,
    {
        Self {
            severity: Severity::Error,
            location: location.into(),
            message: message.into(),
        }
    }

    fn warning<L, M>(location: L, message: M) -> Self
    where
        L: Into<String>,
        M: Into<String>,
    {
        Self {
            severity: Severity::Warning,
            location: location.into(),
            message: message.into(),
        }
    }
}

/// Check a whole suite. Never fails: a problem is a finding, including one that stopped a case from
/// being checked any further.
pub fn lint(config: &Config, cases: &[TestCase]) -> Vec<Finding> {
    let mut findings = Vec::new();

    findings.extend(check_config(config, cases));
    for case in cases {
        findings.extend(check_case(config, case));
    }

    // Errors first, then by location, so the thing that has to be fixed is at the top.
    findings.sort_by(|a, b| {
        (a.severity == Severity::Warning, &a.location)
            .cmp(&(b.severity == Severity::Warning, &b.location))
    });
    findings
}

/// Whether these findings should fail a command. Warnings are worth printing and not worth blocking
/// on: a suite that works is not broken because one pattern is lazy.
pub fn has_errors(findings: &[Finding]) -> bool {
    findings.iter().any(|f| f.severity == Severity::Error)
}

/// `jig.yaml` against the cases that exist: a preset naming a case nobody has, a pinned dimension
/// nobody declared, a dimension nothing uses.
fn check_config(config: &Config, cases: &[TestCase]) -> Vec<Finding> {
    let mut findings = Vec::new();
    let known_cases: HashSet<&str> = cases.iter().map(|c| c.name.as_str()).collect();
    // A case whose scenario does not load is reported by `check_case`.
    let scenarios: Vec<(&str, Scenario)> = cases
        .iter()
        .filter_map(|case| {
            Scenario::from_file(&case.scenario_file)
                .ok()
                .map(|scenario| (case.name.as_str(), scenario))
        })
        .collect();

    for (name, preset) in &config.presets {
        let at = format!("jig.yaml, preset '{name}'");

        for case in preset.cases.iter().flatten() {
            if !known_cases.contains(case.as_str()) {
                findings.push(Finding::error(
                    &at,
                    format!("selects case '{case}', which does not exist"),
                ));
            }
        }

        for (dimension, value) in &preset.set {
            if !config.dimensions.contains_key(dimension) {
                findings.push(Finding::error(
                    &at,
                    format!("pins dimension '{dimension}', which is not declared"),
                ));
                continue;
            }

            // The same two calls the run path makes, in the same order: `resolve_overrides` expands
            // `last` into a literal, and only then is the literal checked against the
            // declared values. Checking with the second alone reports `last` as an undeclared value.
            let raw = HashMap::from([(dimension.clone(), value.clone())]);
            match crate::config::resolve_overrides(&config.dimensions, &raw) {
                Err(error) => findings.push(Finding::error(&at, format!("{error:#}"))),
                Ok(resolved) => {
                    let declared = [crate::config::ScenarioDimension {
                        name: dimension.clone(),
                        selector: None,
                    }];
                    if let Err(error) = resolve_dimensions(&config.dimensions, &declared, &resolved)
                    {
                        findings.push(Finding::error(&at, format!("{error:#}")));
                    }
                }
            }
        }

        if let Some(others) = preset.others.as_deref() {
            let filled: BTreeSet<&str> = preset_scenarios(preset, &scenarios)
                .flat_map(|(_, scenario)| &scenario.dimensions)
                .map(|dimension| dimension.name.as_str())
                .filter(|name| {
                    config.dimensions.contains_key(*name) && !preset.set.contains_key(*name)
                })
                .collect();
            for name in filled {
                let raw = HashMap::from([(name.to_string(), others.to_string())]);
                if let Err(error) = crate::config::resolve_overrides(&config.dimensions, &raw) {
                    findings.push(Finding::error(&at, format!("others: {error:#}")));
                }
            }
        }
    }

    if let Some(default) = &config.default_preset
        && !config.presets.contains_key(default)
    {
        findings.push(Finding::error(
            "jig.yaml",
            format!("default_preset is '{default}', which is not declared"),
        ));
    }

    // A dimension nothing uses expands nothing and is read by no template. Harmless, and the only
    // way to notice it is to be told.
    let used: HashSet<String> = scenarios
        .iter()
        .flat_map(|(_, scenario)| scenario.dimensions.iter().map(|d| d.name.clone()))
        .collect();

    if let Some(refusal) = crate::suite_operators::case_refusal(config, cases) {
        findings.push(Finding::error("jig.yaml, operators", refusal));
    }

    for name in config.dimensions.keys() {
        if !used.contains(name) {
            findings.push(Finding::warning(
                "jig.yaml",
                format!("dimension '{name}' is declared and used by no case"),
            ));
        }
    }

    if scenarios.len() == cases.len() && !has_errors(&findings) {
        findings.extend(check_unreached_values(config, &scenarios, &used));
    }

    findings
}

/// Every declared value of a dimension in `used` that neither `--all` nor any preset runs.
///
/// Nothing when an expansion fails, because the values it would have reached are unknown.
/// `check_case` reports that failure. `scenarios` must hold every case of the suite, for the same
/// reason.
fn check_unreached_values(
    config: &Config,
    scenarios: &[(&str, Scenario)],
    used: &HashSet<String>,
) -> Vec<Finding> {
    let Ok(reached) = suite_values_reached(config, scenarios) else {
        return Vec::new();
    };

    let mut findings = Vec::new();
    let mut names: Vec<&String> = config
        .dimensions
        .keys()
        .filter(|name| used.contains(*name))
        .collect();
    names.sort();
    for name in names {
        for value in &config.dimensions[name].values {
            if reached
                .iter()
                .any(|(dimension, reached)| dimension == name && reached == value)
            {
                continue;
            }
            let shown = describe_value(value);
            findings.push(Finding::warning(
                "jig.yaml",
                format!(
                    "dimension '{name}': neither `--all` nor any preset runs value {shown}: every \
                     case that lists the dimension narrows it with `last`, and no preset selects \
                     {shown} for one of them"
                ),
            ));
        }
    }
    findings
}

/// Each dimension with every value that `--all` or a preset gives it in some case.
fn suite_values_reached(
    config: &Config,
    scenarios: &[(&str, Scenario)],
) -> anyhow::Result<Vec<(String, Value)>> {
    let mut reached = Vec::new();

    let all = crate::config::RunConfig::from(config.clone());
    for (_, scenario) in scenarios {
        reached.extend(values_reached(&all, scenario, &HashMap::new(), None)?);
    }

    for (name, preset) in &config.presets {
        let (run, overrides) =
            crate::config::command_line_overrides(config, &[], &[], &[], Some(name))?;
        for (_, scenario) in preset_scenarios(preset, scenarios) {
            reached.extend(values_reached(
                &run,
                scenario,
                &overrides,
                preset.others.as_deref(),
            )?);
        }
    }
    Ok(reached)
}

/// Each dimension of a case with every value a matrix run gives it, as `matrix_combinations`
/// resolves them.
///
/// A combination chooses each dimension's value on its own, so expanding one dimension at a time
/// reaches the same values as the product, whose size is the product of the value counts.
fn values_reached(
    run: &crate::config::RunConfig,
    scenario: &Scenario,
    overrides: &HashMap<String, String>,
    others: Option<&str>,
) -> anyhow::Result<Vec<(String, Value)>> {
    let pins = crate::config::apply_preset_others(
        &run.dimensions,
        &scenario.dimensions,
        overrides,
        others,
    )?;
    let mut reached = Vec::new();
    for dimension in &scenario.dimensions {
        for combination in crate::config::expand_matrix_with_pins(
            &run.dimensions,
            std::slice::from_ref(dimension),
            &pins,
        )? {
            reached.extend(combination);
        }
    }
    Ok(reached)
}

/// The loaded cases a preset runs: those its `cases:` names, or every one.
fn preset_scenarios<'a>(
    preset: &'a Preset,
    scenarios: &'a [(&'a str, Scenario)],
) -> impl Iterator<Item = &'a (&'a str, Scenario)> {
    scenarios.iter().filter(|(case, _)| {
        preset
            .cases
            .as_ref()
            .is_none_or(|selected| selected.iter().any(|c| c == case))
    })
}

/// A dimension value as a suite author wrote it: a plain value quoted, a bool bare, an image value
/// by its version and the custom image it declares.
fn describe_value(value: &Value) -> String {
    match value {
        Value::Bool(declared) => declared.to_string(),
        Value::String(declared) => format!("{declared:?}"),
        mapping => {
            let version = mapping
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match mapping.get("custom_image").and_then(Value::as_str) {
                Some(image) => format!("{version:?} (custom_image {image})"),
                None => format!("{version:?}"),
            }
        }
    }
}

/// One case: does it parse, is its DAG sound, do its files exist, do its manifests survive the
/// parser, and does any assertion claim less than it appears to.
fn check_case(config: &Config, case: &TestCase) -> Vec<Finding> {
    let at = &case.name;
    let mut findings = Vec::new();

    if at.len() > MAX_CASE_NAME_LEN {
        findings.push(Finding::error(
            at,
            format!(
                "the case name is {} characters, which makes its namespace longer than the 63 \
                 Kubernetes allows. A case name can have at most {MAX_CASE_NAME_LEN}",
                at.len()
            ),
        ));
    }

    let scenario = match Scenario::from_file(&case.scenario_file) {
        Ok(scenario) => scenario,
        Err(error) => {
            findings.push(Finding::error(at, format!("{error:#}")));
            return findings;
        }
    };

    // `jig-<case>-<suffix>-<name>`: a case name short enough on its own can be too long for its
    // longest namespace.
    if let Some(longest) = scenario.namespaces.iter().max_by_key(|name| name.len())
        && at.len() <= MAX_CASE_NAME_LEN
        && at.len() + 1 + longest.len() > MAX_CASE_NAME_LEN
    {
        findings.push(Finding::error(
            at,
            format!(
                "namespace '{longest}' makes its generated namespace {} characters, longer than \
                 the 63 Kubernetes allows. With this case name a name in 'namespaces' can have \
                 at most {}",
                at.len() + 1 + longest.len() + (63 - MAX_CASE_NAME_LEN),
                MAX_CASE_NAME_LEN.saturating_sub(at.len() + 1)
            ),
        ));
    }

    // Unknown `needs:` and cycles are both this call, and both stop the case being runnable.
    if let Err(error) = crate::dag::TaskDag::build(&scenario.tasks) {
        findings.push(Finding::error(at, format!("{error:#}")));
    }

    let dimensions =
        match resolve_dimensions(&config.dimensions, &scenario.dimensions, &HashMap::new()) {
            Ok(dimensions) => dimensions,
            Err(error) => {
                findings.push(Finding::error(at, format!("{error:#}")));
                return findings;
            }
        };

    // Lint checks the files as written, so no `--set` replaces a const.
    let run = crate::config::RunConfig::from(config.clone());
    let consts = match crate::config::merge_consts(&run, &scenario) {
        Ok(consts) => consts,
        Err(error) => {
            findings.push(Finding::error(at, format!("{error:#}")));
            return findings;
        }
    };

    // The same undetected facts `render` uses: no cluster, so a fact-dependent `if:` takes its false
    // branch. That is a limit on what lint can see, not a claim that the branch is dead.
    let extra_namespaces = scenario.extra_namespaces(LINT_NAMESPACE);
    let renderer = TemplateRenderer::new(
        LINT_NAMESPACE,
        &consts,
        &dimensions,
        &crate::facts::ClusterFacts::detect(&[]),
        &case.dir,
    )
    .with_suite_dimensions(config.dimensions.keys())
    .with_namespaces(&extra_namespaces)
    .with_operators_placeholder(&scenario);
    let namespaces: Vec<&str> = std::iter::once(LINT_NAMESPACE)
        .chain(extra_namespaces.iter().map(|(_, full)| full.as_str()))
        .collect();
    let other_cluster = match other_cluster_renderer(&consts, &dimensions, &case.dir) {
        Ok(renderer) => renderer
            .with_suite_dimensions(config.dimensions.keys())
            .with_namespaces(&scenario.extra_namespaces(OTHER_CLUSTER_NAMESPACE))
            .with_operators_placeholder(&scenario),
        Err(error) => {
            findings.push(Finding::error(at, format!("{error:#}")));
            return findings;
        }
    };
    let mut assertions = HashMap::new();
    // `(namespace, name)` of every ServiceAccount a manifest of the case applies, the namespace as
    // lint renders it.
    let mut declared_accounts: HashSet<(String, String)> = HashSet::new();
    if let Some(condition) = scenario
        .known_defect
        .as_ref()
        .and_then(|defect| defect.condition.as_ref())
        && let Err(error) = renderer.evaluate_condition(condition)
    {
        findings.push(Finding::error(
            at,
            format!("known_defect, 'if: {condition}': {error:#}"),
        ));
    }
    for task in &scenario.tasks {
        let mut names: Vec<&String> = task.vars.keys().collect();
        names.sort();
        for name in names {
            if let Err(error) = task.vars[name].rendered(&renderer) {
                findings.push(Finding::error(
                    at,
                    format!("task '{}', var '{name}': {error:#}", task.id),
                ));
            }
        }
        // No cluster, so a `vars:` binding cannot be read. A placeholder keeps the rest of the
        // template renderable, and a different one per rendering leaves a path built from it
        // unchecked.
        let bound = var_placeholders(task, "");
        let mut values = bind_placeholders(&scenario, task, "");
        values.extend(bound.clone());
        let renderer = renderer.with_placeholder_vars(&values);
        if let Some(condition) = &task.if_condition
            && let Err(error) = renderer.evaluate_condition(condition)
        {
            findings.push(Finding::error(
                at,
                format!("task '{}', 'if: {condition}': {error:#}", task.id),
            ));
        }
        let mut other_values = bind_placeholders(&scenario, task, "other ");
        other_values.extend(var_placeholders(task, "other "));
        let other_cluster = other_cluster.with_placeholder_vars(&other_values);
        let paths = PathRenderers {
            renderer: &renderer,
            other_cluster: &other_cluster,
        };
        let mut task_assertions = Vec::new();
        for (index, step) in task.steps.iter().enumerate() {
            // A read that cannot see its binding fails to render too, and saying it twice helps
            // nobody.
            if let Some(finding) =
                check_file_reads(at, &scenario, &task.id, index, step, &case.dir, &renderer)
            {
                findings.push(finding);
                continue;
            }
            findings.extend(check_step(
                at,
                &task.id,
                step,
                &case.dir,
                &paths,
                &bound,
                &namespaces,
            ));
            // A file that does not read or parse is check_step's finding.
            if let Step::Manifests(manifests) = step
                && let Ok(file) = read_manifest_file(&case.dir, &manifests.path, &renderer)
            {
                for document in file.documents {
                    match document {
                        ManifestDocument::Assert(spec) => {
                            task_assertions.push((manifests.path.clone(), spec));
                        }
                        ManifestDocument::Apply(value) => {
                            declared_accounts.extend(service_account_of(&value));
                        }
                    }
                }
            }
        }
        assertions.insert(task.id.clone(), task_assertions);
    }
    findings.extend(check_none_left_selectors(at, &scenario, &assertions));
    findings.extend(check_service_accounts(at, &scenario, &declared_accounts));

    findings
}

/// `(namespace, name)` of an applied ServiceAccount, the namespace the run's when it declares none.
fn service_account_of(value: &Value) -> Option<(String, String)> {
    if value.get("apiVersion").and_then(Value::as_str) != Some("v1")
        || value.get("kind").and_then(Value::as_str) != Some("ServiceAccount")
    {
        return None;
    }
    let metadata = value.get("metadata")?;
    let name = metadata.get("name")?.as_str()?;
    let namespace = metadata
        .get("namespace")
        .and_then(Value::as_str)
        .unwrap_or(LINT_NAMESPACE);
    Some((namespace.to_string(), name.to_string()))
}

/// Warns about an `as:` naming a ServiceAccount no manifest of the case applies, which may be an
/// operator's or a typo, and about a refusal claimed `as:` an account no earlier step, in the same
/// task or a task it needs, used successfully: a token the API server does not accept is refused
/// everything, so the refusal alone does not show the Role is what refused it.
fn check_service_accounts(
    at: &str,
    scenario: &Scenario,
    declared: &HashSet<(String, String)>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut warned_undeclared = HashSet::new();
    for task in &scenario.tasks {
        let before = ancestors(scenario, &task.id);
        for (index, step) in task.steps.iter().enumerate() {
            let Some(account) = step.service_account() else {
                continue;
            };
            let namespace = match &account.namespace {
                Some(name) => format!("{LINT_NAMESPACE}-{name}"),
                None => LINT_NAMESPACE.to_string(),
            };
            if !declared.contains(&(namespace, account.name.clone()))
                && warned_undeclared.insert(account.to_string())
            {
                findings.push(Finding::warning(
                    at,
                    format!(
                        "task '{}', {}: no manifest of this case applies the ServiceAccount \
                         '{account}', so it has to come from something else, such as an operator",
                        task.id,
                        step.label()
                    ),
                ));
            }
            if !claims_refusal(step) {
                continue;
            }
            let earlier = scenario
                .tasks
                .iter()
                .filter(|other| before.contains(&other.id))
                .flat_map(|other| other.steps.iter())
                .chain(task.steps[..index].iter());
            let shown_to_work = earlier
                .chain(std::iter::once(step))
                .any(|other| succeeds_as(other).contains(&account));
            if !shown_to_work {
                findings.push(Finding::warning(
                    at,
                    format!(
                        "task '{}', {}: no earlier step in this task or a task it needs succeeds \
                         as '{account}', and a token the API server does not accept is refused \
                         everything. Show the account can do something first, such as in its own \
                         namespace",
                        task.id,
                        step.label()
                    ),
                ));
            }
        }
    }
    findings
}

/// The accounts a step has to succeed as: its own `as:` when it claims no refusal, and its
/// control's, which runs first.
fn succeeds_as(step: &Step) -> Vec<&crate::config::ServiceAccountRef> {
    let mut accounts = Vec::new();
    if !claims_refusal(step) {
        accounts.extend(step.service_account());
    }
    match step.command_control().map(|control| &control.identity) {
        Some(crate::config::ControlIdentity::Step) => accounts.extend(step.service_account()),
        Some(crate::config::ControlIdentity::Account(account)) => accounts.push(account),
        Some(crate::config::ControlIdentity::Jig) | None => {}
    }
    accounts
}

fn claims_refusal(step: &Step) -> bool {
    declared_refusal(step).is_some()
}

fn declared_refusal(step: &Step) -> Option<&Refusal> {
    match step {
        Step::Manifests(step) => step.rejected.as_ref(),
        Step::Run(step) => step.rejected.as_ref(),
        Step::Check(step) => step.rejected.as_ref(),
        Step::Patch(step) => step.rejected.as_ref(),
        Step::Helm(_) | Step::Delete(_) | Step::Operators(_) | Step::Operator(_) => None,
    }
}

/// A `rejected:` pattern that matches any line, `.+` and its spellings, which every refusal has.
/// One that matches an empty line is a parse error.
fn check_catch_all_refusal(at: &str, task: &str, step: &Step) -> Option<Finding> {
    let Some(Refusal::Line { pattern, .. }) = declared_refusal(step) else {
        return None;
    };
    (!matches!(classify_pattern(pattern), Vacuity::Real)).then(|| {
        Finding::warning(
            at,
            format!(
                "task '{task}', {}: 'rejected' pattern '{pattern}' matches any refusal, so the \
                 step passes whatever refused it: say what the refusal must hold",
                step.label()
            ),
        )
    })
}

/// A count of 0 passes on a selector that matches nothing, so a mistyped label, or the mistyped
/// object an Event is about, passes it whether or not the objects or the Events are there. Only a
/// claim that found objects under the same labels, or a `match` on the object, earlier in the same
/// task or in a task it needs, shows the selector can match. No selector is not checked: a mistyped
/// kind fails discovery rather than listing nothing.
fn check_none_left_selectors(
    at: &str,
    scenario: &Scenario,
    assertions: &HashMap<String, Vec<(String, AssertionSpec)>>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    for task in &scenario.tasks {
        let Some(own) = assertions.get(&task.id) else {
            continue;
        };
        let before: Vec<&AssertionSpec> = ancestors(scenario, &task.id)
            .iter()
            .filter_map(|id| assertions.get(id))
            .flatten()
            .map(|(_, spec)| spec)
            .collect();
        for (index, (path, spec)) in own.iter().enumerate() {
            if let Claim::Any {
                none: true,
                about: Some(about),
            } = &spec.claim
            {
                let earlier = before
                    .iter()
                    .copied()
                    .chain(own[..index].iter().map(|(_, spec)| spec));
                if !earlier.into_iter().any(|positive| names(positive, about)) {
                    findings.push(Finding::warning(
                        at,
                        format!(
                            "task '{}', {path}, {}/{}: no such Event also passes when {about} is \
                             mistyped, and no earlier assertion in this task or a task it needs \
                             names {about}. Assert it with 'match' first",
                            task.id,
                            spec.kind,
                            spec.subject(),
                        ),
                    ));
                }
                continue;
            }
            let Claim::All {
                labels,
                count: Some(0),
            } = &spec.claim
            else {
                continue;
            };
            if labels.is_empty() {
                continue;
            }
            let earlier = before
                .iter()
                .copied()
                .chain(own[..index].iter().map(|(_, spec)| spec));
            if earlier
                .into_iter()
                .any(|positive| shows_selector_matches(positive, spec, labels))
            {
                continue;
            }
            findings.push(Finding::warning(
                at,
                format!(
                    "task '{}', {path}, {}/{}: a count of 0 also passes on a selector that never \
                     matched, and no earlier assertion in this task or a task it needs found a {} \
                     carrying these labels. Assert the objects with the same labels before they \
                     are removed",
                    task.id,
                    spec.kind,
                    spec.subject(),
                    spec.kind,
                ),
            ));
        }
    }
    findings
}

/// Whether `positive` can only pass on an object of `zero`'s kind carrying every one of `labels`:
/// an `all` that requires objects under a selector at least as narrow, or a `match` declaring the
/// labels as plain strings.
fn shows_selector_matches(
    positive: &AssertionSpec,
    zero: &AssertionSpec,
    labels: &[(String, String)],
) -> bool {
    if positive.api_version != zero.api_version || positive.kind != zero.kind {
        return false;
    }
    match &positive.claim {
        Claim::All {
            labels: selected,
            count,
        } => count != &Some(0) && labels.iter().all(|label| selected.contains(label)),
        Claim::Match { .. } => {
            let declared = positive
                .expected_fields
                .get("metadata")
                .and_then(|metadata| metadata.get("labels"));
            labels.iter().all(|(key, value)| {
                declared
                    .and_then(|declared| declared.get(key.as_str()))
                    .and_then(Value::as_str)
                    == Some(value.as_str())
            })
        }
        Claim::Absent { .. } | Claim::Any { .. } => false,
    }
}

/// Whether `positive` is a `match` on the object `about` names as `Kind/name`.
fn names(positive: &AssertionSpec, about: &str) -> bool {
    matches!(&positive.claim, Claim::Match { name } if format!("{}/{name}", positive.kind) == about)
}

/// Every task `task` needs, directly or through another. Unknown names and cycles are
/// `TaskDag::build`'s findings, so they are skipped here.
fn ancestors(scenario: &Scenario, task: &str) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut pending = vec![task.to_string()];
    while let Some(id) = pending.pop() {
        let Some(current) = scenario.tasks.iter().find(|t| t.id == id) else {
            continue;
        };
        for need in &current.needs {
            if seen.insert(need.clone()) {
                pending.push(need.clone());
            }
        }
    }
    seen.remove(task);
    seen
}

/// The `bind:` reads of the file a `manifests:` or `helm:` step names, which parsing the scenario
/// does not open. Inline templates were checked when it was parsed.
fn check_file_reads(
    at: &str,
    scenario: &Scenario,
    task: &str,
    index: usize,
    step: &Step,
    case_dir: &Path,
    renderer: &TemplateRenderer,
) -> Option<Finding> {
    let path = match step {
        Step::Manifests(manifests) => manifests.path.clone(),
        Step::Helm(helm) => renderer.render_string(helm.values.as_ref()?).ok()?,
        Step::Run(_)
        | Step::Check(_)
        | Step::Patch(_)
        | Step::Delete(_)
        | Step::Operators(_)
        | Step::Operator(_) => {
            return None;
        }
    };
    // A file that does not exist is check_step's finding.
    let text = std::fs::read_to_string(case_dir.join(&path)).ok()?;
    let why = scenario.check_reads(task, index, &text).err()?;
    Some(Finding::error(at, format!("task '{task}', {path}: {why}")))
}

fn check_step(
    at: &str,
    task: &str,
    step: &Step,
    case_dir: &Path,
    paths: &PathRenderers<'_>,
    bound: &HashMap<String, String>,
    namespaces: &[&str],
) -> Vec<Finding> {
    let renderer = paths.renderer;
    let mut findings = Vec::new();

    if let Err(error) = render_step_strings(step, case_dir, renderer) {
        findings.push(Finding::error(
            at,
            format!("task '{task}', {}: {error:#}", step.label()),
        ));
    }

    findings.extend(check_catch_all_refusal(at, task, step));

    match step {
        Step::Manifests(manifests) => {
            let file = match read_manifest_file(case_dir, &manifests.path, renderer) {
                Ok(file) => file,
                Err(ManifestFileError::Read(_)) => {
                    findings.push(Finding::error(
                        at,
                        format!(
                            "task '{task}' applies '{}', which does not exist",
                            manifests.path
                        ),
                    ));
                    return findings;
                }
                Err(ManifestFileError::Render(error) | ManifestFileError::Parse { error, .. }) => {
                    findings.push(Finding::error(
                        at,
                        format!("task '{task}', {}: {error:#}", manifests.path),
                    ));
                    return findings;
                }
            };

            if file.documents.is_empty() {
                findings.push(Finding::error(
                    at,
                    format!(
                        "task '{task}', {}",
                        crate::executor::no_documents(&manifests.path)
                    ),
                ));
                return findings;
            }
            if manifests.rejected.is_some()
                && let Err(why) =
                    crate::executor::rejected_document(&manifests.path, &file.documents)
            {
                findings.push(Finding::error(at, format!("task '{task}', {why}")));
            }
            if let Some(account) = &manifests.service_account
                && file
                    .documents
                    .iter()
                    .any(|document| matches!(document, ManifestDocument::Assert(_)))
            {
                findings.push(Finding::error(
                    at,
                    format!(
                        "task '{task}', {}: 'as: {account}' does not go on a file with an \
                         assertion, since a read the account may not make would look like an \
                         object that is not there",
                        manifests.path
                    ),
                ));
            }
            findings.extend(check_from_files(
                at,
                task,
                &manifests.path,
                &file.documents,
                &file.raw,
                case_dir,
                paths,
            ));
            for (index, document) in file.documents.iter().enumerate() {
                if let ManifestDocument::Apply(value) = document
                    && let Some(why) = applied_status(value, index)
                {
                    findings.push(Finding::warning(
                        at,
                        format!("task '{task}', {}: {why}", manifests.path),
                    ));
                }
                if let ManifestDocument::Assert(spec) = document {
                    if let Err(error) = spec.check_namespace(namespaces, None) {
                        findings.push(Finding::error(
                            at,
                            format!("task '{task}', {}: {error:#}", manifests.path),
                        ));
                    }
                    let where_ = format!("{}, {}/{}", manifests.path, spec.kind, spec.subject());
                    findings.extend(check_vacuous_patterns(at, &where_, &spec.expected_fields));
                    findings.extend(check_dropped_empty_lists(
                        at,
                        &where_,
                        &spec.api_version,
                        &spec.expected_fields,
                    ));
                    // An `absent` assertion reads no fields.
                    if !matches!(spec.claim, Claim::Absent { .. }) {
                        findings.extend(check_cluster_counters(
                            at,
                            &where_,
                            &spec.expected_fields,
                            bound,
                        ));
                    }
                }
            }
        }
        // A `program:` is copied into a pod and run, so a missing one fails the task at run time:
        // after a cluster, a namespace and whatever the task depended on. It is a stat call to know
        // sooner.
        Step::Run(run) => {
            findings.extend(check_file_exists(
                at,
                task,
                program_of(&run.command),
                "runs program",
                case_dir,
                paths,
            ));
            findings.extend(check_command_refusal(at, task, step, run.rejected.as_ref()));
            findings.extend(check_log_entries(at, task, step, &run.command));
            findings.extend(check_control(
                at,
                task,
                step,
                &run.command,
                run.rejected.as_ref(),
                run.control.is_some(),
            ));
        }
        Step::Check(check) => {
            findings.extend(check_file_exists(
                at,
                task,
                program_of(&check.command),
                "checks with program",
                case_dir,
                paths,
            ));
            findings.extend(check_command_refusal(
                at,
                task,
                step,
                check.rejected.as_ref(),
            ));
            findings.extend(check_log_entries(at, task, step, &check.command));
            findings.extend(check_control(
                at,
                task,
                step,
                &check.command,
                check.rejected.as_ref(),
                check.control.is_some(),
            ));
        }
        Step::Helm(helm) => findings.extend(check_file_exists(
            at,
            task,
            helm.values.as_deref(),
            "installs a chart with values file",
            case_dir,
            paths,
        )),
        // A kind without a status subresource takes `status` in an ordinary patch, so this warns.
        Step::Patch(patch) if !patch.status && patch.body.get("status").is_some() => {
            findings.push(Finding::warning(
                at,
                format!(
                    "task '{task}', {}: the patch declares status:, which the API server drops \
                     from a patch to a kind with a status subresource. Add 'subresource: status' \
                     to write it",
                    step.label()
                ),
            ));
        }
        // Nothing else to check statically: the target is named in the document itself, and the
        // objects a patch or a delete acts on are created by earlier steps, which only a cluster
        // can confirm. Whether an operator name leads to an operator jig can stop is the
        // cluster's answer too, and the case-level rules (`exclusive: true`, a start after a stop)
        // are refused when the case is parsed.
        Step::Patch(_) | Step::Delete(_) | Step::Operator(_) => {}
        // Whether the release exists and names these operators is stackablectl's answer.
        Step::Operators(operators) => {
            if let crate::config::OperatorsAction::Install { release_file, .. } = &operators.action
            {
                findings.extend(check_file_exists(
                    at,
                    task,
                    release_file.as_deref(),
                    "installs operators from release file",
                    case_dir,
                    paths,
                ));
            }
        }
    }

    findings
}

/// The strings of a step other than `manifests:` that the run renders when it reaches the step, as
/// `jig render` renders them. `manifests:` has its own arm in [`check_step`], and a `program:` path
/// is rendered by [`check_file_exists`].
fn render_step_strings(
    step: &Step,
    case_dir: &Path,
    renderer: &TemplateRenderer,
) -> anyhow::Result<()> {
    match step {
        Step::Manifests(_) | Step::Operator(_) => {}
        Step::Run(_) | Step::Check(_) => {
            let (command, control) = match step {
                Step::Run(run) => (&run.command, run.control.as_ref()),
                Step::Check(check) => (&check.command, check.control.as_ref()),
                _ => unreachable!("matched as a run or check step above"),
            };
            render_command(command, renderer)?;
            if let Some(control) = control {
                render_command(&control.command, renderer).context("'control'")?;
                for (_, value) in &control.env {
                    renderer.render_string(value).context("'control'")?;
                }
            }
        }
        Step::Helm(helm) => {
            crate::executor::helm_command(helm, LINT_NAMESPACE, renderer)?;
            if let Some(path) = &helm.values {
                let path = case_dir.join(renderer.render_string(path)?);
                // A values file that does not exist is check_file_exists's finding.
                if let Ok(raw) = std::fs::read_to_string(&path) {
                    renderer
                        .render_string(&raw)
                        .with_context(|| format!("in {}", path.display()))?;
                }
            }
        }
        Step::Patch(patch) => {
            renderer.render_string(&yaml_serde::to_string(&patch.body)?)?;
        }
        Step::Delete(delete) => {
            renderer.render_string(&yaml_serde::to_string(&delete.target)?)?;
        }
        Step::Operators(_) => {
            for text in step.templates() {
                renderer.render_string(&text)?;
            }
        }
    }
    Ok(())
}

fn render_command(
    command: &crate::config::Command,
    renderer: &TemplateRenderer,
) -> anyhow::Result<()> {
    match command {
        crate::config::Command::Shell(shell) => {
            renderer.render_string(shell)?;
        }
        crate::config::Command::Program(spec) => {
            for text in spec.args.iter().chain(&spec.container).chain([&spec.pod]) {
                renderer.render_string(text)?;
            }
        }
        crate::config::Command::Http(http) => {
            let stage = crate::http::Stage::Linted;
            let request = crate::http::render(&http.request, renderer)?;
            crate::http::Request::parse(&request, stage).map_err(anyhow::Error::msg)?;
            if let Some(control) = &http.control {
                let control = crate::http::render(control, renderer)?;
                crate::http::Request::parse(&control, stage)
                    .map_err(|e| anyhow::anyhow!("'control': {e}"))?;
            }
        }
        crate::config::Command::Log(log) => {
            log.resolve(renderer)?;
        }
    }
    Ok(())
}

/// The script a step runs inside a pod, when it runs one rather than a shell command.
fn program_of(command: &crate::config::Command) -> Option<&str> {
    match command {
        crate::config::Command::Program(program) => Some(&program.program),
        crate::config::Command::Shell(_)
        | crate::config::Command::Http(_)
        | crate::config::Command::Log(_) => None,
    }
}

/// The two renderings a templated path is checked under.
///
/// `renderer` sees no cluster facts and a placeholder namespace. `other_cluster` sets every fact and
/// a different namespace. A path that renders differently under the two depends on the cluster, so
/// whether it exists is a question only a run can answer.
struct PathRenderers<'a> {
    renderer: &'a TemplateRenderer,
    other_cluster: &'a TemplateRenderer,
}

fn other_cluster_renderer(
    consts: &HashMap<String, Value>,
    dimensions: &HashMap<String, Value>,
    case_dir: &Path,
) -> anyhow::Result<TemplateRenderer> {
    let mut facts = crate::facts::ClusterFacts::detect(&[]);
    let every_fact_set = crate::facts::KNOWN_FACTS
        .iter()
        .map(|name| (name.to_string(), "true".to_string()))
        .collect();
    facts.apply_overrides(&every_fact_set)?;
    Ok(TemplateRenderer::new(
        OTHER_CLUSTER_NAMESPACE,
        consts,
        dimensions,
        &facts,
        case_dir,
    ))
}

/// A path that does not render here is not checked: an environment variable lint's process lacks
/// is fine at run time, and the run reports any other render error.
fn check_file_exists(
    at: &str,
    task: &str,
    path: Option<&str>,
    what: &str,
    case_dir: &Path,
    paths: &PathRenderers<'_>,
) -> Vec<Finding> {
    let Some(path) = path else {
        return Vec::new();
    };
    let Ok(rendered) = paths.renderer.render_string(path) else {
        return Vec::new();
    };
    let depends_on_cluster = paths
        .other_cluster
        .render_string(path)
        .is_ok_and(|other| other != rendered);
    if depends_on_cluster || case_dir.join(&rendered).exists() {
        return Vec::new();
    }
    let shown = if rendered == path {
        format!("'{path}'")
    } else {
        format!("'{path}' ({rendered})")
    };
    vec![Finding::error(
        at,
        format!("task '{task}' {what} {shown}, which does not exist"),
    )]
}

/// Why an applied document that declares `status:` is likely a mistake, or `None` when it declares
/// none. `index` is the document's position in its file, which names it when it has no name.
///
/// The API server discards `status` on apply to a kind with a status subresource, which the
/// built-in kinds that have a status do, as does a custom resource whose CRD declares one. Such a
/// document was meant as an assertion.
pub(crate) fn applied_status(value: &Value, index: usize) -> Option<String> {
    value.get("status")?;
    let kind = value.get("kind").and_then(Value::as_str).unwrap_or("?");
    let document = match value
        .get("metadata")
        .and_then(|m| m.get("name"))
        .and_then(Value::as_str)
    {
        Some(name) => format!("{kind}/{name}"),
        None => format!("{kind} (document {})", index + 1),
    };
    Some(format!(
        "{document} declares status: and has no '{ASSERTION_LABEL_KEY}' label, so it is applied \
         and the API server discards its status: label it to assert it"
    ))
}

/// A `$jig/fromFile` path is checked when the other rendering of the file names it too, or does not
/// render at all. A path only one rendering reaches depends on the namespace or the cluster facts.
fn check_from_files(
    at: &str,
    task: &str,
    manifest_path: &str,
    documents: &[ManifestDocument],
    content: &str,
    case_dir: &Path,
    paths: &PathRenderers<'_>,
) -> Vec<Finding> {
    let other_cluster: Option<HashSet<String>> = paths
        .other_cluster
        .render_string(content)
        .ok()
        .and_then(|manifest| parse_manifest_documents(&manifest).ok())
        .map(|documents| from_file_paths(&documents).into_iter().collect());

    from_file_paths(documents)
        .into_iter()
        .filter(|path| {
            other_cluster
                .as_ref()
                .is_none_or(|other| other.contains(path))
        })
        .filter(|path| !case_dir.join(path).exists())
        .map(|path| {
            Finding::error(
                at,
                format!(
                    "task '{task}', {manifest_path}: '{FROM_FILE_KEY}' names '{path}', which does \
                     not exist"
                ),
            )
        })
        .collect()
}

/// Every `$jig/fromFile` path in the documents that are applied, which are the only ones it is
/// resolved in.
fn from_file_paths(documents: &[ManifestDocument]) -> Vec<String> {
    fn walk(value: &Value, found: &mut Vec<String>) {
        match value {
            Value::Mapping(map) => {
                for (key, child) in map {
                    if key.as_str() == Some(FROM_FILE_KEY)
                        && let Some(path) = child.as_str()
                    {
                        found.push(path.to_string());
                        continue;
                    }
                    walk(child, found);
                }
            }
            Value::Sequence(items) => {
                for item in items {
                    walk(item, found);
                }
            }
            _ => {}
        }
    }

    let mut found = Vec::new();
    for document in documents {
        if let ManifestDocument::Apply(value) = document {
            walk(value, &mut found);
        }
    }
    found
}

/// Texts a failing client prints whatever the reason, a dead port included. Compared ignoring case.
const GENERIC_REFUSALS: &[&str] = &[
    "error",
    "failed",
    "exception",
    "denied",
    "refused",
    "connection refused",
];

/// A refusal text shorter than this is likely in the output of any failure.
const SHORTEST_SPECIFIC_REFUSAL: usize = 8;

/// A refusal without a `control:`, which passes against anything that fails the same way, a
/// closed port included: an `http:` request's names are the same for every server, and a command's
/// client prints its connection error for a dead one.
///
/// Only a warning, so `--deny-warnings` enforces it in CI: the first request ever made to a server
/// has nothing to compare against. Not for `rejected: forbidden` under `as:`, which only the
/// authorizer says, and whose identity the `as:` lint asks to see working. Without `as:` nothing
/// asks that, so the refused identity may be one that is refused everything.
fn check_control(
    at: &str,
    task: &str,
    step: &Step,
    command: &crate::config::Command,
    refusal: Option<&Refusal>,
    command_control: bool,
) -> Option<Finding> {
    let refusal = refusal?;
    let has_control = match command {
        crate::config::Command::Http(http) => http.control.is_some(),
        crate::config::Command::Shell(_) | crate::config::Command::Program(_) => {
            if refusal.is_forbidden() && step.service_account().is_some() {
                return None;
            }
            command_control
        }
        crate::config::Command::Log(_) => return None,
    };
    (!has_control).then(|| {
        Finding::warning(
            at,
            format!(
                "task '{task}', {}: 'rejected' without 'control:' passes against anything that \
                 fails this way (a closed port included): add a 'control:' that changes what the \
                 refusal is about and gets through",
                step.label()
            ),
        )
    })
}

/// A `log:` entry whose pattern matches any line, so `contains:` claims only that the log has a
/// line and `lacks:` that it has none. Everything else wrong with an entry is a parse error.
///
/// No warning for `lacks:` without `contains:`: the step that shows the container got past the
/// point is often the one before, and a warning nothing can acknowledge would fail
/// `--deny-warnings` on a correct case.
fn check_log_entries(
    at: &str,
    task: &str,
    step: &Step,
    command: &crate::config::Command,
) -> Vec<Finding> {
    let crate::config::Command::Log(log) = command else {
        return Vec::new();
    };
    let mut findings = Vec::new();
    for (key, entries) in [("contains", &log.contains), ("lacks", &log.lacks)] {
        for entry in entries {
            let Refusal::Line { pattern, .. } = entry else {
                continue;
            };
            if !matches!(classify_pattern(pattern), Vacuity::Real) {
                findings.push(Finding::warning(
                    at,
                    format!(
                        "task '{task}', {}: '{key}' pattern '{pattern}' matches any line, so the \
                         step only claims the log has {}: say what the line must hold",
                        step.label(),
                        if key == "contains" { "a line" } else { "none" }
                    ),
                ));
            }
        }
    }
    findings
}

/// A `run:` or `check:` refusal text that a command failing for any other reason prints too.
///
/// Only a warning: whether a text is specific to the reason a test means takes a run to tell. Not
/// for `manifests:` or `patch:`, whose answer comes from the API server and never from a dead port.
/// A pattern is judged only when it is a literal between `.*`s.
fn check_command_refusal(
    at: &str,
    task: &str,
    step: &Step,
    refusal: Option<&Refusal>,
) -> Option<Finding> {
    if let Step::Run(crate::config::RunStep {
        command: crate::config::Command::Http(_),
        ..
    })
    | Step::Check(crate::config::CheckStep {
        command: crate::config::Command::Http(_),
        ..
    }) = step
    {
        return None;
    }
    let text = match refusal? {
        Refusal::Text(text) => text.trim(),
        Refusal::Line { pattern, .. } => {
            let core = pattern.strip_prefix(".*").unwrap_or(pattern);
            let core = core.strip_suffix(".*").unwrap_or(core);
            if core.contains(|c| "\\.+*?()|[]{}^$".contains(c)) {
                return None;
            }
            core
        }
    };
    let generic = text.chars().count() < SHORTEST_SPECIFIC_REFUSAL
        || GENERIC_REFUSALS
            .iter()
            .any(|generic| generic.eq_ignore_ascii_case(text));
    generic.then(|| {
        Finding::warning(
            at,
            format!(
                "task '{task}', {}: 'rejected' text {text:?} is short or generic enough for a \
                 command failing for any reason to print, a dead port included, so the step can \
                 pass for the wrong reason: use the text only this refusal prints",
                step.label()
            ),
        )
    })
}

/// Patterns that match any input, anywhere in an assertion's expected fields.
///
/// `compile_pattern` anchors both ends, so `.*` matches every possible value and the assertion
/// claims only that the field exists.
fn check_vacuous_patterns(at: &str, where_: &str, expected: &Value) -> Vec<Finding> {
    let mut findings = Vec::new();
    walk_patterns(expected, &mut |pattern| match classify_pattern(pattern) {
        Vacuity::Anything => findings.push(Finding::warning(
            at,
            format!(
                "{where_}: pattern '{pattern}' matches any value, so the assertion only claims \
                     the field exists: declare nothing, or say what it must be"
            ),
        )),
        Vacuity::NonEmpty => findings.push(Finding::warning(
            at,
            format!(
                "{where_}: pattern '{pattern}' only claims the value is not empty, which \
                     '$jig/notEmpty' says directly"
            ),
        )),
        Vacuity::Real => {}
    });
    findings
}

enum Vacuity {
    /// Matches every possible value.
    Anything,
    /// Matches everything except the empty string.
    NonEmpty,
    Real,
}

/// Deliberately a small literal set rather than an analysis.
///
/// Deciding whether an arbitrary regex matches everything is a different problem, not solved here.
fn classify_pattern(pattern: &str) -> Vacuity {
    let mut core = pattern;
    // The flags a value-matching pattern realistically carries.
    for flag in ["(?s)", "(?m)", "(?i)", "(?is)", "(?si)", "(?ms)", "(?sm)"] {
        core = core.strip_prefix(flag).unwrap_or(core);
    }
    core = core.strip_prefix('^').unwrap_or(core);
    core = core.strip_suffix('$').unwrap_or(core);
    // `compile_pattern` anchors anyway, so parentheses around the whole thing change nothing.
    while let Some(inner) = core.strip_prefix('(').and_then(|c| c.strip_suffix(')')) {
        core = inner;
    }

    match core {
        ".*" => Vacuity::Anything,
        ".+" => Vacuity::NonEmpty,
        _ => Vacuity::Real,
    }
}

/// Fields the cluster advances on its own schedule, pinned to a value anywhere in an assertion. A
/// matcher such as `$jig/notEmpty` holds whatever the counter reaches, so it is not reported.
///
/// `metadata.generation` goes up whenever anything rewrites the spec, including a controller that
/// restarts pods by annotating their template once a mounted ConfigMap or Secret settles, so a pinned
/// value holds or fails by timing. `resourceVersion` changes on every write, and every `observedGeneration` under `status`
/// follows `generation`.
///
/// A value from one of the task's `vars:`, `bound`, is the counter as it was read at the task's
/// start, so it claims that nothing has written the object since, which does not depend on timing.
///
/// `uid`, `creationTimestamp` and `selfLink` are left out: a pinned value fails on the first run,
/// every time, which needs no lint. So is `managedFields`, which names who wrote what and can be a
/// deliberate claim.
fn check_cluster_counters(
    at: &str,
    where_: &str,
    expected: &Value,
    bound: &HashMap<String, String>,
) -> Vec<Finding> {
    let is_pinned = |value: &Value| {
        !crate::assertion::is_matcher(value)
            && !value
                .as_str()
                .is_some_and(|text| bound.values().any(|placeholder| placeholder == text))
    };
    let mut pinned = Vec::new();
    if let Some(metadata) = expected.get("metadata") {
        for field in ["generation", "resourceVersion"] {
            if metadata.get(field).is_some_and(is_pinned) {
                pinned.push(format!("metadata.{field}"));
            }
        }
    }
    if let Some(status) = expected.get("status") {
        walk_observed_generations(status, "status", &is_pinned, &mut pinned);
    }

    pinned
        .into_iter()
        .map(|path| {
            Finding::warning(
                at,
                format!(
                    "{where_}: '{path}' is advanced by the cluster, so whether it matches depends \
                     on timing"
                ),
            )
        })
        .collect()
}

fn walk_observed_generations(
    value: &Value,
    path: &str,
    is_pinned: &dyn Fn(&Value) -> bool,
    found: &mut Vec<String>,
) {
    match value {
        Value::Mapping(map) => {
            for (key, child) in map {
                let Some(key) = key.as_str() else { continue };
                let child_path = format!("{path}.{key}");
                if key == "observedGeneration" {
                    if is_pinned(child) {
                        found.push(child_path);
                    }
                    continue;
                }
                walk_observed_generations(child, &child_path, is_pinned, found);
            }
        }
        Value::Sequence(items) => {
            for (index, item) in items.iter().enumerate() {
                walk_observed_generations(item, &format!("{path}[{index}]"), is_pinned, found);
            }
        }
        _ => {}
    }
}

/// The kube-apiserver's own groups with a dot in the name. `.k8s.io` alone does not make a group
/// built in: `gateway.networking.k8s.io` and `snapshot.storage.k8s.io` are custom resources, which
/// keep an empty list.
const BUILT_IN_K8S_IO_GROUPS: &[&str] = &[
    "admissionregistration.k8s.io",
    "apiextensions.k8s.io",
    "apiregistration.k8s.io",
    "authentication.k8s.io",
    "authorization.k8s.io",
    "certificates.k8s.io",
    "coordination.k8s.io",
    "discovery.k8s.io",
    "events.k8s.io",
    "flowcontrol.apiserver.k8s.io",
    "internal.apiserver.k8s.io",
    "networking.k8s.io",
    "node.k8s.io",
    "rbac.authorization.k8s.io",
    "resource.k8s.io",
    "scheduling.k8s.io",
    "storage.k8s.io",
    "storagemigration.k8s.io",
];

/// An empty list where the API server never keeps one: in any object's `metadata`, and anywhere in
/// a built-in kind, whose Go types leave an empty list out. An empty list matches only an empty
/// one, so the field is missing and the assertion fails to its deadline.
fn check_dropped_empty_lists(
    at: &str,
    where_: &str,
    api_version: &str,
    expected: &Value,
) -> Vec<Finding> {
    let built_in = match api_version.rsplit_once('/') {
        None => true,
        Some((group, _)) => !group.contains('.') || BUILT_IN_K8S_IO_GROUPS.contains(&group),
    };
    let mut findings = Vec::new();
    let Some(fields) = expected.as_mapping() else {
        return findings;
    };
    for (key, value) in fields {
        let Some(key) = key.as_str() else {
            continue;
        };
        if built_in || key == "metadata" {
            walk_empty_lists(value, key, &mut |path| {
                findings.push(Finding::warning(
                    at,
                    format!(
                        "{where_}: '{path}: []' cannot match, because the API server leaves an \
                         empty list out of {}, so the field is missing: \
                         '{{$jig/absent: true}}' says there is none",
                        if built_in {
                            "a built-in kind"
                        } else {
                            "metadata"
                        }
                    ),
                ));
            });
        }
    }
    findings
}

/// Calls `found` with the path of every empty list in `value`, not looking into a directive.
fn walk_empty_lists(value: &Value, path: &str, found: &mut impl FnMut(&str)) {
    match value {
        Value::Sequence(items) if items.is_empty() => found(path),
        Value::Sequence(items) => {
            for (index, item) in items.iter().enumerate() {
                walk_empty_lists(item, &format!("{path}[{index}]"), found);
            }
        }
        Value::Mapping(map) => {
            for (key, child) in map {
                let Some(key) = key.as_str() else {
                    continue;
                };
                if key.starts_with("$jig/") {
                    continue;
                }
                walk_empty_lists(child, &format!("{path}.{key}"), found);
            }
        }
        _ => {}
    }
}

/// Every `$jig/regex` pattern in a value, at any depth.
fn walk_patterns(value: &Value, found: &mut impl FnMut(&str)) {
    match value {
        Value::Mapping(map) => {
            for (key, child) in map {
                if key.as_str() == Some(REGEX_KEY)
                    && let Some(pattern) = child.as_str()
                {
                    found(pattern);
                    continue;
                }
                walk_patterns(child, found);
            }
        }
        Value::Sequence(items) => {
            for item in items {
                walk_patterns(item, found);
            }
        }
        _ => {}
    }
}
