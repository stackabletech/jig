//! Reading a manifest file: which documents get applied, which are assertions, and whether their
//! `$jig/` directives make sense.
//!
//! Everything that can be wrong is rejected here and not at match time, or a typo polls to the task
//! deadline first and then reads as a broken product.
use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use yaml_serde::Value;

use crate::{
    assertion::{
        ABSENT_KEY, BETWEEN_KEY, CONTAINS_KEY, Directive, EXACT_KEY, FROM_FILE_KEY, GE_KEY,
        JSON_KEY, LINES_KEY, METRIC_KEY, NOT_EMPTY_KEY, REGEX_KEY, SAME_AS_KEY, XML_KEY, YAML_KEY,
        compile_pattern,
    },
    embedded::Format,
    reactor::ResourceScope,
};

pub const ASSERTION_LABEL_KEY: &str = "jig.stackable.tech/assertion";

/// How many objects an `all` assertion has to select, exactly. Like the assertion label, it is not
/// part of the selector.
pub const COUNT_LABEL_KEY: &str = "jig.stackable.tech/count";

/// Reserved prefix. Anything under it that jig does not recognise is an error rather than a
/// document to apply: see `assertion_mode`.
const JIG_LABEL_PREFIX: &str = "jig.stackable.tech/";

/// Reserved prefix for directives written inside a document body rather than in its labels.
const JIG_DIRECTIVE_PREFIX: &str = "$jig/";

/// The fields that address an object in the API server.
pub struct ObjectId<'a> {
    pub api_version: &'a str,
    pub kind: &'a str,
    pub name: &'a str,
}

/// Fails naming the first of `apiVersion`, `kind` and `metadata.name` that is missing or not a
/// string, as "`what` missing `<field>`".
pub fn object_id<'a>(object: &'a Value, what: &str) -> Result<ObjectId<'a>> {
    let api_version = object
        .get("apiVersion")
        .and_then(Value::as_str)
        .with_context(|| format!("{what} missing apiVersion"))?;
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .with_context(|| format!("{what} missing kind"))?;
    let name = object
        .get("metadata")
        .and_then(|m| m.get("name"))
        .and_then(Value::as_str)
        .with_context(|| format!("{what} missing metadata.name"))?;
    Ok(ObjectId {
        api_version,
        kind,
        name,
    })
}

/// What an assertion document claims about its resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssertionMode {
    /// The resource must exist and its declared fields must match.
    Match,
    /// The resource must not exist. Deletion takes time, so this polls like any other assertion.
    Absent,
    /// Every object of the kind in the namespace carrying the document's other labels must match,
    /// and there must be at least one, or exactly as many as the count label says.
    All,
    /// An Event matching the declared fields must exist, or with a count of 0 none may.
    Any,
}

impl AssertionMode {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "match" => Some(Self::Match),
            "absent" => Some(Self::Absent),
            "all" => Some(Self::All),
            "any" => Some(Self::Any),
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
    pub claim: Claim,
    pub namespace: Option<String>,
    pub expected_fields: Value,
}

/// Which objects an assertion reads, and what it claims about them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// The named object exists and its declared fields match.
    Match { name: String },
    /// The named object does not exist.
    Absent { name: String },
    /// At least one object of the kind carries every one of `labels`, or exactly `count` do, and
    /// each that does matches. Empty `labels` selects every object of the kind.
    All {
        labels: Vec<(String, String)>,
        count: Option<usize>,
    },
    /// An Event in the namespace matches the declared fields, or with `none` no Event does.
    /// `about` is the `Kind/name` the fields say the Event is about, when they say it plainly.
    Any { none: bool, about: Option<String> },
}

impl AssertionSpec {
    /// The name, or for an `all` assertion `*`, followed by its labels as `[key=value,...]`.
    /// Printed after the kind and a `/`, wherever a named assertion prints its name.
    pub fn subject(&self) -> String {
        match &self.claim {
            Claim::Match { name } | Claim::Absent { name } => name.clone(),
            Claim::All { labels, .. } if labels.is_empty() => "*".to_string(),
            Claim::All { .. } => format!("*[{}]", self.label_selector().unwrap_or_default()),
            Claim::Any {
                about: Some(about), ..
            } => format!("*[about {about}]"),
            Claim::Any { about: None, .. } => "*".to_string(),
        }
    }

