//! Checks that need a cluster but must run before one object is applied.
//!
//! Whether a kind exists and what its scope is are only knowable from the cluster's own discovery,
//! so none of this can be a `jig lint` check.
use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::Result;
use yaml_serde::Value;

use crate::{
    config::{
        Config, RunConfig, Scenario, Step, Task, TestCase, matrix_combinations, merge_consts,
        run_combinations,
    },
    facts::ClusterFacts,
    lint::applied_status,
    manifest::{ManifestDocument, ManifestFileError, read_manifest_file},
    reactor::{Reactor, ResourceScope},
    template::{TemplateRenderer, var_placeholders},
};

/// A namespace value no real template would produce, rendered in place of `{{ namespace }}` so a
/// name that carries the namespace is recognised whatever surrounds it: `{{ namespace }}-auth`, a
/// filter, any whitespace. Its absence means the name does not vary per combination.
const SENTINEL: &str = "jig-ns-sentinel";

/// A cluster-scoped object whose name does not carry the namespace.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Violation {
    pub case: String,
    pub task: String,
    pub path: String,
    pub kind: String,
    pub name: String,
}

/// What the check found. `warnings` names what it could not judge, a kind the cluster could not
/// resolve or a file that cannot be rendered, a cluster-scoped object that declares
/// a `metadata.namespace`, and an applied document that declares `status`, both of which the API
/// server discards.
#[derive(Debug, Default)]
pub struct Report {
    pub violations: Vec<Violation>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn has_violations(&self) -> bool {
        !self.violations.is_empty()
    }
}

/// What [`check_cluster_scoped_names`] has warned about, so each is said once across combinations.
#[derive(PartialEq, Eq, Hash)]
enum Warned {
    Unrenderable {
        case: String,
        path: String,
    },
    AppliedStatus {
        case: String,
        path: String,
        index: usize,
    },
    /// Keyed by document, not by name, which differs per combination when it carries a dimension.
    ClusterScopedNamespace {
        case: String,
        path: String,
        index: usize,
    },
    UnresolvedKind {
        api_version: String,
        kind: String,
    },
}

