//! Everything that can be checked about a suite without a cluster, reported all at once.
//!
//! `jig render` already parses and validates *one* case, and fails on the first problem — which is
//! right for a command whose output you are about to read. A linter answers a different question:
//! is this suite sound, all of it, before anyone spends a cluster run. So this walks every case and
//! collects, rather than stopping.
//!
//! Deliberately structural. Whether an assertion is *meaningful* — whether it could ever fail — is a
//! separate and much harder question, and the cases worth catching are not statically visible: a
//! shell script that greps for a string, an assertion on a field that is always present. The one
//! slice that is visible is here, a pattern that matches any input, and the rest is its own task.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_yaml::Value;

use crate::assertion::REGEX_KEY;
use crate::config::{Config, Scenario, Step, TestCase, resolve_dimensions};
use crate::manifest::{ManifestDocument, parse_manifest_documents};
use crate::template::TemplateRenderer;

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
            Severity::Error => "error",
            Severity::Warning => "warning",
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
    fn error(location: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            location: location.into(),
            message: message.into(),
        }
    }

    fn warning(location: impl Into<String>, message: impl Into<String>) -> Self {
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
/// on — a suite that works is not broken because one pattern is lazy.
pub fn has_errors(findings: &[Finding]) -> bool {
    findings.iter().any(|f| f.severity == Severity::Error)
}

/// `jig.yaml` against the cases that exist: a preset naming a case nobody has, a pinned dimension
/// nobody declared, a dimension nothing uses.
fn check_config(config: &Config, cases: &[TestCase]) -> Vec<Finding> {
    let mut findings = Vec::new();
    let known_cases: HashSet<&str> = cases.iter().map(|c| c.name.as_str()).collect();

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
            match config.dimensions.get(dimension) {
                None => findings.push(Finding::error(
                    &at,
                    format!("pins dimension '{dimension}', which is not declared"),
                )),
                // The same two calls the run path makes, in the same order: `resolve_overrides`
                // expands a selector like `last` into a literal, and only then is the literal
                // checked against the declared values. Checking with the second alone reports
                // `last` as an undeclared value, which is how this first went wrong.
                Some(_) => {
                    let raw = HashMap::from([(dimension.clone(), value.clone())]);
                    match crate::config::resolve_overrides(&config.dimensions, &raw) {
                        Err(error) => findings.push(Finding::error(&at, format!("{error:#}"))),
                        Ok(resolved) => {
                            let declared = [crate::config::ScenarioDimension {
                                name: dimension.clone(),
                                selector: None,
                            }];
                            if let Err(error) =
                                resolve_dimensions(&config.dimensions, &declared, &resolved)
                            {
                                findings.push(Finding::error(&at, format!("{error:#}")));
                            }
                        }
                    }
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
    let used: HashSet<String> = cases
        .iter()
        .filter_map(|case| Scenario::from_file(&case.scenario_file).ok())
        .flat_map(|scenario| scenario.dimensions.into_iter().map(|d| d.name))
        .collect();

    for name in config.dimensions.keys() {
        if !used.contains(name) {
            findings.push(Finding::warning(
                "jig.yaml",
                format!("dimension '{name}' is declared and used by no case"),
            ));
        }
    }

    findings
}

/// One case: does it parse, is its DAG sound, do its files exist, do its manifests survive the
/// parser, and does any assertion claim less than it appears to.
fn check_case(config: &Config, case: &TestCase) -> Vec<Finding> {
    let at = &case.name;

    let scenario = match Scenario::from_file(&case.scenario_file) {
        Ok(scenario) => scenario,
        Err(error) => return vec![Finding::error(at, format!("{error:#}"))],
    };

    let mut findings = Vec::new();

    // Unknown `needs:` and cycles are both this call, and both stop the case being runnable.
    if let Err(error) = crate::dag::TaskDag::build(&scenario.tasks) {
        findings.push(Finding::error(at, format!("{error:#}")));
    }

    let dimensions = match resolve_dimensions(&config.dimensions, &scenario.dimensions, &HashMap::new())
    {
        Ok(dimensions) => dimensions,
        Err(error) => {
            findings.push(Finding::error(at, format!("{error:#}")));
            return findings;
        }
    };

    let consts = match crate::config::merge_consts(&config.consts, &scenario.consts, &config.dimensions) {
        Ok(consts) => consts,
        Err(error) => {
            findings.push(Finding::error(at, format!("{error:#}")));
            return findings;
        }
    };

    // The same undetected facts `render` uses: no cluster, so a fact-dependent `if:` takes its false
    // branch. That is a limit on what lint can see, not a claim that the branch is dead.
    let renderer = match TemplateRenderer::new(
        "jig-lint-ns",
        &consts,
        &dimensions,
        &crate::facts::ClusterFacts::detect(&[]),
        &case.dir,
    ) {
        Ok(renderer) => renderer,
        Err(error) => {
            findings.push(Finding::error(at, format!("{error:#}")));
            return findings;
        }
    };

    for task in &scenario.tasks {
        for step in &task.steps {
            findings.extend(check_step(at, &task.id, step, &case.dir, &renderer));
        }
    }

    findings
}

fn check_step(
    at: &str,
    task: &str,
    step: &Step,
    case_dir: &Path,
    renderer: &TemplateRenderer,
) -> Vec<Finding> {
    let mut findings = Vec::new();

    match step {
        Step::Manifests(manifests) => {
            let path = case_dir.join(&manifests.path);
            let content = match std::fs::read_to_string(&path) {
                Ok(content) => content,
                Err(_) => {
                    findings.push(Finding::error(
                        at,
                        format!("task '{task}' applies '{}', which does not exist", manifests.path),
                    ));
                    return findings;
                }
            };

            let rendered = match renderer.render_string(&content) {
                Ok(rendered) => rendered,
                Err(error) => {
                    findings.push(Finding::error(
                        at,
                        format!("task '{task}', {}: {error:#}", manifests.path),
                    ));
                    return findings;
                }
            };

            match parse_manifest_documents(&rendered) {
                Err(error) => findings.push(Finding::error(
                    at,
                    format!("task '{task}', {}: {error:#}", manifests.path),
                )),
                Ok(documents) => {
                    for document in documents {
                        if let ManifestDocument::Assert(spec) = document {
                            findings.extend(check_patterns(
                                at,
                                &format!("{}, {}/{}", manifests.path, spec.kind, spec.name),
                                &spec.expected_fields,
                            ));
                        }
                    }
                }
            }
        }
        // A `program:` is copied into a pod and run, so a missing one fails the task at run time —
        // after a cluster, a namespace and whatever the task depended on. It is a stat call to know
        // sooner.
        Step::Run(run) => findings.extend(missing_file(
            at,
            task,
            program_of(&run.command),
            "runs program",
            case_dir,
        )),
        Step::Assert(assert) => findings.extend(missing_file(
            at,
            task,
            program_of(&assert.command),
            "asserts with program",
            case_dir,
        )),
        Step::Helm(helm) => findings.extend(missing_file(
            at,
            task,
            helm.values.as_deref(),
            "installs a chart with values file",
            case_dir,
        )),
        // Nothing to check statically: the target is named in the document itself and the object it
        // patches is created by an earlier step, which only a cluster can confirm.
        Step::Patch(_) => {}
    }

    findings
}

/// The script a step runs inside a pod, when it runs one rather than a shell command.
fn program_of(command: &crate::config::Command) -> Option<&str> {
    match command {
        crate::config::Command::Program(program) => Some(&program.program),
        crate::config::Command::Shell(_) => None,
    }
}

fn missing_file(
    at: &str,
    task: &str,
    path: Option<&str>,
    what: &str,
    case_dir: &Path,
) -> Vec<Finding> {
    match path {
        Some(path) if !case_dir.join(path).exists() => vec![Finding::error(
            at,
            format!("task '{task}' {what} '{path}', which does not exist"),
        )],
        _ => Vec::new(),
    }
}

/// Patterns that match any input, anywhere in an assertion's expected fields.
///
/// The whole of what lint can say about whether an assertion is meaningful. `compile_pattern`
/// anchors both ends, so a pattern of `.*` matches every possible value — the assertion is then only
/// claiming the field exists, which `$jig/notEmpty` or declaring nothing says honestly.
fn check_patterns(at: &str, where_: &str, expected: &Value) -> Vec<Finding> {
    let mut findings = Vec::new();
    walk_patterns(expected, &mut |pattern| {
        match classify_pattern(pattern) {
            Vacuity::Anything => findings.push(Finding::warning(
                at,
                format!(
                    "{where_}: pattern '{pattern}' matches any value, so the assertion only claims \
                     the field exists — declare nothing, or say what it must be"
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
        }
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
/// Deciding whether an arbitrary regex matches everything is a different problem and not worth
/// solving; what this catches is ordinary laziness, which is what actually appears in a test.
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