    /// The labels of an `all` assertion as `key=value,...`. `None` for a named assertion and for an
    /// `all` assertion without labels.
    pub fn label_selector(&self) -> Option<String> {
        match &self.claim {
            Claim::All { labels, .. } if !labels.is_empty() => Some(
                labels
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            _ => None,
        }
    }

    /// Fails when the assertion declares a `metadata.namespace` that is not one of `namespaces`, the
    /// run's own first, or any namespace on a kind `scope` says is cluster-scoped. `None` is a
    /// scope nobody could tell.
    ///
    /// An assertion is read from the namespace it declares, or the run's, and a declared namespace
    /// is also matched as a field. Either mistake would poll to the deadline and fail on the field,
    /// or pass an `absent` assertion that checked the wrong place.
    pub fn check_namespace(&self, namespaces: &[&str], scope: Option<ResourceScope>) -> Result<()> {
        let (kind, name) = (&self.kind, self.subject());
        // Listed outside a namespace, a cluster-scoped kind is every such object on the cluster,
        // most of them nothing to do with the test.
        if matches!(self.claim, Claim::All { .. }) && scope == Some(ResourceScope::Cluster) {
            bail!(
                "assertion {kind}/{name} reads every {kind} in the run's namespace, but {kind} is \
                 cluster-scoped. Name the object and use 'match'"
            );
        }
        let Some(declared) = &self.namespace else {
            return Ok(());
        };
        let (from, set_it) = if namespaces.len() > 1 {
            (
                "the case's namespaces only",
                "set it to \"{{ namespace }}\" or \"{{ namespaces.<name> }}\"",
            )
        } else {
            ("the run's namespace only", "set it to \"{{ namespace }}\"")
        };
        match scope {
            Some(ResourceScope::Cluster) => bail!(
                "assertion {kind}/{name} declares namespace '{declared}', but {kind} is \
                 cluster-scoped and has none. Remove metadata.namespace"
            ),
            _ if namespaces.contains(&declared.as_str()) => Ok(()),
            Some(ResourceScope::Namespaced) => bail!(
                "assertion {kind}/{name} declares namespace '{declared}', but assertions are read \
                 from {from}. Remove metadata.namespace, or {set_it}"
            ),
            None => bail!(
                "assertion {kind}/{name} declares namespace '{declared}', but assertions are read \
                 from {from}. Remove metadata.namespace, or, for a namespaced kind, {set_it}"
            ),
        }
    }
}

pub fn parse_manifest_documents(content: &str) -> Result<Vec<ManifestDocument>> {
    parse_manifest_documents_with(content, &BTreeSet::new())
}

/// [`parse_manifest_documents`] for a file rendered without a cluster: a string in `placeholders`
/// stands for a value the run reads from the cluster, and counts as a number where one is expected.
pub(crate) fn parse_manifest_documents_with(
    content: &str,
    placeholders: &BTreeSet<String>,
) -> Result<Vec<ManifestDocument>> {
    let mut docs = Vec::new();

    for (index, doc) in yaml_serde::Deserializer::from_str(content).enumerate() {
        let value = Value::deserialize(doc).context("failed to parse YAML document")?;
        if value.is_null() {
            continue;
        }
        reject_misplaced_assertion_label(&value)
            .with_context(|| format!("in YAML document {}", index + 1))?;
        let mode =
            assertion_mode(&value).with_context(|| format!("in YAML document {}", index + 1))?;
        reject_count_without_all(&value, mode)
            .with_context(|| format!("in YAML document {}", index + 1))?;
        validate_directives(&value, mode.is_some(), placeholders)
            .with_context(|| format!("in YAML document {}", index + 1))?;
        if mode.is_some() {
            validate_list_selectors(&value)
                .with_context(|| format!("in YAML document {}", index + 1))?;
            reject_same_as_itself(&value, &mut Vec::new())
                .with_context(|| format!("in YAML document {}", index + 1))?;
        }
        match mode {
            Some(mode) => docs.push(ManifestDocument::Assert(extract_assertion_spec(
                &value, mode,
            )?)),
            None => docs.push(ManifestDocument::Apply(value)),
        }
    }

    Ok(docs)
}

/// Checks the matchers in an expected value outside a manifest, such as an `http:` step's
/// `response:`, by the rules an assertion document's are checked by.
pub fn validate_matchers(value: &Value) -> Result<()> {
    validate_directives(value, true, &BTreeSet::new())?;
    validate_list_selectors(value)?;
    reject_same_as_itself(value, &mut Vec::new())
}

/// A `manifests:` file, read, rendered and parsed.
pub(crate) struct ManifestFile {
    /// The file as it is on disk, before rendering.
    pub raw: String,
    pub rendered: String,
    pub documents: Vec<ManifestDocument>,
}

/// The stage at which [`read_manifest_file`] failed, so a caller can treat each differently.
///
/// Converts into the error the executor reports.
pub(crate) enum ManifestFileError {
    Read(anyhow::Error),
    Render(anyhow::Error),
    /// `rendered` is the text that did not parse, which is what explains the error.
    Parse {
        rendered: String,
        error: anyhow::Error,
    },
}

impl From<ManifestFileError> for anyhow::Error {
    fn from(error: ManifestFileError) -> Self {
        match error {
            ManifestFileError::Read(error)
            | ManifestFileError::Render(error)
            | ManifestFileError::Parse { error, .. } => error,
        }
    }
}

/// Reads `path`, relative to `case_dir`, renders it with `template` and parses it.
///
/// Every reader of a `manifests:` file goes through this, so what lint, render and preflight see
/// is what the run applies. `$jig/fromFile` is not resolved here.
pub(crate) fn read_manifest_file(
    case_dir: &std::path::Path,
    path: &str,
    template: &crate::template::TemplateRenderer,
) -> std::result::Result<ManifestFile, ManifestFileError> {
    let file = case_dir.join(path);
    let raw = std::fs::read_to_string(&file)
        .with_context(|| format!("failed to read manifest file: {}", file.display()))
        .map_err(ManifestFileError::Read)?;
    let rendered = template
        .render_string(&raw)
        .map_err(ManifestFileError::Render)?;
    match parse_manifest_documents_with(&rendered, template.placeholders()) {
        Ok(documents) => Ok(ManifestFile {
            raw,
            rendered,
            documents,
        }),
        Err(error) => Err(ManifestFileError::Parse { rendered, error }),
    }
}

/// The assertion mode of this document, or `None` if it is a document to apply.
///
/// An unrecognised label under the reserved prefix is an error, not an apply: a document meant as
/// an assertion would otherwise be server-side applied against live resources.
fn assertion_mode(value: &Value) -> Result<Option<AssertionMode>> {
    let Some(labels) = value.get("metadata").and_then(|m| m.get("labels")) else {
        return Ok(None);
    };

    if let Some(mapping) = labels.as_mapping() {
        for key in mapping.keys().filter_map(|k| k.as_str()) {
            if key.starts_with(JIG_LABEL_PREFIX)
                && key != ASSERTION_LABEL_KEY
                && key != COUNT_LABEL_KEY
            {
                bail!("unknown label '{key}': did you mean '{ASSERTION_LABEL_KEY}'?");
            }
        }
    }

    let Some(raw) = labels.get(ASSERTION_LABEL_KEY) else {
        return Ok(None);
    };

    if let Some(mode) = raw.as_str().and_then(AssertionMode::parse) {
        return Ok(Some(mode));
    }
    if raw.as_str() == Some("exists") {
        bail!(
            "label '{ASSERTION_LABEL_KEY}: exists' was renamed to '{ASSERTION_LABEL_KEY}: match'"
        );
    }
    let got = match raw {
        Value::String(text) => format!("'{text}'"),
        Value::Bool(flag) => format!("{flag}, which unquoted is a YAML bool, not a string"),
        other => yaml_serde::to_string(other)
            .unwrap_or_default()
            .trim_end()
            .to_string(),
    };
    bail!("label '{ASSERTION_LABEL_KEY}' must be 'match', 'absent', 'all' or 'any', got {got}")
}

/// Without 'all' or 'any', the count label would be ignored, or applied to the cluster as an
/// ordinary label.
fn reject_count_without_all(value: &Value, mode: Option<AssertionMode>) -> Result<()> {
    let has_count = value
        .get("metadata")
        .and_then(|m| m.get("labels"))
        .and_then(|l| l.get(COUNT_LABEL_KEY))
        .is_some();
    if has_count && !matches!(mode, Some(AssertionMode::All | AssertionMode::Any)) {
        bail!(
            "label '{COUNT_LABEL_KEY}' counts the objects an 'all' assertion selects, and this \
             document is not one. Set '{ASSERTION_LABEL_KEY}: all', or remove the count"
        );
    }
    Ok(())
}

/// The assertion label is read from `metadata.labels` only. At the document root, or anywhere else
/// in the top-level `metadata`, it is an ordinary key, and the document would be applied rather
/// than asserted.
///
/// Deeper levels are not checked: a pod template, a `List` item or an embedded manifest carries
/// labels of its own, and the assertion label there is legitimate content.
fn reject_misplaced_assertion_label(value: &Value) -> Result<()> {
    let Some(root) = value.as_mapping() else {
        return Ok(());
    };
    let mut places = vec![("the top level".to_string(), root)];
    for (key, val) in root {
        let (Some(name), Some(map)) = (key.as_str(), val.as_mapping()) else {
            continue;
        };
        places.push((name.to_string(), map));
        if name == "metadata" {
            for (inner, inner_val) in map {
                if let (Some(inner), Some(inner_map)) = (inner.as_str(), inner_val.as_mapping())
                    && inner != "labels"
                {
                    places.push((format!("metadata.{inner}"), inner_map));
                }
            }
        }
    }

    for (place, map) in places {
        if map.contains_key(ASSERTION_LABEL_KEY) {
            bail!(
                "'{ASSERTION_LABEL_KEY}' is set under {place}, but jig reads it from \
                 metadata.labels only, so this document would be applied, not asserted. Move it \
                 to metadata.labels"
            );
        }
    }
    Ok(())
}

/// A directive name with case and separators dropped, so `not_empty` and `notEmpty` compare equal.
fn normalize_directive_name(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Whether `key` is meant as a directive: it starts with `$jig/` in any case, or with `$jig` and a
/// separator followed by a known directive name. `$jig_home` and `$jigsaw` are ordinary keys.
fn is_directive_key(key: &str) -> bool {
    let Some(rest) = key
        .get(..4)
        .filter(|start| start.eq_ignore_ascii_case("$jig"))
        .map(|_| &key[4..])
    else {
        return false;
    };
    if rest.starts_with('/') {
        return true;
    }
    let Some(name) = rest.strip_prefix(['.', ':', '_', '-']) else {
        return false;
    };
    let name = normalize_directive_name(name);
    Directive::ALL.iter().any(|directive| {
        normalize_directive_name(&directive.key()[JIG_DIRECTIVE_PREFIX.len()..]) == name
    })
}

/// The directive `key` names, or an error naming the closest one.
///
/// `key` starts with `$jig` in any case, so byte 4 is a char boundary.
fn known_directive(key: &str) -> Result<Directive> {
    if let Some(found) = Directive::ALL.into_iter().find(|d| d.key() == key) {
        return Ok(found);
    }

    let name = normalize_directive_name(&key[4..]);
    let nearest = Directive::ALL.into_iter().find(|directive| {
        normalize_directive_name(&directive.key()[JIG_DIRECTIVE_PREFIX.len()..]) == name
    });
    if let Some(directive) = nearest {
        bail!(
            "unknown directive '{key}': did you mean '{}'?",
            directive.key()
        );
    }
    bail!(
        "unknown directive '{key}': known directives are {}",
        Directive::ALL
            .iter()
            .map(|d| format!("'{}'", d.key()))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// A string whose text starts with `$jig/` is a directive written where a mapping was meant.
///
/// Read as a string it is applied, or compared, as literal text, and nothing says so. Only the
/// start counts: a script or a sentence mentioning `$jig/` further in is left alone. `key` is the
/// mapping key holding the string, or `None` for a list entry.
fn reject_directive_string(text: &str, key: Option<&str>) -> Result<()> {
    let Some(rest) = text.trim_start().strip_prefix(JIG_DIRECTIVE_PREFIX) else {
        return Ok(());
    };
    let (name, argument) = match rest.split_once(':') {
        Some((name, argument)) => (name.trim(), argument.trim()),
        None => (rest.trim(), ""),
    };
    let (subject, form) = match key {
        Some(key) => (format!("'{key}'"), format!("{key}:")),
        None => ("a list entry".to_string(), "-".to_string()),
    };
    let directive =
        known_directive(&format!("{JIG_DIRECTIVE_PREFIX}{name}")).with_context(|| {
            format!(
                "{subject} is the string {text:?}, and a string starting with \
                 '{JIG_DIRECTIVE_PREFIX}' is read as a directive. To assert a value that really \
                 starts with it, write {{{REGEX_KEY}: '\\$jig/...'}}"
            )
        })?;

    let key = directive.key();
    let mapping_form = match directive {
        Directive::Exact => bail!(
            "{subject} is the string {text:?}, which is applied or compared as literal text. \
             '{EXACT_KEY}' is a key flagging the mapping it sits in: add '{EXACT_KEY}: true' to \
             that mapping"
        ),
        Directive::NotEmpty | Directive::Absent => format!("{{{key}: true}}"),
        Directive::Regex | Directive::Contains | Directive::FromFile | Directive::SameAs => {
            format!("{{{key}: '{}'}}", argument.replace('\'', "''"))
        }
        Directive::Gt | Directive::Ge | Directive::Lt | Directive::Le => {
            format!("{{{key}: {argument}}}")
        }
        Directive::Lines
        | Directive::Xml
        | Directive::Yaml
        | Directive::Json
        | Directive::Between
        | Directive::Metric => {
            format!("{{{key}: ...}}")
        }
    };
    bail!(
        "{subject} is the string {text:?}, which is applied or compared as literal text. A \
         directive is a mapping key: write {form} {mapping_form}"
    )
}

/// Reject near-misses on the `$jig/` directive prefix, wherever they appear in a document body.
///
/// Unchecked, a typo would be a declared field in an assertion, or would reach the API server in a
/// document meant to be applied.
fn validate_directives(
    value: &Value,
    is_assertion: bool,
    placeholders: &BTreeSet<String>,
) -> Result<()> {
    match value {
        Value::Mapping(map) => {
            for (key, val) in map {
                if let Some(text) = val.as_str() {
                    reject_directive_string(text, Some(key.as_str().unwrap_or("?")))?;
                }
                if let Some(full) = key.as_str().filter(|k| is_directive_key(k)) {
                    let directive = known_directive(full)?;

                    match directive.scope() {
                        crate::assertion::DirectiveScope::Assertion if !is_assertion => {
                            bail!(
                                "'{full}' is an assertion directive, but this document is not \
                             labelled as an assertion and would be applied to the cluster. Add \
                             '{ASSERTION_LABEL_KEY}: match' or remove the directive"
                            )
                        }
                        crate::assertion::DirectiveScope::Applied if is_assertion => bail!(
                            "'{full}' builds a value to apply, so it has no meaning in an \
                             assertion: an assertion says what a field must be, and reading it \
                             from a file would be asserting the file against itself"
                        ),
                        _ => {}
                    }

                    match directive {
                        Directive::Exact => {
                            if val.as_bool().is_none() {
                                bail!(
                                    "'{EXACT_KEY}' must be true or false, got {val:?} \
                                     (note a quoted \"true\" is a YAML string, not a bool)"
                                );
                            }
                        }
                        Directive::Regex => validate_regex(map, val)?,
                        Directive::Contains => validate_contains(map, val)?,
                        Directive::Lines => validate_lines(map, val)?,
                        Directive::FromFile => validate_from_file(map, val)?,
                        Directive::NotEmpty => validate_not_empty(map, val)?,
                        Directive::SameAs => validate_same_as(map, val)?,
                        Directive::Absent => validate_absent(map, val)?,
                        Directive::Xml => validate_embedded(map, val, Format::Xml)?,
                        Directive::Yaml => validate_embedded(map, val, Format::Yaml)?,
                        Directive::Json => validate_embedded(map, val, Format::Json)?,
                        Directive::Gt | Directive::Ge | Directive::Lt | Directive::Le => {
                            validate_bound(map, val, directive.key(), placeholders)?;
                        }
                        Directive::Between => validate_between(map, val, placeholders)?,
                        Directive::Metric => validate_metric(map, val, placeholders)?,
                    }
                }
                reject_absent_selected(key, val)?;
                validate_directives(val, is_assertion, placeholders)?;
            }
        }
        Value::Sequence(seq) => {
            for item in seq {
                if let Some(text) = item.as_str() {
                    reject_directive_string(text, None)?;
                }
                validate_directives(item, is_assertion, placeholders)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Checks every `list[field=value]` key of an assertion, outside the embedded documents, which
/// `validate_embedded` checks by their own rules.
///
/// Only a key whose value is a mapping of fields can be a selector, so only that key has to be a
/// well-formed one: a mistyped selector would otherwise poll to the task deadline as a field that
/// is not there. A key with a scalar or a matcher is a literal key, such as `a[b=c]: "1"` in a
/// config override, which the matcher compares as written.
fn validate_list_selectors(value: &Value) -> Result<()> {
    match value {
        Value::Mapping(map) => {
            for (key, val) in map {
                let Some(name) = key.as_str() else {
                    continue;
                };
                let fields = val.as_mapping().filter(|_| {
                    !crate::assertion::is_matcher(val)
                        && crate::assertion::embedded_format(val).is_none()
                });
                if let Some(fields) = fields.filter(|_| !is_directive_key(name))
                    && let Some(selector) = crate::embedded::parse_selector(name)?
                    && let Some((field, _)) = selector
                        .fields
                        .iter()
                        .find(|(field, _)| fields.contains_key(field.as_str()))
                {
                    bail!(
                        "'{name}' already says what '{field}' is, so the element cannot declare it \
                         again"
                    );
                }
                validate_list_selectors(val)?;
            }
        }
        Value::Sequence(items) => {
            for item in items {
                validate_list_selectors(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A `$jig/regex` matcher stands in for one value, so it is the whole mapping or it is a mistake.
///
/// The pattern is compiled here, not at match time, or a pattern that cannot compile becomes a
/// mismatch rediscovered on every poll and reported at the task deadline.
fn validate_regex(map: &yaml_serde::Mapping, val: &Value) -> Result<()> {
    let Some(pattern) = val.as_str() else {
        bail!("'{REGEX_KEY}' must be a string, got {val:?}");
    };

    compile_pattern(pattern)
        .with_context(|| format!("'{REGEX_KEY}' pattern {pattern:?} does not compile"))?;

    reject_siblings(map, REGEX_KEY)
}

/// A `$jig/contains` stands in for one value. An empty text is contained in every value, so it would
/// pass whatever the field holds.
fn validate_contains(map: &yaml_serde::Mapping, val: &Value) -> Result<()> {
    let Some(text) = val.as_str() else {
        bail!(
            "'{CONTAINS_KEY}' takes the text the value must contain, as a string, got {val:?} \
             (quote a number to look for its digits)"
        );
    };
    if text.is_empty() {
        bail!("'{CONTAINS_KEY}' is empty, so every value contains it: say what the text is");
    }
    reject_siblings(map, CONTAINS_KEY)
}

/// Checks an embedded-document directive at load time.
///
/// `$jig/lines` must be a non-empty list and the only key in its mapping. `$jig/notEmpty` must be
/// `true` and the only key. `false` is rejected rather than read as "assert this is empty", which
/// is already spelled `key: ""`.
///
/// Checked here and not at match time, or a typo becomes a mismatch rediscovered on every poll and
/// reported at the task deadline.
fn validate_embedded(map: &yaml_serde::Mapping, val: &Value, format: Format) -> Result<()> {
    let directive = match format {
        Format::Xml => XML_KEY,
        Format::Yaml => YAML_KEY,
        Format::Json => JSON_KEY,
    };

    // An XML document always parses to a mapping keyed by its root element. A YAML or JSON
    // document can be a list or a scalar, such as Druid SQL's `[{"n":6}]`.
    if format == Format::Xml && val.as_mapping().is_none() {
        bail!(
            "'{directive}' takes the structure to match against the parsed document, so it must be \
             a mapping, got {val:?}"
        );
    }

    reject_siblings(map, directive)?;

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
/// `[` is legal in a JSON or YAML key, so a selector cannot be told from a key spelled that way.
fn reject_selectors(value: &Value, directive: &str, format: Format) -> Result<()> {
    match value {
        Value::Mapping(map) => {
            for (key, val) in map {
                if let Some(name) = key.as_str()
                    && crate::embedded::parse_selector(name).is_ok_and(|s| s.is_some())
                {
                    bail!(
                        "'{name}' looks like an element selector, but '{directive}' parses {}, \
                         where a key may contain '[', so selectors are only available for XML. \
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

/// Names a directive's other keys, if it has any. A directive stands in for one value, so it is the
/// whole mapping or it is a mistake, usually keys indented one level too deep.
fn reject_siblings(map: &yaml_serde::Mapping, directive: &str) -> Result<()> {
    let siblings: Vec<String> = map
        .keys()
        .filter_map(|k| k.as_str())
        .filter(|k| *k != directive)
        .map(|k| format!("'{k}'"))
        .collect();
    if !siblings.is_empty() {
        bail!(
            "'{directive}' replaces the value it stands in for, so it must be the only key, but \
             this mapping also declares {}. Move them up a level, or drop '{directive}'",
            siblings.join(", ")
        );
    }
    Ok(())
}

/// A bound that is not a number would fail every comparison, and poll to the task deadline first.
/// A number, or a placeholder for one the run reads from the cluster.
fn is_number_or_placeholder(val: &Value, placeholders: &BTreeSet<String>) -> bool {
    crate::assertion::number(val).is_some_and(|n| !n.is_nan())
        || val.as_str().is_some_and(|text| placeholders.contains(text))
}

fn validate_bound(
    map: &yaml_serde::Mapping,
    val: &Value,
    key: &str,
    placeholders: &BTreeSet<String>,
) -> Result<()> {
    if !is_number_or_placeholder(val, placeholders) {
        bail!(
            "'{key}' takes the number to compare with, such as 3, 0.5 or a quantity such as 2Gi, \
             got {val:?}"
        );
    }
    reject_siblings(map, key)
}

fn val_is_placeholder(val: &Value, placeholders: &BTreeSet<String>) -> bool {
    val.as_str().is_some_and(|text| placeholders.contains(text))
}

fn validate_between(
    map: &yaml_serde::Mapping,
    val: &Value,
    placeholders: &BTreeSet<String>,
) -> Result<()> {
    // A placeholder bound has no value to order, so only its type is checked.
    if let Some([low, high]) = val.as_sequence().map(Vec::as_slice)
        && (val_is_placeholder(low, placeholders) || val_is_placeholder(high, placeholders))
    {
        if !is_number_or_placeholder(low, placeholders)
            || !is_number_or_placeholder(high, placeholders)
        {
            bail!(
                "'{BETWEEN_KEY}' takes the lowest and the highest value allowed as two numbers, \
                 [low, high], got {val:?}"
            );
        }
        return reject_siblings(map, BETWEEN_KEY);
    }
    let bounds: Option<Vec<f64>> = val.as_sequence().and_then(|bounds| {
        bounds
            .iter()
            .map(|bound| crate::assertion::number(bound).filter(|n| !n.is_nan()))
            .collect()
    });
    match bounds.as_deref() {
        Some([low, high]) if low > high => bail!(
            "'{BETWEEN_KEY}' is [low, high], and {low} is above {high}, so no value is in range"
        ),
        Some([_, _]) => {}
        _ => bail!(
            "'{BETWEEN_KEY}' takes the lowest and the highest value allowed as two numbers, \
             [low, high], got {val:?}"
        ),
    }
    reject_siblings(map, BETWEEN_KEY)
}

/// Each claim is checked here, so a misspelt key or a `value:` holding a text matcher fails at load
/// rather than polling to the deadline.
fn validate_metric(
    map: &yaml_serde::Mapping,
    val: &Value,
    placeholders: &BTreeSet<String>,
) -> Result<()> {
    let claims: Vec<&Value> = match val {
        Value::Sequence(claims) if claims.is_empty() => {
            bail!("'{METRIC_KEY}' is an empty list, so it claims nothing")
        }
        Value::Sequence(claims) => claims.iter().collect(),
        claim => vec![claim],
    };
    for claim in claims {
        let Some(fields) = claim.as_mapping() else {
            bail!(
                "'{METRIC_KEY}' takes a mapping with 'name', and optionally 'labels' and \
                 'value', or a list of them, got {claim:?}"
            );
        };
        if let Some(other) = fields
            .keys()
            .find(|key| !matches!(key.as_str(), Some("name" | "labels" | "value")))
        {
            bail!(
                "'{METRIC_KEY}' takes 'name', 'labels' and 'value', not '{}'",
                other.as_str().unwrap_or("?")
            );
        }
        match fields.get("name").and_then(Value::as_str) {
            Some(name) if crate::prometheus::is_metric_name(name) => {}
            Some(name) => bail!(
                "'{METRIC_KEY}' name {name:?} is not a metric name, which is letters, digits, '_' \
                 and ':', not starting with a digit"
            ),
            None => bail!("'{METRIC_KEY}' needs the metric's 'name', as a string"),
        }
        if fields
            .get("labels")
            .is_some_and(|labels| !labels.is_mapping())
        {
            bail!("'labels' under '{METRIC_KEY}' takes a mapping of label names to values");
        }
        if let Some(value) = fields.get("value") {
            let numeric = match crate::assertion::matcher(value) {
                Some((directive, _)) => matches!(
                    directive,
                    Directive::Gt
                        | Directive::Ge
                        | Directive::Lt
                        | Directive::Le
                        | Directive::Between
                ),
                None => is_number_or_placeholder(value, placeholders),
            };
            if !numeric {
                bail!(
                    "'value' under '{METRIC_KEY}' takes a number or a numeric matcher such as \
                     {{{GE_KEY}: 1}}, got {value:?}"
                );
            }
        }
    }
    reject_siblings(map, METRIC_KEY)
}

/// The path is parsed here, or a typo in it polls to the task deadline as a field that is never
/// there.
fn validate_same_as(map: &yaml_serde::Mapping, val: &Value) -> Result<()> {
    let Some(path) = val.as_str() else {
        bail!(
            "'{SAME_AS_KEY}' takes the path of another field of the same object, such as \
             'spec.replicas', got {val:?}"
        );
    };
    crate::assertion::validate_field_path(path)
        .map_err(|error| anyhow::anyhow!("'{SAME_AS_KEY}': {error}"))?;
    reject_siblings(map, SAME_AS_KEY)
}

fn validate_absent(map: &yaml_serde::Mapping, val: &Value) -> Result<()> {
    match val.as_bool() {
        Some(true) => {}
        Some(false) => bail!(
            "'{ABSENT_KEY}: false' asserts nothing: to require the key, declare its value, or \
             write {{{NOT_EMPTY_KEY}: true}}"
        ),
        None => bail!(
            "'{ABSENT_KEY}' must be true, got {val:?} \
             (note a quoted \"true\" is a YAML string, not a bool)"
        ),
    }
    reject_siblings(map, ABSENT_KEY)
}

/// A selector picks one element that is there, so `$jig/absent` under it could never fail: a key
/// spelled `conditions[type=Degraded]` is not in the live object either way.
fn reject_absent_selected(key: &Value, val: &Value) -> Result<()> {
    let Some(name) = key.as_str() else {
        return Ok(());
    };
    let absent = matches!(crate::assertion::matcher(val), Some((Directive::Absent, _)));
    if absent && crate::embedded::parse_selector(name).is_ok_and(|s| s.is_some()) {
        bail!(
            "'{name}: {{{ABSENT_KEY}: true}}' would always pass: a selector names an element by \
             what it holds, so there is no key '{name}' to be absent. Asserting that no element \
             matches is not supported"
        );
    }
    Ok(())
}

/// A `$jig/sameAs` naming the field it is written at compares that field with itself, and passes
/// whatever the field holds.
///
/// Embedded documents are skipped, since a path there still starts at the object, and so never
/// names the place inside the document where the matcher is written.
fn reject_same_as_itself(value: &Value, at: &mut Vec<String>) -> Result<()> {
    match value {
        Value::Mapping(map) => {
            if let Some((Directive::SameAs, Value::String(path))) = crate::assertion::matcher(value)
                && crate::assertion::names_field(at, path)
            {
                bail!(
                    "'{SAME_AS_KEY}: {path}' is written at '{path}' itself, so it compares the \
                     field with itself and always passes"
                );
            }
            if crate::assertion::embedded_format(value).is_some() {
                return Ok(());
            }
            for (key, val) in map {
                let Some(name) = key.as_str() else {
                    continue;
                };
                at.push(name.to_string());
                reject_same_as_itself(val, at)?;
                at.pop();
            }
        }
        Value::Sequence(items) => {
            for (index, item) in items.iter().enumerate() {
                at.push(format!("[{index}]"));
                reject_same_as_itself(item, at)?;
                at.pop();
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_not_empty(map: &yaml_serde::Mapping, val: &Value) -> Result<()> {
    match val.as_bool() {
        Some(true) => {}
        Some(false) => bail!(
            "'{NOT_EMPTY_KEY}: false' asserts nothing: to require an empty value, declare it \
             directly as \"\""
        ),
        None => bail!(
            "'{NOT_EMPTY_KEY}' must be true, got {val:?} \
             (note a quoted \"true\" is a YAML string, not a bool)"
        ),
    }

    reject_siblings(map, NOT_EMPTY_KEY)
}

/// A `$jig/fromFile` stands in for one value, so it is the whole mapping or it is a mistake.
///
/// Whether the file exists is not checked here, since the case directory is not known at parse
/// time. `jig lint` and `jig render` check it, so a missing path is still caught without a cluster.
fn validate_from_file(map: &yaml_serde::Mapping, val: &Value) -> Result<()> {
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

    reject_siblings(map, FROM_FILE_KEY)
}

fn validate_lines(map: &yaml_serde::Mapping, val: &Value) -> Result<()> {
    let Some(lines) = val.as_sequence() else {
        bail!("'{LINES_KEY}' must be a list of lines, got {val:?}");
    };

    if lines.is_empty() {
        bail!("'{LINES_KEY}' is empty, so it asserts nothing: list the lines, or drop the matcher");
    }

    for line in lines {
        let Some(text) = line.as_str() else {
            bail!("'{LINES_KEY}' entries must be strings, got {line:?}");
        };
        // A "line" spanning a newline can never equal one, so it would fail forever with a diff
        // that looks like the text is absent.
        if text.contains('\n') {
            bail!(
                "'{LINES_KEY}' entry {text:?} contains a newline, so it can never match a single \
                 line: list each line separately"
            );
        }
    }

    reject_siblings(map, LINES_KEY)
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
                         Remove it, or use 'match' if you meant to match fields"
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

    let namespace = metadata
        .get("namespace")
        .and_then(|v| v.as_str())
        .map(std::string::ToString::to_string);

    let name = metadata.get("name");
    let claim = match mode {
        AssertionMode::All => {
            if name.is_some() {
                bail!(
                    "an 'all' assertion reads every {kind} carrying its labels, so it cannot also \
                     name one, but this one declares metadata.name. Remove it, or use 'match' for \
                     that one object"
                );
            }
            let count = expected_count(metadata)?;
            if count == Some(0) {
                reject_fields_on_none_left(value, metadata)?;
            }
            Claim::All {
                labels: selector_labels(metadata)?,
                count,
            }
        }
        AssertionMode::Any => any_event_claim(value, metadata, &kind)?,
        AssertionMode::Match | AssertionMode::Absent => {
            let Some(name) = name.and_then(Value::as_str) else {
                if mode == AssertionMode::Match {
                    bail!(
                        "assertion missing metadata.name. To assert every {kind} carrying the \
                         other labels instead, set '{ASSERTION_LABEL_KEY}: all'"
                    );
                }
                bail!("assertion missing metadata.name");
            };
            let name = name.to_string();
            if mode == AssertionMode::Match {
                Claim::Match { name }
            } else {
                Claim::Absent { name }
            }
        }
    };

    Ok(AssertionSpec {
        api_version,
        kind,
        claim,
        namespace,
        expected_fields: value.clone(),
    })
}

/// An `any` assertion reads Events, whose names are generated, which carry no labels, and which the
/// API server keeps as one object however often the same thing repeats. So the declared fields are
/// what selects, and a count other than 0 would count objects, not occurrences.
fn any_event_claim(value: &Value, metadata: &Value, kind: &str) -> Result<Claim> {
    if kind != "Event" {
        bail!(
            "an 'any' assertion reads Events, and this one declares kind {kind}. Use 'match' for \
             one object or 'all' for every object carrying some labels"
        );
    }
    if metadata.get("name").is_some() {
        bail!(
            "an 'any' assertion finds an Event by what it says, and an Event's name is generated, \
             but this one declares metadata.name. Remove it"
        );
    }
    if let Some((key, _)) = selector_labels(metadata)?.first() {
        bail!(
            "an 'any' assertion finds an Event by what it says, and Events carry no labels, but \
             this one declares label {key:?}. Select by involvedObject or regarding instead"
        );
    }
    let none = match expected_count(metadata)? {
        None => false,
        Some(0) => true,
        Some(count) => bail!(
            "'{COUNT_LABEL_KEY}: \"{count}\"' on an 'any' assertion would count Event objects, \
             and the API server folds a repeated Event into one object with a count. Only \"0\" \
             is taken, for no such Event"
        ),
    };
    let declares_fields = value.as_mapping().is_some_and(|map| {
        map.keys()
            .filter_map(Value::as_str)
            .any(|key| !matches!(key, "apiVersion" | "kind" | "metadata"))
    });
    if !declares_fields {
        bail!(
            "an 'any' assertion has to say which Event it means, such as its involvedObject, \
             type and reason, and this one declares nothing beside metadata"
        );
    }
    reject_unknown_event_fields(value)?;
    let about = ["involvedObject", "regarding"].iter().find_map(|field| {
        let object = value.get(*field)?;
        let kind = object.get("kind")?.as_str()?;
        let name = object.get("name")?.as_str()?;
        Some(format!("{kind}/{name}"))
    });
    Ok(Claim::Any { none, about })
}

/// No Event carries a field its view does not have, so a count of 0 declaring one, mistyped or
/// named as the other view names it, passes whatever the Events say.
fn reject_unknown_event_fields(value: &Value) -> Result<()> {
    const CORE: [&str; 14] = [
        "action",
        "count",
        "eventTime",
        "firstTimestamp",
        "involvedObject",
        "lastTimestamp",
        "message",
        "reason",
        "related",
        "reportingComponent",
        "reportingInstance",
        "series",
        "source",
        "type",
    ];
    const EVENTS_K8S_IO: [&str; 14] = [
        "action",
        "deprecatedCount",
        "deprecatedFirstTimestamp",
        "deprecatedLastTimestamp",
        "deprecatedSource",
        "eventTime",
        "note",
        "reason",
        "regarding",
        "related",
        "reportingController",
        "reportingInstance",
        "series",
        "type",
    ];
    const OBJECT_REFERENCE: [&str; 7] = [
        "apiVersion",
        "fieldPath",
        "kind",
        "name",
        "namespace",
        "resourceVersion",
        "uid",
    ];
    let api_version = value
        .get("apiVersion")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (fields, other_view, other_fields) = match api_version {
        "v1" => (CORE, "events.k8s.io/v1", EVENTS_K8S_IO),
        "events.k8s.io/v1" => (EVENTS_K8S_IO, "v1", CORE),
        _ => bail!(
            "an 'any' assertion reads Events as apiVersion v1 or events.k8s.io/v1, and this one \
             declares {api_version:?}"
        ),
    };
    let keys = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_mapping)
            .into_iter()
            .flat_map(|map| map.keys())
            .filter_map(|key| key.as_str().map(ToString::to_string))
            .collect()
    };
    for key in keys(Some(value)) {
        if matches!(key.as_str(), "apiVersion" | "kind" | "metadata")
            || fields.contains(&key.as_str())
        {
            continue;
        }
        if other_fields.contains(&key.as_str()) {
            bail!(
                "'{key}' is a field of Events as {other_view}, and this 'any' assertion reads them \
                 as {api_version}, where no Event has it. Use {api_version}'s name for it, or \
                 apiVersion {other_view}"
            );
        }
        bail!("an Event as {api_version} has no field '{key}', so no Event matches it");
    }
    for field in ["involvedObject", "regarding", "related"] {
        if let Some(key) = keys(value.get(field))
            .into_iter()
            .find(|key| !key.starts_with("$jig/") && !OBJECT_REFERENCE.contains(&key.as_str()))
        {
            bail!("an object reference has no field '{key}', so no Event's {field} matches it");
        }
    }
    Ok(())
}

/// The labels of an `all` assertion other than the assertion label, which select the objects.
///
/// Each has to be a plain string: a selector has no matchers, and an unquoted `true` or `8080` is
/// not a string to the API server either.
fn selector_labels(metadata: &Value) -> Result<Vec<(String, String)>> {
    let Some(labels) = metadata.get("labels").and_then(Value::as_mapping) else {
        return Ok(Vec::new());
    };
    let mut selected = Vec::new();
    for (key, value) in labels {
        let Some(key) = key.as_str() else {
            bail!("label key {key:?} is not a string");
        };
        if key == ASSERTION_LABEL_KEY || key == COUNT_LABEL_KEY {
            continue;
        }
        let value = match value {
            Value::String(value) => value,
            Value::Mapping(_) | Value::Sequence(_) | Value::Tagged(_) => bail!(
                "label {key:?} of an 'all' assertion is part of the selector that picks the \
                 objects, and a selector takes plain values, not matchers. Assert the label on \
                 each object with 'match' instead"
            ),
            scalar => {
                let shown =
                    yaml_serde::to_string(scalar).context("failed to serialise a label value")?;
                bail!(
                    "label {key:?} of an 'all' assertion is part of the selector that picks the \
                     objects, so its value has to be a string, and {} is not one. Quote it",
                    shown.trim_end()
                )
            }
        };
        // Either would split the selector the API server is sent into other requirements.
        if key.contains([',', '=', '!']) || value.contains([',', '=', '!']) {
            bail!(
                "label {key:?}: {value:?} cannot be a selector, since it contains ',', '=' or '!'"
            );
        }
        selected.push((key.to_string(), value.clone()));
    }
    Ok(selected)
}

/// A count of 0 selects no object to check fields against, so a declared field would look like a
/// claim and check nothing. The labels are the selector and the namespace is the run's.
fn reject_fields_on_none_left(value: &Value, metadata: &Value) -> Result<()> {
    let declared = |map: &Value, allowed: &[&str]| -> Option<String> {
        map.as_mapping()?
            .keys()
            .filter_map(Value::as_str)
            .find(|key| !allowed.contains(key))
            .map(ToString::to_string)
    };
    let field = declared(value, &["apiVersion", "kind", "metadata"])
        .or_else(|| declared(metadata, &["labels", "namespace"]).map(|k| format!("metadata.{k}")));
    if let Some(field) = field {
        bail!(
            "'{COUNT_LABEL_KEY}: \"0\"' claims no object carries these labels, so there is \
             nothing to check '{field}' against. Remove it, or give the count of objects that \
             have to match"
        );
    }
    Ok(())
}

/// The value of the count label, which has to be a whole number written as a string.
fn expected_count(metadata: &Value) -> Result<Option<usize>> {
    let Some(raw) = metadata.get("labels").and_then(|l| l.get(COUNT_LABEL_KEY)) else {
        return Ok(None);
    };
    let Value::String(text) = raw else {
        let shown = yaml_serde::to_string(raw).context("failed to serialise a label value")?;
        bail!(
            "label '{COUNT_LABEL_KEY}' has to be a string, and {} is not one. Quote it",
            shown.trim_end()
        );
    };
    // `parse` alone would also take "+3".
    match text.parse::<usize>() {
        Ok(count) if text.bytes().all(|b| b.is_ascii_digit()) => Ok(Some(count)),
        _ => bail!("label '{COUNT_LABEL_KEY}' must be a whole number, got '{text}'"),
    }
}

/// Replace every `$jig/fromFile` mapping with the contents of the file it names.
///
/// Runs on the parsed document, so the contents arrive as a string node and no quoting,
/// indentation or YAML metacharacter in the file can change the document's shape.
///
/// `case_dir` is the base for every path, as it is for `manifests:` and a helm values file.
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
                    "failed to read {} for '{FROM_FILE_KEY}': the path is relative to the case \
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