/// Finds every cluster-scoped object in `cases` whose name does not carry `{{ namespace }}`.
///
/// Walks every combination each case expands to under `overrides` and `preset_others`, even when
/// the run executes only one, and ignores `if:` conditions. A kind whose CRD the case applies takes
/// the scope that CRD declares, whether or not the cluster serves it yet. Files that cannot be read
/// or parsed are skipped, since the run reports the same error, and a file that cannot be rendered
/// becomes a warning. A `vars:` binding renders as a placeholder carrying no namespace.
/// Fails only when a scenario file or its dimensions are invalid.
pub async fn check_cluster_scoped_names(
    config: &RunConfig,
    cases: &[TestCase],
    overrides: &HashMap<String, String>,
    preset_others: Option<&str>,
    facts: &ClusterFacts,
    reactor: &dyn Reactor,
) -> Result<Report> {
    let mut report = Report::default();
    let mut seen: HashSet<Violation> = HashSet::new();
    let mut warned: HashSet<Warned> = HashSet::new();

    for case in cases {
        let scenario = Scenario::from_file(&case.scenario_file)?;
        let consts = merge_consts(config, &scenario)?;
        let combinations = matrix_combinations(config, &scenario, overrides, preset_others)?;

        for dimensions in &combinations {
            let renderer = TemplateRenderer::new(SENTINEL, &consts, dimensions, facts, &case.dir)
                .with_suite_dimensions(config.dimensions.keys())
                .with_namespaces(&scenario.extra_namespaces(SENTINEL))
                .with_operators_placeholder(&scenario)
                .with_release(config.command_line.release.as_deref());

            // Collected first, so a kind can take its scope from a CRD anywhere in the case.
            let mut documents: Vec<(&str, &str, usize, Value)> = Vec::new();
            for task in &scenario.tasks {
                // A `vars:` binding is read from the cluster once its task runs. Its placeholder
                // keeps the file renderable, and carries no namespace, so a name built from it is a
                // violation.
                let renderer = renderer.with_placeholder_vars(&var_placeholders(task, ""));
                for step in &task.steps {
                    let Step::Manifests(manifests) = step else {
                        continue;
                    };
                    let docs = match read_manifest_file(&case.dir, &manifests.path, &renderer) {
                        Ok(file) => file.documents,
                        Err(ManifestFileError::Read(_) | ManifestFileError::Parse { .. }) => {
                            continue;
                        }
                        Err(ManifestFileError::Render(e)) => {
                            if warned.insert(Warned::Unrenderable {
                                case: case.name.clone(),
                                path: manifests.path.clone(),
                            }) {
                                report.warnings.push(format!(
                                    "{} in case {} could not be rendered before the run ({e:#}), \
                                     so its objects were not checked. A cluster-scoped object in \
                                     it must carry {{{{ namespace }}}} in its name or be listed \
                                     under cluster_scoped.allow.",
                                    manifests.path, case.name
                                ));
                            }
                            continue;
                        }
                    };
                    for (index, doc) in docs.into_iter().enumerate() {
                        if let ManifestDocument::Apply(value) = doc {
                            if let Some(why) = applied_status(&value, index)
                                && warned.insert(Warned::AppliedStatus {
                                    case: case.name.clone(),
                                    path: manifests.path.clone(),
                                    index,
                                })
                            {
                                report.warnings.push(format!(
                                    "{} (case {}, task {}): {}",
                                    manifests.path,
                                    case.name,
                                    task.id,
                                    why.replace(SENTINEL, "{{ namespace }}")
                                ));
                            }
                            documents.push((&task.id, &manifests.path, index, value));
                        }
                    }
                }
            }

            for (task, path, index, value) in &documents {
                let (Some(kind), Some(name)) = (
                    value.get("kind").and_then(Value::as_str),
                    value
                        .get("metadata")
                        .and_then(|m| m.get("name"))
                        .and_then(Value::as_str),
                ) else {
                    continue;
                };
                // Without one the apply fails, with a better message than this could give.
                let Some(api_version) = value.get("apiVersion").and_then(Value::as_str) else {
                    continue;
                };

                if config
                    .file
                    .cluster_scoped
                    .allow
                    .iter()
                    .any(|entry| entry.matches(api_version, kind, name))
                {
                    continue;
                }

                let declared = documents
                    .iter()
                    .find_map(|(_, _, _, crd)| crd_scope(crd, api_version, kind));
                let scope = if let Some(scope) = declared {
                    scope
                } else {
                    let unresolved = Warned::UnresolvedKind {
                        api_version: api_version.to_string(),
                        kind: kind.to_string(),
                    };
                    if warned.contains(&unresolved) {
                        continue;
                    }
                    match served_scope(&config.file, reactor, api_version, kind).await {
                        Ok(scope) => scope,
                        Err(why) => {
                            warned.insert(unresolved);
                            report.warnings.push(format!(
                                "{api_version}/{kind} {why}, so its scope was not checked. If it \
                                 is cluster-scoped, its name must carry {{{{ namespace }}}} or be \
                                 listed under cluster_scoped.allow."
                            ));
                            continue;
                        }
                    }
                };

                if scope == ResourceScope::Cluster
                    && let Some(namespace) = value.get("metadata").and_then(|m| m.get("namespace"))
                {
                    let shown = |s: &str| s.replace(SENTINEL, "{{ namespace }}");
                    let namespace = match namespace.as_str() {
                        Some(namespace) => shown(namespace),
                        None => yaml_serde::to_string(namespace)
                            .map_or_else(|_| "?".to_string(), |s| s.trim_end().to_string()),
                    };
                    if warned.insert(Warned::ClusterScopedNamespace {
                        case: case.name.clone(),
                        path: (*path).to_string(),
                        index: *index,
                    }) {
                        report.warnings.push(format!(
                            "{kind}/{} in {path} (case {}, task {task}) declares metadata.namespace \
                             {namespace}, which the API server discards because {kind} is \
                             cluster-scoped. Remove it: only the name keeps combinations apart.",
                            shown(name),
                            case.name
                        ));
                    }
                }

                if scope == ResourceScope::Cluster && !name.contains(SENTINEL) {
                    let violation = Violation {
                        case: case.name.clone(),
                        task: (*task).to_string(),
                        path: (*path).to_string(),
                        kind: kind.to_string(),
                        name: name.to_string(),
                    };
                    if seen.insert(violation.clone()) {
                        report.violations.push(violation);
                    }
                }
            }
        }
    }

    Ok(report)
}

