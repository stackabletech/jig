//! The labels and annotations jig puts on what it creates, so the objects belonging to one run can
//! be found again.
//!
//! **Labels are for selecting, annotations are for reading.** A label value is capped at 63
//! characters and admits only alphanumerics with `-`, `_` and `.`, so a value that does not fit is
//! *omitted* rather than mangled: a mangled label still answers a selector, wrongly. The exact
//! value goes in an annotation, which has no charset limit.

use std::collections::HashMap;

use yaml_serde::{Mapping, Value};

use crate::config::CommandLineValues;

/// The domain jig owns on the objects it touches.
///
/// `assertion.rs` strips this prefix from a live object before matching.
pub const PREFIX: &str = "jig.stackable.tech/";

/// Set on everything, including the namespace.
///
/// The one stamp key outside `PREFIX`, which is why `assertion.rs` names it separately when it
/// decides what to strip.
pub const MANAGED_BY_KEY: &str = "app.kubernetes.io/managed-by";
pub const MANAGED_BY_VALUE: &str = "jig";

/// A Kubernetes label value: 63 characters, alphanumeric at both ends, `-`, `_` and `.` inside.
const MAX_LABEL_VALUE: usize = 63;

/// Everything jig stamps on one combination's objects.
///
/// Built once per scenario. The task varies per object, so it is passed in rather than stored.
#[derive(Debug, Clone)]
pub struct Stamp {
    case: String,
    run: String,
    /// The namespace name, which is already unique per combination and doubles as its identifier.
    /// For a cluster-scoped object it is the only thing saying where the object came from.
    combination: String,
    /// Dimension name to value, already reduced to something a label can hold. A dimension whose
    /// value cannot be one is absent here and present in `dimensions_exact`.
    dimensions: Vec<(String, String)>,
    /// Every dimension, exactly as declared, for the annotation.
    dimensions_exact: Vec<(String, String)>,
    command_line: CommandLineValues,
    fact_flags: String,
    max_timeout: Option<std::time::Duration>,
}

impl Stamp {
    pub fn new(
        case: &str,
        run: &str,
        namespace: &str,
        dimensions: &HashMap<String, Value>,
    ) -> Self {
        // Sorted, so the annotation and the reproduce line read the same way twice.
        let mut names: Vec<&String> = dimensions.keys().collect();
        names.sort();

        let mut selectable = Vec::new();
        let mut exact = Vec::new();
        for name in names {
            let raw = dimension_value(&dimensions[name]);
            exact.push((name.clone(), raw.clone()));
            if let Some(value) = label_value(&raw) {
                selectable.push((name.clone(), value));
            }
        }

        Self {
            case: case.to_string(),
            run: run.to_string(),
            combination: namespace.to_string(),
            dimensions: selectable,
            dimensions_exact: exact,
            command_line: CommandLineValues::default(),
            fact_flags: String::new(),
            max_timeout: None,
        }
    }

    /// Marks the values `--add` and `--image` supplied, in the annotations that name them.
    #[must_use]
    pub fn with_command_line(mut self, command_line: &CommandLineValues) -> Self {
        self.command_line = command_line.clone();
        self
    }

    /// Puts the `--fact` flags that overrode a fact into the reproduce annotation.
    #[must_use]
    pub fn with_facts(mut self, facts: &crate::facts::ClusterFacts) -> Self {
        self.fact_flags = facts.override_flags();
        self
    }

    /// Puts `--max-timeout` into the reproduce annotation when the run was given one.
    #[must_use]
    pub fn with_max_timeout(mut self, max_timeout: Option<std::time::Duration>) -> Self {
        self.max_timeout = max_timeout;
        self
    }

    /// Labels for an object, including the task that applied it when there is one.
    ///
    /// The namespace itself is created before any task runs, which is the case for `None`.
    pub fn labels(&self, task: Option<&str>) -> Vec<(String, String)> {
        let mut out = vec![(MANAGED_BY_KEY.to_string(), MANAGED_BY_VALUE.to_string())];

        for (key, value) in [
            ("case", &self.case),
            ("run", &self.run),
            ("combination", &self.combination),
        ] {
            if let Some(value) = label_value(value) {
                out.push((format!("{PREFIX}{key}"), value));
            }
        }

        if let Some(task) = task
            && let Some(value) = label_value(task)
        {
            out.push((format!("{PREFIX}task"), value));
        }

        for (name, value) in &self.dimensions {
            // `dim-` rather than `dimension-`: the key after the prefix is capped at 63 characters
            // too, and the shorter form leaves more of it for the dimension's own name.
            out.push((format!("{PREFIX}dim-{name}"), value.clone()));
        }

        out
    }

