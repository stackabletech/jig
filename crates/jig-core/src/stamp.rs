//! The labels and annotations jig puts on what it creates, so the objects belonging to one run can
//! be found again.
//!
//! Before this, the only mark jig left was `app.kubernetes.io/managed-by` on the namespace, which is
//! enough to delete leftovers and nothing else. A namespace answers "which combination" for
//! namespaced objects only, and a test that creates a cluster-scoped object — Hive's port does —
//! left nothing to trace it back by at all.
//!
//! **Labels are for selecting, annotations are for reading.** A label value is capped at 63
//! characters and admits only alphanumerics with `-`, `_` and `.` inside, so anything that does not
//! fit is *omitted* rather than mangled: a label that silently became a different string still
//! answers a selector, and answering wrongly is worse than not answering. The exact value goes in an
//! annotation, which has no charset limit.

use std::collections::HashMap;

use serde_yaml::{Mapping, Value};

/// The domain jig owns on the objects it touches.
///
/// Shared with `assertion.rs`, which strips it from a live object before matching — otherwise
/// `$jig/exact` on `metadata.labels` would fail on labels jig itself added.
pub const PREFIX: &str = "jig.stackable.tech/";

/// Set on everything, including the namespace. The one label that predates the rest.
pub const MANAGED_BY_KEY: &str = "app.kubernetes.io/managed-by";
pub const MANAGED_BY_VALUE: &str = "jig";

/// A Kubernetes label value: 63 characters, alphanumeric at both ends, `-`, `_` and `.` inside.
const MAX_LABEL_VALUE: usize = 63;

/// Everything jig stamps on one combination's objects.
///
/// Built once per scenario, since a case name, a run and a combination do not change while it runs.
/// The task varies per object, so it is passed in rather than stored.
#[derive(Debug, Clone)]
pub struct Stamp {
    case: String,
    run: String,
    /// The namespace name, which is already unique per combination and readable — so it doubles as
    /// the combination identifier rather than jig generating a second random string nobody can tie
    /// back to anything. For a cluster-scoped object this is the only thing that says where it came
    /// from.
    combination: String,
    /// Dimension name to value, already reduced to something a label can hold. A dimension whose
    /// value cannot be one is absent here and present in `dimensions_exact`.
    dimensions: Vec<(String, String)>,
    /// Every dimension, exactly as declared, for the annotation.
    dimensions_exact: Vec<(String, String)>,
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
        }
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
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
            // The flag that reproduces this combination, so an object found by selector says how to
            // get back to the run that made it. One `--set`, the same spelling `jig list` prints.
            out.push((
                format!("{PREFIX}reproduce"),
                format!(
                    "--set {}",
                    self.dimensions_exact
                        .iter()
                        .map(|(name, value)| format!("{name}={value}"))
                        .collect::<Vec<_>>()
                        .join(",")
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
    /// Declared entries win: a test that sets a label jig would also set keeps its own, because the
    /// document is the specification and jig is only adding provenance to it.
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
/// No transformation: jig either uses the value as it is or leaves the label off. Trimming a value to
/// fit would produce two dimensions that select as one, which is the failure mode a selector cannot
/// see.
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

/// Merge entries under `metadata.<field>`, leaving anything already declared alone.
fn merge_into(object: &mut Value, field: &str, entries: Vec<(String, String)>) {
    if entries.is_empty() {
        return;
    }
    let Value::Mapping(root) = object else {
        return;
    };

    let metadata = root
        .entry(Value::String("metadata".to_string()))
        .or_insert_with(|| Value::Mapping(Mapping::default()));
    let Value::Mapping(metadata) = metadata else {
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

/// An identifier for one `jig run`, shared by every combination it starts.
///
/// Short because it has to fit a label beside everything else, and hex because a label value admits
/// no punctuation beyond `-`, `_` and `.`.
pub fn new_run_id() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..8)
        .map(|_| char::from_digit(rng.gen_range(0..16), 16).unwrap_or('0'))
        .collect()
}
