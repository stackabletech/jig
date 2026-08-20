//! Reading a manifest file: which documents get applied, which are assertions, and whether their
//! `$jig/` directives make sense.
//!
//! Everything that can be wrong is rejected here rather than at match time. A directive that only
//! fails when it is matched against polls to the task deadline first, and a failure twenty minutes
//! late reads as a broken product rather than a typo.
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_yaml::Value;

use crate::{
    assertion::{
        EXACT_KEY, FROM_FILE_KEY, JSON_KEY, LINES_KEY, NOT_EMPTY_KEY, REGEX_KEY, XML_KEY, YAML_KEY,
        compile_pattern,
    },
    embedded::Format,
};

pub const ASSERTION_LABEL_KEY: &str = "jig.stackable.tech/assertion";

/// Reserved prefix. Anything under it that jig does not recognise is an error rather than a
/// document to apply — see `assertion_mode`.
const JIG_LABEL_PREFIX: &str = "jig.stackable.tech/";

/// Reserved prefix for directives written inside a document body rather than in its labels.
/// A label value cannot hold a path list (commas are illegal in label values), and packing several
/// paths into one string is the shape already rejected for `version,image`. Writing the directive
/// inside the mapping it governs removes the need for either.
const JIG_DIRECTIVE_PREFIX: &str = "$jig/";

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
        let mode =
            assertion_mode(&value).with_context(|| format!("in YAML document {}", index + 1))?;
        validate_directives(&value, mode.is_some())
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
/// reserved prefix that jig does not know, or the assertion label with an unrecognised value, is
/// an error rather than an apply.
fn assertion_mode(value: &Value) -> Result<Option<AssertionMode>> {
    let Some(labels) = value.get("metadata").and_then(|m| m.get("labels")) else {
        return Ok(None);
    };

    if let Some(mapping) = labels.as_mapping() {
        for key in mapping.keys().filter_map(|k| k.as_str()) {
            if key.starts_with(JIG_LABEL_PREFIX) && key != ASSERTION_LABEL_KEY {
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

/// Reject near-misses on the `$jig/` directive prefix, wherever they appear in a document body.
///
/// Same reasoning as the reserved label prefix, in both directions. In an assertion, an
/// unrecognised directive would be treated as a declared field that no live resource has, so the
/// assertion polls to its deadline and then reports a missing key — a confusing failure a long way
/// from the typo. In a document meant to be applied, it would be sent to the API server, which is
/// the destructive case.
fn validate_directives(value: &Value, is_assertion: bool) -> Result<()> {
    match value {
        Value::Mapping(map) => {
            for (key, val) in map {
                if let Some(name) = key
                    .as_str()
                    .and_then(|k| k.strip_prefix(JIG_DIRECTIVE_PREFIX))
                {
                    let full = format!("{JIG_DIRECTIVE_PREFIX}{name}");
                    let scope = crate::assertion::KNOWN_DIRECTIVES
                        .iter()
                        .find(|(directive, _)| *directive == full)
                        .map(|(_, scope)| *scope);

                    match scope {
                        None => bail!(
                            "unknown directive '{full}' — known directives are {}",
                            crate::assertion::KNOWN_DIRECTIVES
                                .iter()
                                .map(|(d, _)| format!("'{d}'"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        Some(crate::assertion::DirectiveScope::Assertion) if !is_assertion => {
                            bail!(
                                "'{full}' is an assertion directive, but this document is not \
                             labelled as an assertion and would be applied to the cluster. Add \
                             '{ASSERTION_LABEL_KEY}: exists' or remove the directive"
                            )
                        }
                        Some(crate::assertion::DirectiveScope::Applied) if is_assertion => bail!(
                            "'{full}' builds a value to apply, so it has no meaning in an \
                             assertion — an assertion says what a field must be, and reading it \
                             from a file would be asserting the file against itself"
                        ),
                        Some(_) => {}
                    }

                    match name {
                        "exact" => {
                            if val.as_bool().is_none() {
                                bail!(
                                    "'{EXACT_KEY}' must be true or false, got {val:?} \
                                     (note a quoted \"true\" is a YAML string, not a bool)"
                                );
                            }
                        }
                        "regex" => validate_regex(map, val)?,
                        "lines" => validate_lines(map, val)?,
                        "fromFile" => validate_from_file(map, val)?,
                        "notEmpty" => validate_not_empty(map, val)?,
                        "xml" => validate_embedded(map, val, Format::Xml)?,
                        "yaml" => validate_embedded(map, val, Format::Yaml)?,
                        "json" => validate_embedded(map, val, Format::Json)?,
                        _ => unreachable!("scope lookup above rejects anything not in the list"),
                    }
                }
                validate_directives(val, is_assertion)?;
            }
        }
        Value::Sequence(seq) => {
            for item in seq {
                validate_directives(item, is_assertion)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A `$jig/regex` matcher stands in for one value, so it is the whole mapping or it is a mistake.
///
/// The pattern is compiled here rather than at match time. A pattern that does not compile is
/// otherwise a mismatch discovered on every poll, so the assertion runs to its task deadline (10m
/// for `install-zookeeper`) and then reports a value difference a long way from the typo.
fn validate_regex(map: &serde_yaml::Mapping, val: &Value) -> Result<()> {
    let Some(pattern) = val.as_str() else {
        bail!("'{REGEX_KEY}' must be a string, got {val:?}");
    };

    compile_pattern(pattern)
        .with_context(|| format!("'{REGEX_KEY}' pattern {pattern:?} does not compile"))?;

    let siblings: Vec<String> = map
        .keys()
        .filter_map(|k| k.as_str())
        .filter(|k| *k != REGEX_KEY)
        .map(|k| format!("'{k}'"))
        .collect();

    if !siblings.is_empty() {
        bail!(
            "'{REGEX_KEY}' replaces the value it stands in for, so it must be the only key, but \
             this mapping also declares {}. Move them up a level, or drop the matcher",
            siblings.join(", ")
        );
    }

    Ok(())
}

/// A `$jig/lines` matcher is a non-empty list of whole lines, and is the only key in its mapping.
///
/// Checked here rather than at match time for the same reason as the regex: every one of these
/// mistakes would otherwise be a mismatch rediscovered on every poll, so the assertion runs to the
/// task deadline and then reports something far from the typo.
/// A `$jig/notEmpty` stands in for one value, so it is the whole mapping or it is a mistake.
///
/// `false` is rejected rather than meaning "assert this is empty". That claim is already spelled
/// exactly, as `key: ""`, and a matcher whose payload flips its meaning reads as a typo either way
/// round.
/// Check a parse directive at load time.
///
/// Everything here would otherwise surface as a mismatch that polls to the task deadline first: a
/// mistyped selector names an element no document contains, so the report reads as a missing field
/// twenty minutes later rather than as the typo it is.
fn validate_embedded(map: &serde_yaml::Mapping, val: &Value, format: Format) -> Result<()> {
    let directive = match format {
        Format::Xml => XML_KEY,
        Format::Yaml => YAML_KEY,
        Format::Json => JSON_KEY,
    };

    if val.as_mapping().is_none() {
        bail!(
            "'{directive}' takes the structure to match against the parsed document, so it must be \
             a mapping, got {val:?}"
        );
    }

    let siblings: Vec<String> = map
        .keys()
        .filter_map(|k| k.as_str())
        .filter(|k| *k != directive)
        .map(|k| format!("'{k}'"))
        .collect();
    if !siblings.is_empty() {
        bail!(
            "'{directive}' replaces the value it stands in for, so it must be the only key, but \
             this mapping also declares {}",
            siblings.join(", ")
        );
    }

    if format.allows_selectors() {
        // Desugaring is the same code the matcher runs, so a selector cannot validate here and mean
        // something else at match time.
        crate::embedded::desugar(val, "", &mut crate::assertion::ListKeys::new())
            .with_context(|| format!("in '{directive}'"))?;
    } else {
        reject_selectors(val, directive, format)?;
    }

    Ok(())
}

/// A selector in a JSON or YAML document is rejected rather than read as a key.
///
/// `[` is legal in a JSON or YAML key, so jig cannot tell `inputs[name=x]` meant as a selector from a
/// key spelled that way. Silently treating it as a key is the trap: the assertion then waits out the
/// deadline on a field the document does not have.
fn reject_selectors(value: &Value, directive: &str, format: Format) -> Result<()> {
    match value {
        Value::Mapping(map) => {
            for (key, val) in map {
                if let Some(name) = key.as_str()
                    && crate::embedded::parse_selector(name).is_ok_and(|s| s.is_some())
                {
                    bail!(
                        "'{name}' looks like an element selector, but '{directive}' parses {} — \
                         where a key may contain '[' — so selectors are only available for XML. \
                         Sequences here match by position",
                        format.as_str()
                    );
                }
                reject_selectors(val, directive, format)?;
            }
        }
        Value::Sequence(items) => {
            for item in items {
                reject_selectors(item, directive, format)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_not_empty(map: &serde_yaml::Mapping, val: &Value) -> Result<()> {
    match val.as_bool() {
        Some(true) => {}
        Some(false) => bail!(
            "'{NOT_EMPTY_KEY}: false' asserts nothing — to require an empty value, declare it \
             directly as \"\""
        ),
        None => bail!(
            "'{NOT_EMPTY_KEY}' must be true, got {val:?} \
             (note a quoted \"true\" is a YAML string, not a bool)"
        ),
    }

    let siblings: Vec<String> = map
        .keys()
        .filter_map(|k| k.as_str())
        .filter(|k| *k != NOT_EMPTY_KEY)
        .map(|k| format!("'{k}'"))
        .collect();

    if !siblings.is_empty() {
        bail!(
            "'{NOT_EMPTY_KEY}' replaces the value it stands in for, so it must be the only key, \
             but this mapping also declares {}",
            siblings.join(", ")
        );
    }

    Ok(())
}

/// A `$jig/fromFile` stands in for one value, so it is the whole mapping or it is a mistake.
///
/// The file is not read here: the case directory is not known at parse time. `jig render` resolves
/// the directive, so a path that does not exist is still caught without a cluster.
fn validate_from_file(map: &serde_yaml::Mapping, val: &Value) -> Result<()> {
    let Some(path) = val.as_str() else {
        bail!("'{FROM_FILE_KEY}' must be a path, got {val:?}");
    };

    if path.trim().is_empty() {
        bail!("'{FROM_FILE_KEY}' has no path");
    }

    // An absolute path makes the case unrunnable on anyone else's machine, and `..` walks out of
    // the directory the test is allowed to know about.
    if path.starts_with('/') || path.split('/').any(|part| part == "..") {
        bail!(
            "'{FROM_FILE_KEY}' path {path:?} must be relative to the case directory and stay \
             inside it"
        );
    }

    let siblings: Vec<String> = map
        .keys()
        .filter_map(|k| k.as_str())
        .filter(|k| *k != FROM_FILE_KEY)
        .map(|k| format!("'{k}'"))
        .collect();

    if !siblings.is_empty() {
        bail!(
            "'{FROM_FILE_KEY}' replaces the value it stands in for, so it must be the only key, \
             but this mapping also declares {}",
            siblings.join(", ")
        );
    }

    Ok(())
}

fn validate_lines(map: &serde_yaml::Mapping, val: &Value) -> Result<()> {
    let Some(lines) = val.as_sequence() else {
        bail!("'{LINES_KEY}' must be a list of lines, got {val:?}");
    };

    if lines.is_empty() {
        bail!(
            "'{LINES_KEY}' is empty, so it asserts nothing — list the lines, or drop the matcher"
        );
    }

    for line in lines {
        let Some(text) = line.as_str() else {
            bail!("'{LINES_KEY}' entries must be strings, got {line:?}");
        };
        // A "line" spanning a newline can never equal one, so it would fail forever with a diff
        // that looks like the text is simply absent.
        if text.contains('\n') {
            bail!(
                "'{LINES_KEY}' entry {text:?} contains a newline, so it can never match a single \
                 line — list each line separately"
            );
        }
    }

    let siblings: Vec<String> = map
        .keys()
        .filter_map(|k| k.as_str())
        .filter(|k| *k != LINES_KEY)
        .map(|k| format!("'{k}'"))
        .collect();

    if !siblings.is_empty() {
        bail!(
            "'{LINES_KEY}' replaces the value it stands in for, so it must be the only key, but \
             this mapping also declares {}. Move them up a level, or drop the matcher",
            siblings.join(", ")
        );
    }

    Ok(())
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
        .map(std::string::ToString::to_string);

    Ok(AssertionSpec {
        api_version,
        kind,
        name,
        namespace,
        expected_fields: value.clone(),
        mode,
    })
}

/// Replace every `$jig/fromFile` mapping with the contents of the file it names.
///
/// Runs on the parsed document, so the contents land as a string node and no amount of quoting,
/// indentation or YAML metacharacters in the file can change the document's shape.
///
/// `case_dir` is the base for every path, matching `manifests:` and a helm values file. The old
/// `kubectl create configmap --from-file` resolved against jig's working directory instead, so a
/// task read `tests/trino/logging/prepared-logs.airlift.json` on the line above one that read
/// `log-config.yaml`.
pub fn resolve_from_file(value: &mut Value, case_dir: &std::path::Path) -> Result<()> {
    if let Value::Mapping(map) = value {
        // Validation has already established that a `$jig/fromFile` is a string and the mapping's
        // only key, so finding it here means the whole mapping is replaced.
        if let Some(path) = map
            .get(Value::String(FROM_FILE_KEY.to_string()))
            .and_then(|v| v.as_str())
        {
            let file = case_dir.join(path);
            let contents = std::fs::read_to_string(&file).with_context(|| {
                format!(
                    "failed to read {} for '{FROM_FILE_KEY}' — the path is relative to the case \
                     directory",
                    file.display()
                )
            })?;
            *value = Value::String(contents);
            return Ok(());
        }

        for (_, val) in map.iter_mut() {
            resolve_from_file(val, case_dir)?;
        }
    } else if let Value::Sequence(seq) = value {
        for item in seq {
            resolve_from_file(item, case_dir)?;
        }
    }

    Ok(())
}