    /// Annotations for an object: what a label cannot hold, and what a person wants to read.
    pub fn annotations(&self, manifest: Option<&str>) -> Vec<(String, String)> {
        let mut out = Vec::new();

        if !self.dimensions_exact.is_empty() {
            out.push((
                format!("{PREFIX}dimensions"),
                self.dimensions_exact
                    .iter()
                    .map(|(name, value)| match self.command_line.note(name, value) {
                        Some(note) => format!("{name}={value} ({note})"),
                        None => format!("{name}={value}"),
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
        // The flag that reproduces this combination, so an object found by selector says how to get
        // back to the run that made it. One `--set`, the same spelling `jig list` prints.
        let reproduce = crate::plan::reproduce_flags(&self.dimensions_exact, &self.command_line);
        if !reproduce.is_empty() {
            out.push((
                format!("{PREFIX}reproduce"),
                format!(
                    "{reproduce}{}{}",
                    self.fact_flags,
                    crate::plan::max_timeout_flag(self.max_timeout)
                ),
            ));
        }

        if let Some(manifest) = manifest {
            out.push((format!("{PREFIX}manifest"), manifest.to_string()));
        }

        out
    }

    /// Add the labels and annotations to a manifest about to be applied.
    ///
    /// A declared entry wins: a test setting a label jig would also set keeps its own value.
    pub fn apply_to(&self, object: &mut Value, task: &str, manifest: &str) {
        merge_into(object, "labels", self.labels(Some(task)));
        merge_into(object, "annotations", self.annotations(Some(manifest)));
    }
}

/// A dimension's value as a string. An `image` dimension is a mapping, and the part worth selecting
/// on is the version — the custom image is a registry reference with `/` and `:` in it, which no
/// label value may contain.
fn dimension_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Mapping(map) => map
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

/// The value if a label may hold it, or `None`.
///
/// Never transformed: a trimmed value would make two dimensions select as one.
pub fn label_value(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > MAX_LABEL_VALUE {
        return None;
    }
    let ends_ok = |c: char| c.is_ascii_alphanumeric();
    let inner_ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');

    let mut chars = raw.chars();
    let first = chars.next()?;
    if !ends_ok(first) || !ends_ok(raw.chars().next_back()?) {
        return None;
    }
    if !raw.chars().all(inner_ok) {
        return None;
    }
    Some(raw.to_string())
}

/// `metadata`, inserted empty when the object has none. `None` when the object or its `metadata`
/// is not a mapping, which the API server rejects anyway.
pub(crate) fn metadata_entry(object: &mut Value) -> Option<&mut Mapping> {
    let Value::Mapping(root) = object else {
        return None;
    };
    let metadata = root
        .entry(Value::String("metadata".to_string()))
        .or_insert_with(|| Value::Mapping(Mapping::default()));
    let Value::Mapping(metadata) = metadata else {
        return None;
    };
    Some(metadata)
}

/// Merge entries under `metadata.<field>`, leaving anything already declared alone.
fn merge_into(object: &mut Value, field: &str, entries: Vec<(String, String)>) {
    if entries.is_empty() {
        return;
    }
    let Some(metadata) = metadata_entry(object) else {
        return;
    };

    let target = metadata
        .entry(Value::String(field.to_string()))
        .or_insert_with(|| Value::Mapping(Mapping::default()));
    let Value::Mapping(target) = target else {
        return;
    };

    for (key, value) in entries {
        let key = Value::String(key);
        if !target.contains_key(&key) {
            target.insert(key, Value::String(value));
        }
    }
}

/// The label selector for everything one `jig run` created.
pub fn run_selector(run_id: &str) -> String {
    format!("{PREFIX}run={run_id}")
}

/// An identifier for one `jig run`, shared by every combination it starts.
///
/// Short and hex, so it fits a label value's length and charset.
pub fn new_run_id() -> String {
    format!("{:08x}", rand::random::<u32>())
}
