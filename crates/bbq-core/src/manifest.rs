use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_yaml::Value;

pub const ASSERTION_LABEL_KEY: &str = "bbq.stackable.tech/assertion";

/// Reserved prefix. Anything under it that bbq does not recognise is an error rather than a
/// document to apply — see `assertion_mode`.
const BBQ_LABEL_PREFIX: &str = "bbq.stackable.tech/";

/// What an assertion document claims about its resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssertionMode {
    /// The resource must exist and its declared fields must match.
    Exists,
    /// The resource must not exist. Deletion takes time, so this polls like any other assertion.
    Absent,
}

impl AssertionMode {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "exists" => Some(Self::Exists),
            "absent" => Some(Self::Absent),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ManifestDocument {
    Apply(Value),
    Assert(AssertionSpec),
}

#[derive(Debug, Clone)]
pub struct AssertionSpec {
    pub api_version: String,
    pub kind: String,
    pub name: String,
    pub namespace: Option<String>,
    pub expected_fields: Value,
    pub mode: AssertionMode,
}

pub fn parse_manifest_documents(content: &str) -> Result<Vec<ManifestDocument>> {
    let mut docs = Vec::new();

    for (index, doc) in serde_yaml::Deserializer::from_str(content).enumerate() {
        let value = Value::deserialize(doc).context("failed to parse YAML document")?;
        if value.is_null() {
            continue;
        }
        let mode = assertion_mode(&value)
            .with_context(|| format!("in YAML document {}", index + 1))?;
        match mode {
            Some(mode) => docs.push(ManifestDocument::Assert(extract_assertion_spec(
                &value, mode,
            )?)),
            None => docs.push(ManifestDocument::Apply(value)),
        }
    }

    Ok(docs)
}

/// The assertion mode of this document, or `None` if it is a document to apply.
///
/// Getting this wrong is destructive, not just wrong: a document meant as an assertion that isn't
/// recognised as one is server-side applied against live cluster resources. So a label under the
/// reserved prefix that bbq does not know, or the assertion label with an unrecognised value, is
/// an error rather than an apply.
fn assertion_mode(value: &Value) -> Result<Option<AssertionMode>> {
    let Some(labels) = value.get("metadata").and_then(|m| m.get("labels")) else {
        return Ok(None);
    };

    if let Some(mapping) = labels.as_mapping() {
        for key in mapping.keys().filter_map(|k| k.as_str()) {
            if key.starts_with(BBQ_LABEL_PREFIX) && key != ASSERTION_LABEL_KEY {
                bail!("unknown label '{key}' — did you mean '{ASSERTION_LABEL_KEY}'?");
            }
        }
    }

    let Some(raw) = labels.get(ASSERTION_LABEL_KEY) else {
        return Ok(None);
    };

    match raw.as_str().and_then(AssertionMode::parse) {
        Some(mode) => Ok(Some(mode)),
        None => bail!(
            "label '{ASSERTION_LABEL_KEY}' must be 'exists' or 'absent', got {raw:?} \
             (note an unquoted true is a YAML bool, not a string)"
        ),
    }
}

fn extract_assertion_spec(value: &Value, mode: AssertionMode) -> Result<AssertionSpec> {
    if mode == AssertionMode::Absent {
        // An absent assertion checks only that the named resource is gone. Ignoring fields here
        // would be a false pass: whoever wrote them expected them to be checked.
        if let Some(mapping) = value.as_mapping() {
            for key in mapping.keys().filter_map(|k| k.as_str()) {
                if !matches!(key, "apiVersion" | "kind" | "metadata") {
                    bail!(
                        "absent assertions match on name only, but this one declares '{key}'. \
                         Remove it, or use 'exists' if you meant to match fields"
                    );
                }
            }
        }
    }

    let api_version = value
        .get("apiVersion")
        .and_then(|v| v.as_str())
        .context("assertion missing apiVersion")?
        .to_string();

    let kind = value
        .get("kind")
        .and_then(|v| v.as_str())
        .context("assertion missing kind")?
        .to_string();

    let metadata = value
        .get("metadata")
        .context("assertion missing metadata")?;

    let name = metadata
        .get("name")
        .and_then(|v| v.as_str())
        .context("assertion missing metadata.name")?
        .to_string();

    let namespace = metadata
        .get("namespace")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    Ok(AssertionSpec {
        api_version,
        kind,
        name,
        namespace,
        expected_fields: value.clone(),
        mode,
    })
}
