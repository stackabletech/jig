//! Facts about the cluster jig is pointed at.
//!
//! A *dimension* varies a test across values; a *fact* describes the target. `openshift` is a fact,
//! so nothing expands over it.
//!
//! Exposed to templates and `if:` conditions as `facts.cluster.<name>`. Detected rather than
//! declared, and printed at startup with where each value came from: a run that behaves differently
//! must say why.

use std::{collections::HashMap, fmt::Write};

use anyhow::{Result, bail};

/// Where a fact's value came from, for reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Detected,
    Overridden,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::Detected => "detected",
            Self::Overridden => "overridden",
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
/// Public so a test can check each one is documented; see `Directive::ALL` for the same idea.
pub const KNOWN_FACTS: &[&str] = &["openshift"];

impl ClusterFacts {
    /// Derive facts from the cluster's API groups.
    ///
    /// Pure: fetching the groups is the reactor's job, so this stays testable without a cluster.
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
                other => bail!("fact '{other}' is known but has no detector"),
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
            .map(|name| format!("{name}={} ({})", self.value(name), self.source_of(name)))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The `--fact` flags that gave a fact its value, each with a leading space. A detected fact
    /// gets none, since a run on the same cluster detects it again.
    pub fn override_flags(&self) -> String {
        let mut flags = String::new();
        for name in KNOWN_FACTS {
            if matches!(self.sources.get(*name), Some(Source::Overridden)) {
                let _ = write!(flags, " --fact {name}={}", self.value(name));
            }
        }
        flags
    }

    fn value(&self, name: &str) -> bool {
        match name {
            "openshift" => self.openshift,
            _ => false,
        }
    }

    /// The `facts` template value: `facts.cluster.<name>`.
    ///
    /// Nested under `cluster` so facts about another subject can be added without a new top-level
    /// name.
    pub fn to_template_value(&self) -> yaml_serde::Value {
        let mut cluster = yaml_serde::Mapping::new();
        cluster.insert("openshift".into(), self.openshift.into());

        let mut facts = yaml_serde::Mapping::new();
        facts.insert("cluster".into(), yaml_serde::Value::Mapping(cluster));
        yaml_serde::Value::Mapping(facts)
    }
}

/// Whether an API group identifies OpenShift.
///
/// Matched on the group's domain, not a substring: `openshift.example.com` is somebody's CRD.
fn is_openshift_group(api_group: &str) -> bool {
    let group = api_group.split('/').next().unwrap_or_default();
    group == "openshift.io" || group.ends_with(".openshift.io")
}
