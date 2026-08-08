use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_yaml::Value;

pub const ASSERTION_LABEL_KEY: &str = "bbq.stackable.tech/assertion";
pub const ASSERTION_LABEL_VALUE: &str = "true";

/// Reserved prefix. Anything under it that bbq does not recognise is an error rather than a
/// document to apply — see `is_assertion`.
const BBQ_LABEL_PREFIX: &str = "bbq.stackable.tech/";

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
}

pub fn parse_manifest_documents(content: &str) -> Result<Vec<ManifestDocument>> {
    let mut docs = Vec::new();

    for (index, doc) in serde_yaml::Deserializer::from_str(content).enumerate() {
        let value = Value::deserialize(doc).context("failed to parse YAML document")?;
        if value.is_null() {
            continue;
        }
        let assertion = is_assertion(&value)
            .with_context(|| format!("in YAML document {}", index + 1))?;
        if assertion {
            docs.push(ManifestDocument::Assert(extract_assertion_spec(&value)?));
        } else {
            docs.push(ManifestDocument::Apply(value));
        }
    }

    Ok(docs)
}

/// Whether this document is an assertion, rejecting near-misses instead of falling through.
///
/// Getting this wrong is destructive, not just wrong: a document meant as an assertion that isn't
/// recognised as one is server-side applied against live cluster resources. So a label under the
/// reserved prefix that bbq does not know, or the assertion label with any other value, is an
/// error rather than an apply.
fn is_assertion(value: &Value) -> Result<bool> {
    let Some(labels) = value.get("metadata").and_then(|m| m.get("labels")) else {
        return Ok(false);
    };

    if let Some(mapping) = labels.as_mapping() {
        for key in mapping.keys().filter_map(|k| k.as_str()) {
            if key.starts_with(BBQ_LABEL_PREFIX) && key != ASSERTION_LABEL_KEY {
                bail!("unknown label '{key}' — did you mean '{ASSERTION_LABEL_KEY}'?");
            }
        }
    }

    match labels.get(ASSERTION_LABEL_KEY) {
        None => Ok(false),
        Some(v) if v.as_str() == Some(ASSERTION_LABEL_VALUE) => Ok(true),
        Some(v) => bail!(
            "label '{ASSERTION_LABEL_KEY}' must be the quoted string \"{ASSERTION_LABEL_VALUE}\", \
             got {v:?} (an unquoted true is a YAML bool, not a string)"
        ),
    }
}

fn extract_assertion_spec(value: &Value) -> Result<AssertionSpec> {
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
    })
}
