//! Facts about the cluster jig is pointed at.
//!
//! A *dimension* says "vary this test across these values". A *fact* says "this is what the target
//! is". `openshift` is the latter and was modelled as the former upstream, because beku had nothing
//! else — which meant every case carried a value for something nobody chooses, and the matrix
//! expanded over it.
//!
//! Named after the same idea in Ansible and Puppet, and separated from provided input the way every
//! comparable tool separates it: Salt's grains from its pillar, Terraform's `data` from its `var`,
//! Helm's `.Capabilities` from its `.Values`. Exposed to templates and `if:` conditions as
//! `facts.cluster.<name>`; `env` was not reused because it already means process environment
//! variables.
//!
//! Detected, not declared — but never silently. jig prints what it found and where each value came
//! from, because a run that behaves differently for reasons it did not mention is the failure mode
//! this whole idea risks introducing.

use anyhow::{bail, Result};
use std::collections::HashMap;

/// Where a fact's value came from, for reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Detected,
    Overridden,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::Detected => "detected",
            Source::Overridden => "overridden",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClusterFacts {
    /// Whether the target is an OpenShift cluster. Tests branch on it for the pod-security label
    /// OpenShift needs and nothing else does.
    pub openshift: bool,
    sources: HashMap<String, Source>,
}

/// Every fact jig knows how to report, so a typo in an override can be caught and named.
/// Public so a test can check each one is documented; see `KNOWN_DIRECTIVES` for the same idea.
pub const KNOWN_FACTS: &[&str] = &["openshift"];

impl ClusterFacts {
    /// Derive facts from the cluster's API groups.
    ///
    /// Pure on purpose: fetching the groups is the reactor's job, deciding what they mean is not,
    /// and this way the interesting half is testable without a cluster.
    pub fn detect(api_groups: &[String]) -> Self {
        let openshift = api_groups.iter().any(|group| is_openshift_group(group));

        Self {
            openshift,
            sources: KNOWN_FACTS
                .iter()
                .map(|name| (name.to_string(), Source::Detected))
                .collect(),
        }
    }

    /// Apply `--fact name=value` overrides, for when detection is wrong or a code path is wanted
    /// deliberately.
    pub fn apply_overrides(&mut self, overrides: &HashMap<String, String>) -> Result<()> {
        for (name, value) in overrides {
            if !KNOWN_FACTS.contains(&name.as_str()) {
                bail!(
                    "unknown fact '{name}' — jig knows: {}",
                    KNOWN_FACTS.join(", ")
                );
            }
            let parsed = match value.as_str() {
                "true" => true,
                "false" => false,
                other => bail!("fact '{name}' must be true or false, got '{other}'"),
            };

            match name.as_str() {
                "openshift" => self.openshift = parsed,
                // KNOWN_FACTS is checked above, so this is unreachable rather than defensive.
                other => bail!("fact '{other}' is known but not wired up"),
            }
            self.sources.insert(name.clone(), Source::Overridden);
        }
        Ok(())
    }

    /// How this fact's value was arrived at: `detected` or `overridden`.
    pub fn source_of(&self, name: &str) -> &'static str {
        self.sources
            .get(name)
            .copied()
            .unwrap_or(Source::Detected)
            .as_str()
    }

    /// One line per fact, for printing at the start of a run. A bare value does not explain itself:
    /// "false" and "false, because nothing detected it" read very differently when a task was
    /// skipped and you are working out why.
    pub fn summary(&self) -> String {
        KNOWN_FACTS
            .iter()
            .map(|name| {
                let value = match *name {
                    "openshift" => self.openshift,
                    _ => false,
                };
                format!("{name}={value} ({})", self.source_of(name))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The `facts` template value: `facts.cluster.<name>`.
    ///
    /// Nested under `cluster` so a later subject — facts about installed operators, about the host
    /// jig runs on — does not need a new top-level name. That flat-to-nested migration is one both
    /// Ansible and Puppet had to make after collisions, and it is cheaper to start nested.
    pub fn to_template_value(&self) -> serde_yaml::Value {
        let mut cluster = serde_yaml::Mapping::new();
        cluster.insert("openshift".into(), self.openshift.into());

        let mut facts = serde_yaml::Mapping::new();
        facts.insert("cluster".into(), serde_yaml::Value::Mapping(cluster));
        serde_yaml::Value::Mapping(facts)
    }
}

/// Whether an API group identifies OpenShift.
///
/// Matched on the group's domain rather than a substring: `openshift.example.com` is somebody's CRD
/// and `notopenshift.io` is not OpenShift either.
fn is_openshift_group(api_group: &str) -> bool {
    let group = api_group.split('/').next().unwrap_or_default();
    group == "openshift.io" || group.ends_with(".openshift.io")
}
