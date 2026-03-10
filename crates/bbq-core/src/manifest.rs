use anyhow::{Context, Result};
use serde::Deserialize;
use serde_yaml::Value;

pub const ASSERTION_LABEL_KEY: &str = "bbq.stackable.tech/assertion";
pub const ASSERTION_LABEL_VALUE: &str = "true";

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

    for doc in serde_yaml::Deserializer::from_str(content) {
        let value = Value::deserialize(doc).context("failed to parse YAML document")?;
        if value.is_null() {
            continue;
        }
        if is_assertion(&value) {
            docs.push(ManifestDocument::Assert(extract_assertion_spec(&value)?));
        } else {
            docs.push(ManifestDocument::Apply(value));
        }
    }

    Ok(docs)
}

fn is_assertion(value: &Value) -> bool {
    value
        .get("metadata")
        .and_then(|m| m.get("labels"))
        .and_then(|l| l.get(ASSERTION_LABEL_KEY))
        .and_then(|v| v.as_str())
        == Some(ASSERTION_LABEL_VALUE)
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