/// The scope the cluster serves `kind` at, or why it cannot say.
async fn served_scope(
    config: &Config,
    reactor: &dyn Reactor,
    api_version: &str,
    kind: &str,
) -> std::result::Result<ResourceScope, String> {
    // `serves` first, because it tells a kind that is not served from any other failure, and kube's
    // error for the former is a 404 dump that says nothing the kind name does not. A served kind's
    // discovery is cached, so `scope_of` after it asks the cluster nothing.
    match reactor.serves(api_version, kind).await {
        Ok(true) => reactor
            .scope_of(api_version, kind)
            .await
            .map_err(|e| format!("could not be resolved against the cluster ({e:#})")),
        Ok(false)
            if config
                .unserved_kinds
                .allow
                .iter()
                .any(|entry| entry.matches(api_version, kind)) =>
        {
            Err("is not served yet, which unserved_kinds.allow permits".to_string())
        }
        Ok(false) => Err("is not served yet".to_string()),
        Err(e) => Err(format!("could not be resolved against the cluster ({e:#})")),
    }
}

/// A kind a case applies that the cluster does not serve, with nothing earlier in the case that
/// could install it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MissingKind {
    pub api_version: String,
    pub kind: String,
    pub case: String,
    pub task: String,
    pub path: String,
}

/// Something in a case that can make a kind servable before a later document applies it.
enum Installer {
    /// A `CustomResourceDefinition` document, for `kind` in `group` at each of `versions`.
    Crd {
        group: String,
        kind: String,
        versions: Vec<String>,
    },
    /// A step whose effect jig cannot see: `helm:`, `run:`, `check:`, or a manifest file that does
    /// not render or parse before the run.
    Opaque,
}

impl Installer {
    fn covers(&self, api_version: &str, kind: &str) -> bool {
        match self {
            Self::Opaque => true,
            Self::Crd {
                group,
                kind: crd_kind,
                versions,
            } => {
                let (doc_group, doc_version) = split_api_version(api_version);
                doc_group == group && kind == crd_kind && versions.iter().any(|v| v == doc_version)
            }
        }
    }
}

/// Where in a case something happens, in the order the executor reaches it within a task.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    task: usize,
    step: usize,
    document: usize,
}

/// What [`check_kinds_served`] found.
#[derive(Debug, Default)]
pub struct KindCheck {
    pub missing: Vec<MissingKind>,
    /// Every `(apiVersion, kind)` the run applies, served or not, for finding the operators the run
    /// depends on.
    pub applied: BTreeSet<(String, String)>,
}

