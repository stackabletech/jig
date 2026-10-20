//! Checks that need a cluster but must run before one object is applied.
//!
//! Scope is only knowable from the cluster's own discovery, so none of this can be a `jig lint`
//! check.
use std::collections::{HashMap, HashSet};

use anyhow::Result;
use yaml_serde::Value;

use crate::{
    config::{Config, Scenario, Step, TestCase, matrix_combinations, merge_consts},
    facts::ClusterFacts,
    manifest::{ManifestDocument, parse_manifest_documents},
    reactor::{Reactor, ResourceScope},
    template::TemplateRenderer,
};

/// A namespace value no real template would produce, rendered in place of `{{ namespace }}` so a
/// name that carries the namespace is recognised whatever surrounds it — `{{ namespace }}-auth`, a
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

/// What the check found. `warnings` names what it could not judge: a kind the cluster could not
/// resolve, or a file that only renders once its task runs.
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

/// Finds every cluster-scoped object in `cases` whose name does not carry `{{ namespace }}`.
///
/// Walks every combination each case expands to under `overrides` and `preset_default`, even when
/// the run executes only one, and ignores `if:` conditions. Files that cannot be read or parsed are skipped, since the run reports the same
/// error; a file that cannot be rendered yet, because it reads `{{ vars.* }}`, becomes a warning.
/// Fails only when a scenario file or its dimensions are invalid.
pub async fn check_cluster_scoped_names(
    config: &Config,
    cases: &[TestCase],
    overrides: &HashMap<String, String>,
    preset_default: Option<&str>,
    facts: &ClusterFacts,
    reactor: &dyn Reactor,
) -> Result<Report> {
    let mut report = Report::default();
    let mut seen: HashSet<Violation> = HashSet::new();
    let mut warned: HashSet<String> = HashSet::new();

    for case in cases {
        let scenario = Scenario::from_file(&case.scenario_file)?;
        let consts = merge_consts(&config.consts, &scenario.consts, &config.dimensions)?;
        let combinations = matrix_combinations(config, &scenario, overrides, preset_default)?;

        for dimensions in &combinations {
            let renderer = TemplateRenderer::new(SENTINEL, &consts, dimensions, facts, &case.dir)?;

            for task in &scenario.tasks {
                for step in &task.steps {
                    let Step::Manifests(manifests) = step else {
                        continue;
                    };
                    let Ok(raw) = std::fs::read_to_string(case.dir.join(&manifests.path)) else {
                        continue;
                    };
                    let yaml = match renderer.render_string(&raw) {
                        Ok(yaml) => yaml,
                        Err(e) => {
                            let key = format!("{}:{}", case.name, manifests.path);
                            if warned.insert(key) {
                                report.warnings.push(format!(
                                    "{} in case {} could not be rendered before the run ({e:#}), \
                                     so its objects were not checked. A file reading \
                                     {{{{ vars.* }}}} renders only once its task runs. A \
                                     cluster-scoped object in it must carry {{{{ namespace }}}} \
                                     in its name or be listed under cluster_scoped.allow.",
                                    manifests.path, case.name
                                ));
                            }
                            continue;
                        }
                    };
                    let Ok(docs) = parse_manifest_documents(&yaml) else {
                        continue;
                    };

                    for doc in &docs {
                        let ManifestDocument::Apply(value) = doc else {
                            continue;
                        };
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
                        let Some(api_version) = value.get("apiVersion").and_then(Value::as_str)
                        else {
                            continue;
                        };

                        if config
                            .cluster_scoped
                            .allow
                            .iter()
                            .any(|entry| entry.matches(api_version, kind, name))
                        {
                            continue;
                        }

                        if warned.contains(&format!("{api_version}/{kind}")) {
                            continue;
                        }
                        match reactor.scope_of(api_version, kind).await {
                            Ok(ResourceScope::Namespaced) => continue,
                            Ok(ResourceScope::Cluster) => {}
                            Err(e) => {
                                let key = format!("{api_version}/{kind}");
                                if warned.insert(key.clone()) {
                                    report.warnings.push(format!(
                                        "{key} could not be resolved against the cluster ({e:#}), \
                                         so its scope was not checked. If it is cluster-scoped, \
                                         its name must carry {{{{ namespace }}}} or be listed \
                                         under cluster_scoped.allow."
                                    ));
                                }
                                continue;
                            }
                        }

                        if !name.contains(SENTINEL) {
                            let violation = Violation {
                                case: case.name.clone(),
                                task: task.id.clone(),
                                path: manifests.path.clone(),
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
        }
    }

    Ok(report)
}
