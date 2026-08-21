//! Checks that need a cluster but must run before one object is applied.
//!
//! The one check here is that every cluster-scoped object a run would apply has a name that varies
//! per combination. A fixed-named cluster-scoped object is shared by every combination that applies
//! it, so the first to finish deletes it out from under the rest — the race this exists to stop.
//! Scope is only knowable from the cluster's own discovery, so this cannot be a `jig lint` check.
use std::collections::{HashMap, HashSet};

use anyhow::Result;
use yaml_serde::Value;

use crate::{
    config::{
        Config, Scenario, Step, TestCase, apply_preset_default, expand_matrix_with_pins,
        merge_consts,
    },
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

/// What the check found. `warnings` names what the check could not judge: a kind whose scope the
/// cluster could not resolve — a CRD a task installs later, say — or a file that only renders once
/// its task runs. Surfaced rather than dropped: a silent skip reads as "checked and fine".
#[derive(Debug, Default)]
pub struct Report {
    pub violations: Vec<Violation>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn is_empty(&self) -> bool {
        self.violations.is_empty()
    }
}

/// Check every cluster-scoped object the filtered cases would apply, across every combination.
///
/// Every combination, not just the default: a manifest can gate a document behind a dimension, so a
/// fixed-named object may appear only under one value. `if:` conditions are not evaluated, so a
/// task this cluster would skip is still checked — the collision it would cause is real wherever
/// the condition holds. Reading and parsing errors are left to the
/// run, which hits the same error and reports it where it happens. A render error is a warning
/// instead, not a silent skip: a file reading `{{ vars.* }}` renders only once its task has read
/// the values from the live cluster, so the run may apply what this check could not see.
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
        let pins = apply_preset_default(
            &config.dimensions,
            &scenario.dimensions,
            overrides,
            preset_default,
        )?;
        let combinations =
            expand_matrix_with_pins(&config.dimensions, &scenario.dimensions, &pins)?;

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
                    let Ok(yaml) = renderer.render_string(&raw) else {
                        let key = format!("{}:{}", case.name, manifests.path);
                        if warned.insert(key) {
                            report.warnings.push(format!(
                                "{} in case {} did not render outside a run — {{{{ vars.* }}}} \
                                 is only known once its task runs — so its objects were not \
                                 checked. A cluster-scoped object in it must carry \
                                 {{{{ namespace }}}} in its name or be listed under \
                                 cluster_scoped.allow.",
                                manifests.path, case.name
                            ));
                        }
                        continue;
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
                        let api_version = value
                            .get("apiVersion")
                            .and_then(Value::as_str)
                            .unwrap_or("");

                        if config
                            .cluster_scoped
                            .allow
                            .iter()
                            .any(|entry| entry.matches(api_version, kind, name))
                        {
                            continue;
                        }

                        match reactor.scope_of(api_version, kind).await {
                            Ok(ResourceScope::Namespaced) => continue,
                            Ok(ResourceScope::Cluster) => {}
                            Err(_) => {
                                let key = format!("{api_version}/{kind}");
                                if warned.insert(key.clone()) {
                                    report.warnings.push(format!(
                                        "{key} could not be resolved against the cluster, so its \
                                         scope was not checked. If it is cluster-scoped, its name \
                                         must carry {{{{ namespace }}}} or be listed under \
                                         cluster_scoped.allow."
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