/// Finds every kind the run is about to apply that the cluster does not serve.
///
/// Walks only the combinations this run executes, under `matrix`, and skips a task whose `if:` is
/// false. A kind is not reported when anything that may run before the document could install it:
/// a CRD the case applies, or a `helm:`, `run:` or `check:` step, which jig cannot see into. Steps
/// may run before a document unless they are later in its own task or in a task that needs it.
/// A kind discovery cannot answer for, such as on a refused request, is not reported either.
/// Nor is a kind listed under `unserved_kinds.allow`.
/// Fails only when a scenario file or its dimensions are invalid.
pub async fn check_kinds_served(
    config: &RunConfig,
    cases: &[TestCase],
    overrides: &HashMap<String, String>,
    preset_others: Option<&str>,
    matrix: bool,
    facts: &ClusterFacts,
    reactor: &dyn Reactor,
) -> Result<KindCheck> {
    let mut missing = Vec::new();
    let mut applied_kinds = BTreeSet::new();
    let mut seen: HashSet<MissingKind> = HashSet::new();
    let mut served: HashMap<(String, String), bool> = HashMap::new();

    for case in cases {
        let scenario = Scenario::from_file(&case.scenario_file)?;
        let consts = merge_consts(config, &scenario)?;
        let combinations = run_combinations(config, &scenario, overrides, preset_others, matrix)?;

        for dimensions in &combinations {
            let renderer = TemplateRenderer::new(SENTINEL, &consts, dimensions, facts, &case.dir)
                .with_suite_dimensions(config.dimensions.keys())
                .with_namespaces(&scenario.extra_namespaces(SENTINEL))
                .with_operators_placeholder(&scenario)
                .with_release(config.command_line.release.as_deref());
            let mut installers: Vec<(Position, Installer)> = Vec::new();
            let mut applies: Vec<(Position, String, String, String)> = Vec::new();

            for (task_index, task) in scenario.tasks.iter().enumerate() {
                let task_renderer = renderer.with_placeholder_vars(&var_placeholders(task, ""));
                // An `if:` that fails to evaluate fails its task when the executor reaches it, so its
                // documents are never applied. Its steps still count as installers.
                let runs = match &task.if_condition {
                    Some(condition) => renderer.evaluate_condition(condition),
                    None => Ok(true),
                };
                if matches!(runs, Ok(false)) {
                    continue;
                }

                for (step_index, step) in task.steps.iter().enumerate() {
                    let at = |document| Position {
                        task: task_index,
                        step: step_index,
                        document,
                    };
                    let manifests = match step {
                        Step::Manifests(manifests) => manifests,
                        Step::Run(_) | Step::Check(_) | Step::Helm(_) | Step::Operators(_) => {
                            installers.push((at(0), Installer::Opaque));
                            continue;
                        }
                        Step::Patch(_) | Step::Delete(_) | Step::Operator(_) => continue,
                    };
                    let Ok(docs) = read_manifest_file(&case.dir, &manifests.path, &task_renderer)
                        .map(|file| file.documents)
                    else {
                        installers.push((at(0), Installer::Opaque));
                        continue;
                    };

                    for (doc_index, doc) in docs.iter().enumerate() {
                        let ManifestDocument::Apply(value) = doc else {
                            continue;
                        };
                        let (Some(api_version), Some(kind)) = (
                            value.get("apiVersion").and_then(Value::as_str),
                            value.get("kind").and_then(Value::as_str),
                        ) else {
                            continue;
                        };
                        if kind == "CustomResourceDefinition"
                            && split_api_version(api_version).0 == "apiextensions.k8s.io"
                        {
                            installers.push((at(doc_index), crd_installer(value)));
                        }
                        if runs.is_ok() {
                            applies.push((
                                at(doc_index),
                                api_version.to_string(),
                                kind.to_string(),
                                manifests.path.clone(),
                            ));
                        }
                    }
                }
            }

            for (position, api_version, kind, path) in applies {
                applied_kinds.insert((api_version.clone(), kind.clone()));
                if config
                    .file
                    .unserved_kinds
                    .allow
                    .iter()
                    .any(|entry| entry.matches(&api_version, &kind))
                {
                    continue;
                }
                let installed_earlier = installers.iter().any(|(at, installer)| {
                    may_run_before(&scenario.tasks, *at, position)
                        && installer.covers(&api_version, &kind)
                });
                if installed_earlier {
                    continue;
                }

                let key = (api_version.clone(), kind.clone());
                let is_served = if let Some(answer) = served.get(&key) {
                    *answer
                } else {
                    // An error is not evidence the CRD is missing, so it never refuses.
                    let answer = reactor.serves(&api_version, &kind).await.unwrap_or(true);
                    served.insert(key, answer);
                    answer
                };
                if is_served {
                    continue;
                }

                let entry = MissingKind {
                    api_version,
                    kind,
                    case: case.name.clone(),
                    task: scenario.tasks[position.task].id.clone(),
                    path,
                };
                if seen.insert(entry.clone()) {
                    missing.push(entry);
                }
            }
        }
    }

    Ok(KindCheck {
        missing,
        applied: applied_kinds,
    })
}

/// The scope `crd` declares for `kind` at `api_version`, or `None` when `crd` is not a CRD that
/// serves it.
fn crd_scope(crd: &Value, api_version: &str, kind: &str) -> Option<ResourceScope> {
    if crd.get("kind").and_then(Value::as_str) != Some("CustomResourceDefinition") {
        return None;
    }
    let installer = crd_installer(crd);
    if matches!(installer, Installer::Opaque) || !installer.covers(api_version, kind) {
        return None;
    }
    match crd.get("spec")?.get("scope")?.as_str()? {
        "Namespaced" => Some(ResourceScope::Namespaced),
        "Cluster" => Some(ResourceScope::Cluster),
        _ => None,
    }
}

/// Every `(apiVersion, kind)` a `CustomResourceDefinition` document serves, empty for any other
/// document or a CRD missing the fields that say.
pub(crate) fn crd_kinds(document: &Value) -> Vec<(String, String)> {
    let is_crd = document.get("kind").and_then(Value::as_str) == Some("CustomResourceDefinition")
        && document
            .get("apiVersion")
            .and_then(Value::as_str)
            .is_some_and(|v| split_api_version(v).0 == "apiextensions.k8s.io");
    if !is_crd {
        return Vec::new();
    }
    match crd_installer(document) {
        Installer::Crd {
            group,
            kind,
            versions,
        } => versions
            .into_iter()
            .map(|version| (format!("{group}/{version}"), kind.clone()))
            .collect(),
        Installer::Opaque => Vec::new(),
    }
}

/// A CRD document as an installer, or `Opaque` when it lacks the fields that say what it serves.
fn crd_installer(crd: &Value) -> Installer {
    let spec = crd.get("spec");
    let group = spec.and_then(|s| s.get("group")).and_then(Value::as_str);
    let kind = spec
        .and_then(|s| s.get("names"))
        .and_then(|n| n.get("kind"))
        .and_then(Value::as_str);
    let versions: Vec<String> = spec
        .and_then(|s| s.get("versions"))
        .and_then(Value::as_sequence)
        .into_iter()
        .flatten()
        .filter_map(|v| v.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();

    match (group, kind) {
        (Some(group), Some(kind)) if !versions.is_empty() => Installer::Crd {
            group: group.to_string(),
            kind: kind.to_string(),
            versions,
        },
        _ => Installer::Opaque,
    }
}

/// Whether something at `earlier` can have happened by the time the executor reaches `later`.
///
/// Within one task, steps and documents run in order. Across tasks, only `needs:` orders them, so
/// anything in a task that does not need `later`'s task may run first.
fn may_run_before(tasks: &[Task], earlier: Position, later: Position) -> bool {
    if earlier.task == later.task {
        return earlier < later;
    }
    !needs_transitively(tasks, &tasks[earlier.task].id, &tasks[later.task].id)
}

fn needs_transitively(tasks: &[Task], task: &str, ancestor: &str) -> bool {
    let mut stack = vec![task];
    let mut visited = HashSet::new();
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(current) = tasks.iter().find(|t| t.id == id) else {
            continue;
        };
        for need in &current.needs {
            if need == ancestor {
                return true;
            }
            stack.push(need);
        }
    }
    false
}

/// `(group, version)`, with the empty group for the core API.
fn split_api_version(api_version: &str) -> (&str, &str) {
    api_version.rsplit_once('/').unwrap_or(("", api_version))
}
