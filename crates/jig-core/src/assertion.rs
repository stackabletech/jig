//! Matching a declared subset of an object against the live one, and rendering what differs.
//!
//! Subset by default: a declared key must match, an undeclared one is ignored. `$jig/exact` opts
//! one mapping into "these are all the keys". A matcher stands in for a value.
use std::fmt::Write;

use yaml_serde::Value;

use crate::manifest::{ASSERTION_LABEL_KEY, COUNT_LABEL_KEY};

/// `$jig/exact: true` inside a mapping makes that mapping an exact match: keys the live object
/// carries but the assertion does not declare become mismatches.
///
/// Scoped to the mapping it appears in, and not inherited by nested mappings.
pub const EXACT_KEY: &str = "$jig/exact";

/// `$jig/regex: '<pattern>'`, written as a mapping's only key, stands in for the value itself:
/// `ZOOKEEPER_CHROOT: {$jig/regex: '^/znode-[0-9a-f-]+$'}`. It is for values only knowable at run
/// time.
///
/// The pattern must match the value **whole** (see `compile_pattern`).
pub const REGEX_KEY: &str = "$jig/regex";

/// `$jig/contains: '<text>'`, written as a mapping's only key, asserts the value contains the text
/// somewhere, read literally: no character in it has a regex meaning.
///
/// A number or a bool is matched as its text, as `$jig/regex` does. An empty text is rejected at
/// parse time, since every value contains it.
pub const CONTAINS_KEY: &str = "$jig/contains";

/// `$jig/lines: [...]`, written as a mapping's only key, asserts that each entry appears as a
/// complete line of the value.
///
/// Order-independent, and adjacency is not part of the claim. A line matches whole: a substring of
/// a longer line does not count.
pub const LINES_KEY: &str = "$jig/lines";

/// `$jig/notEmpty: true`, written as a mapping's only key, asserts the field is there and has
/// something in it, without saying what.
///
/// A string counts as empty when it is whitespace, not only when it is `""`.
pub const NOT_EMPTY_KEY: &str = "$jig/notEmpty";

/// `$jig/sameAs: <path>`, written as a mapping's only key, asserts the value equals the field at
/// `<path>` of the same object, read from the object's root in the syntax a diff prints.
///
/// Both fields have to be there: two missing fields do not match. Inside `$jig/xml`, `$jig/yaml` and
/// `$jig/json` the path still starts at the object, not at the embedded document.
pub const SAME_AS_KEY: &str = "$jig/sameAs";

/// `$jig/absent: true`, written as a mapping's only key, asserts the key is not there.
///
/// A key present with `null` is there. A missing parent leaves every key below it absent.
pub const ABSENT_KEY: &str = "$jig/absent";

/// `$jig/fromFile: <path>`, written as a mapping's only key, stands in for the value: the contents
/// of that file, relative to the case directory.
///
/// The path is relative to the case directory. Resolved after the document is parsed, so the
/// contents arrive as a string node and no quoting or block-scalar indentation applies to them.
pub const FROM_FILE_KEY: &str = "$jig/fromFile";

/// `$jig/xml: {...}`, written as a mapping's only key, parses the value as XML and matches the
/// declared structure against the result.
///
/// Attributes are `@name` keys, an element's own text is the value or `#text`, and a repeated
/// element is a sequence. A selector such as `property[@name=Directory]` picks one element, and
/// matches whether the document holds one occurrence or many.
pub const XML_KEY: &str = "$jig/xml";

/// `$jig/yaml: {...}`, as `$jig/xml` but for a YAML value.
///
/// Selectors are XML-only: a YAML key may contain `[` literally. Sequences match by position.
pub const YAML_KEY: &str = "$jig/yaml";

/// `$jig/json: {...}`, as `$jig/yaml`. Scalars keep their type, so a port is `8443` and not `"8443"`.
pub const JSON_KEY: &str = "$jig/json";

/// `$jig/gt: <number>`, written as a mapping's only key, asserts the value is a number above it.
///
/// The value may be a YAML number or a string holding one, as [`number`] reads it, so a quantity or
/// a sample value scraped as text compares too. `$jig/ge`, `$jig/lt` and `$jig/le` are the same
/// for the other three comparisons.
pub const GT_KEY: &str = "$jig/gt";
pub const GE_KEY: &str = "$jig/ge";
pub const LT_KEY: &str = "$jig/lt";
pub const LE_KEY: &str = "$jig/le";

/// `$jig/between: [low, high]`, written as a mapping's only key, asserts the value is a number in
/// that range, both ends included.
pub const BETWEEN_KEY: &str = "$jig/between";

/// `$jig/metric: {name: ..., labels: {...}, value: ...}`, written as a mapping's only key, parses
/// the value as Prometheus text and asserts that some sample has the name and labels and that every
/// such sample has the value; a list of them asserts each.
///
/// `labels` is a subset, matched as fields are, and `value` is a number or a numeric matcher.
pub const METRIC_KEY: &str = "$jig/metric";

/// Which kind of document a directive belongs in.
///
/// The parser rejects a directive used in the wrong kind of document, in both directions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectiveScope {
    /// Only in a document labelled as an assertion.
    Assertion,
    /// Only in a document that will be applied to the cluster.
    Applied,
}

/// A `$jig/` directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Directive {
    Exact,
    Regex,
    Contains,
    Lines,
    NotEmpty,
    SameAs,
    Absent,
    Xml,
    Yaml,
    Json,
    FromFile,
    Gt,
    Ge,
    Lt,
    Le,
    Between,
    Metric,
}

impl Directive {
    /// Every directive there is. One missing here is rejected by the parser as unknown.
    pub const ALL: [Self; 17] = [
        Self::Exact,
        Self::Regex,
        Self::Contains,
        Self::Lines,
        Self::NotEmpty,
        Self::SameAs,
        Self::Absent,
        Self::Xml,
        Self::Yaml,
        Self::Json,
        Self::FromFile,
        Self::Gt,
        Self::Ge,
        Self::Lt,
        Self::Le,
        Self::Between,
        Self::Metric,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Exact => EXACT_KEY,
            Self::Regex => REGEX_KEY,
            Self::Contains => CONTAINS_KEY,
            Self::Lines => LINES_KEY,
            Self::NotEmpty => NOT_EMPTY_KEY,
            Self::SameAs => SAME_AS_KEY,
            Self::Absent => ABSENT_KEY,
            Self::Xml => XML_KEY,
            Self::Yaml => YAML_KEY,
            Self::Json => JSON_KEY,
            Self::FromFile => FROM_FILE_KEY,
            Self::Gt => GT_KEY,
            Self::Ge => GE_KEY,
            Self::Lt => LT_KEY,
            Self::Le => LE_KEY,
            Self::Between => BETWEEN_KEY,
            Self::Metric => METRIC_KEY,
        }
    }

    pub const fn scope(self) -> DirectiveScope {
        match self {
            Self::Exact
            | Self::Regex
            | Self::Contains
            | Self::Lines
            | Self::NotEmpty
            | Self::SameAs
            | Self::Absent
            | Self::Xml
            | Self::Yaml
            | Self::Json
            | Self::Gt
            | Self::Ge
            | Self::Lt
            | Self::Le
            | Self::Between
            | Self::Metric => DirectiveScope::Assertion,
            Self::FromFile => DirectiveScope::Applied,
        }
    }
}

/// The matcher this expected value is, and the payload written after its key.
///
/// A matcher is a mapping whose *only* key is the directive; siblings are rejected at parse time.
/// The payload is not checked here, since the parse-time guard did that. `$jig/exact` flags the
/// mapping around it and `$jig/fromFile` builds a value, so neither stands in for one.
pub fn matcher(expected: &Value) -> Option<(Directive, &Value)> {
    let map = expected.as_mapping().filter(|map| map.len() == 1)?;
    let (key, payload) = map.iter().next()?;
    let directive = Directive::ALL
        .into_iter()
        .find(|directive| key.as_str() == Some(directive.key()))?;
    match directive {
        Directive::Regex
        | Directive::Contains
        | Directive::Lines
        | Directive::NotEmpty
        | Directive::SameAs
        | Directive::Absent
        | Directive::Xml
        | Directive::Yaml
        | Directive::Json
        | Directive::Gt
        | Directive::Ge
        | Directive::Lt
        | Directive::Le
        | Directive::Between
        | Directive::Metric => Some((directive, payload)),
        Directive::Exact | Directive::FromFile => None,
    }
}

/// The format a parse directive names, if this expected value is one.
pub fn embedded_format(expected: &Value) -> Option<(crate::embedded::Format, &Value)> {
    match matcher(expected)? {
        (Directive::Xml, declared) => Some((crate::embedded::Format::Xml, declared)),
        (Directive::Yaml, declared) => Some((crate::embedded::Format::Yaml, declared)),
        (Directive::Json, declared) => Some((crate::embedded::Format::Json, declared)),
        _ => None,
    }
}

/// Whether this value is a matcher standing in for a scalar, rather than a mapping of fields.
///
/// Needed where a mapping on the right of a selector means "these child elements" but a matcher
/// means "this element's text".
pub fn is_matcher(value: &Value) -> bool {
    match matcher(value) {
        Some((
            Directive::Regex
            | Directive::Contains
            | Directive::Lines
            | Directive::NotEmpty
            | Directive::SameAs
            | Directive::Absent
            | Directive::Gt
            | Directive::Ge
            | Directive::Lt
            | Directive::Le
            | Directive::Between
            | Directive::Metric,
            _,
        )) => true,
        Some((
            Directive::Xml
            | Directive::Yaml
            | Directive::Json
            | Directive::Exact
            | Directive::FromFile,
            _,
        ))
        | None => false,
    }
}

/// A value read as a number: a YAML number, or a string holding a decimal number, a Kubernetes
/// quantity such as `500m` or `2Gi`, or a Prometheus sample value such as `1.0E9` or `+Inf`.
///
/// Surrounding whitespace is ignored. A bool, `null`, a mapping and a list are not numbers. Compared
/// as `f64`, so integers above 2^53 lose their last digits.
pub fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => {
            let text = text.trim();
            text.parse::<f64>().ok().or_else(|| quantity(text))
        }
        _ => None,
    }
}

/// A Kubernetes quantity with a suffix. One without is a plain number, which `number` already read.
fn quantity(text: &str) -> Option<f64> {
    const BINARY: [&str; 6] = ["Ki", "Mi", "Gi", "Ti", "Pi", "Ei"];
    const DECIMAL: [(&str, f64); 9] = [
        ("n", 1e-9),
        ("u", 1e-6),
        ("m", 1e-3),
        ("k", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ];
    let binary = BINARY
        .iter()
        .zip(1..)
        .map(|(suffix, power)| (*suffix, 1024f64.powi(power)));
    binary.chain(DECIMAL).find_map(|(suffix, factor)| {
        let digits = text.strip_suffix(suffix)?;
        // Only digits, a point and a sign, so `inf` and `NaN` do not take a suffix.
        let plain = !digits.is_empty()
            && digits
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '-'));
        plain
            .then(|| digits.parse::<f64>().ok())
            .flatten()
            .map(|n| n * factor)
    })
}

/// Whether `actual` satisfies the numeric `directive`, or `None` when `directive` is not one or its
/// payload is not a number, which the parse-time guard rules out.
fn holds_number(directive: Directive, payload: &Value, actual: f64) -> Option<bool> {
    match directive {
        Directive::Gt => Some(actual > number(payload)?),
        Directive::Ge => Some(actual >= number(payload)?),
        Directive::Lt => Some(actual < number(payload)?),
        Directive::Le => Some(actual <= number(payload)?),
        Directive::Between => {
            let [low, high] = payload.as_sequence()?.as_slice() else {
                return None;
            };
            Some(number(low)? <= actual && actual <= number(high)?)
        }
        _ => None,
    }
}

/// How a numeric matcher reads in a diff, the bound as it was written so `2Gi` stays `2Gi`.
fn number_claim(directive: Directive, payload: &Value) -> Option<String> {
    let operator = match directive {
        Directive::Gt => ">",
        Directive::Ge => ">=",
        Directive::Lt => "<",
        Directive::Le => "<=",
        Directive::Between => {
            let [low, high] = payload.as_sequence()?.as_slice() else {
                return None;
            };
            return Some(format!(
                "between {} and {}",
                format_value(low),
                format_value(high)
            ));
        }
        _ => return None,
    };
    Some(format!("{operator} {}", format_value(payload)))
}

/// Compiles an assertion pattern, anchored at both ends: the pattern must describe the whole value.
///
/// The matcher and the parse-time guard must both come through here, or a pattern validates under
/// one anchoring and matches under another. Anchors written in the pattern stay harmless.
pub fn compile_pattern(pattern: &str) -> Result<regex::Regex, regex::Error> {
    regex::Regex::new(&format!("^(?:{pattern})$"))
}

#[derive(Debug, Clone)]
pub struct FieldDiff {
    /// Every field that disagreed, in the order the assertion declared them — so a file with three
    /// wrong values reports all three rather than costing three cluster round-trips.
    pub mismatches: Vec<Mismatch>,
}

#[derive(Debug, Clone)]
pub struct Mismatch {
    /// Path segments, not a joined string: Kubernetes keys contain dots (`zoo.cfg`,
    /// `logback.xml`), so a joined path cannot be split back apart.
    pub segments: Vec<String>,
    /// What the assertion declared, rendered for display — a matcher shows its claim rather than a
    /// value, so this is not always something the live object could have held.
    pub expected: String,

    /// What the live object has, or `<missing>` when it has nothing at that path.
    pub actual: String,

    /// `expected` as YAML block style, when it is a mapping or list holding a multi-line string.
    /// Flow syntax puts such a value on one line of thousands of characters, so the diff prints
    /// this instead, and the summary keeps the flow line, whose start says it is a mapping.
    pub expected_block: Option<String>,
    /// As `expected_block`, for `actual`.
    pub actual_block: Option<String>,
}

impl Mismatch {
    /// The path as one string, quoting any segment containing a dot so `data."zoo.cfg"` cannot be
    /// misread as two levels.
    ///
    /// A `[key=value]` segment joins without a separator, so the path reads `property[name=x]`.
    pub fn path(&self) -> String {
        display_segments(&self.segments).join(".")
    }
}

/// Brackets already delimit, so a `[key=value]` segment is never quoted however many dots the value
/// has — `property[name=hive.metastore.warehouse.dir]` cannot be misread.
fn quote_segment(segment: &str) -> String {
    if segment.contains('.') && !segment.starts_with('[') {
        format!("\"{segment}\"")
    } else {
        segment.to_string()
    }
}

/// Path segments as they are shown, with each `[key=value]` folded into the element it selects.
///
/// Quoting is decided per raw segment, before folding, so a dotted value inside the brackets does
/// not drag quotes around the whole segment.
fn display_segments(segments: &[String]) -> Vec<String> {
    let mut folded: Vec<String> = Vec::new();
    for segment in segments {
        let quoted = quote_segment(segment);
        match folded.last_mut() {
            Some(previous) if segment.starts_with('[') => previous.push_str(&quoted),
            _ => folded.push(quoted),
        }
    }
    folded
}

impl std::fmt::Display for FieldDiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for m in &self.mismatches {
            writeln!(f, "  {}:", m.path())?;
            writeln!(f, "-   {}", m.actual)?;
            writeln!(f, "+   {}", m.expected)?;
        }
        Ok(())
    }
}

/// Which fields identify the elements of a list, keyed by document path with array indices removed,
/// so `spec.template.spec.containers.env` and not `spec.template.spec.containers[0].env`.
///
/// The caller supplies these from the Kubernetes schema (`x-kubernetes-list-map-keys`). A list with
/// no entry here matches positionally and whole, which is what the schema's `atomic` lists want.
pub type ListKeys = std::collections::HashMap<String, Vec<String>>;

/// Compare expected fields against actual. Extra keys in an actual mapping are ignored, extra
/// elements in a list matched by position are not.
/// Returns Ok(()) if all expected fields match, or Err(FieldDiff) with mismatches.
pub fn match_fields(expected: &Value, actual: &Value) -> Result<(), FieldDiff> {
    match_fields_with_keys(expected, actual, &ListKeys::new())
}

/// As `match_fields`, but lists named in `keys` are matched by those fields instead of by position.
pub fn match_fields_with_keys(
    expected: &Value,
    actual: &Value,
    keys: &ListKeys,
) -> Result<(), FieldDiff> {
    let cleaned = strip_assertion_labels(expected);
    let actual = strip_jig_metadata(actual, &declared_metadata_keys(&cleaned));
    let mut mismatches = Vec::new();
    compare_values(
        &cleaned,
        &actual,
        &actual,
        &mut Vec::new(),
        &mut mismatches,
        keys,
    );
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(FieldDiff { mismatches })
    }
}

/// The schema path for a document path: array indices and key labels dropped, since the schema
/// describes `containers.env` while the document walks through `containers[name=zookeeper].env`.
fn schema_path(path: &[String]) -> String {
    path.iter()
        .filter(|segment| !segment.starts_with('['))
        .cloned()
        .collect::<Vec<_>>()
        .join(".")
}

/// The values identifying one element, or None if it does not carry all the key fields.
fn key_of(element: &Value, key_fields: &[String]) -> Option<Vec<Value>> {
    let mapping = element.as_mapping()?;
    key_fields
        .iter()
        .map(|field| mapping.get(Value::String(field.clone())).cloned())
        .collect()
}

/// Key values compare by their text, since a selector's value is always a string and
/// `ports[containerPort=8080]` has to find the number.
fn same_key(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| a == b || scalar_text(a).is_some_and(|a| Some(a) == scalar_text(b)))
}

/// The declared element with its key fields taken from the live one it was matched to.
///
/// The key already matched by text, so comparing it again would report `"8080"` against `8080`
/// for an element that was found. Kept rather than removed, so `$jig/exact` still counts it.
fn with_key_of(declared: &Value, live: &Value, key_fields: &[String]) -> Value {
    let mut declared = declared.clone();
    if let (Some(declared), Some(live)) = (declared.as_mapping_mut(), live.as_mapping()) {
        for field in key_fields {
            let field = Value::String(field.clone());
            if let Some(value) = live.get(&field) {
                declared.insert(field, value.clone());
            }
        }
    }
    declared
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// `<missing>`, plus the keys the list does hold: a selector for `type=available` should show
/// that the condition is called `Available`.
fn missing_among(elements: &[Value], key_fields: &[String]) -> String {
    const MAX_NAMED: usize = 6;

    let mut present: Vec<String> = Vec::new();
    for key in elements
        .iter()
        .filter_map(|element| key_of(element, key_fields))
    {
        let key = key.iter().map(format_value).collect::<Vec<_>>().join(",");
        if !present.contains(&key) {
            present.push(key);
        }
    }
    if present.is_empty() {
        return "<missing>".to_string();
    }

    let mut named = present[..MAX_NAMED.min(present.len())].join(", ");
    if present.len() > MAX_NAMED {
        let _ = write!(named, " and {} more", present.len() - MAX_NAMED);
    }
    format!("<missing> among {named}")
}

/// How many elements a key matched, and what each holds, so two same-named properties show the
/// values that clash.
fn several_matching(elements: &[&Value]) -> String {
    const MAX_SHOWN: usize = 4;

    let mut shown = elements[..MAX_SHOWN.min(elements.len())]
        .iter()
        .map(|element| format_value(element))
        .collect::<Vec<_>>()
        .join(", ");
    if elements.len() > MAX_SHOWN {
        let _ = write!(shown, " and {} more", elements.len() - MAX_SHOWN);
    }
    format!("{} elements: {shown}", elements.len())
}

/// A key such as `conditions[type=Available]` read as a selector into the list `conditions`.
///
/// Only when the live mapping has no key spelled that way, since a free-form map may hold one, and
/// only when the declared value is a mapping of fields. Anything else is compared as an ordinary
/// key, which is what the parse-time guard rules out.
fn list_selector<'a>(
    key: &'a Value,
    declared: &Value,
    actual: &yaml_serde::Mapping,
) -> Option<crate::embedded::Selector<'a>> {
    let name = key.as_str()?;
    if actual.contains_key(key)
        || !declared.is_mapping()
        || is_matcher(declared)
        || embedded_format(declared).is_some()
    {
        return None;
    }
    crate::embedded::parse_selector(name).ok().flatten()
}

/// Whether a live key is declared through a selector, so `$jig/exact` on the parent does not
/// report the list a selector reaches into as undeclared.
fn selected_from(
    live_key: &Value,
    declared: &yaml_serde::Mapping,
    actual: &yaml_serde::Mapping,
) -> bool {
    declared.iter().any(|(key, value)| {
        list_selector(key, value, actual)
            .is_some_and(|selector| live_key.as_str() == Some(selector.element))
    })
}

/// Matches one element picked out of a list by a selector.
///
/// The element is the selector's field plus the declared fields, matched as a keyed list of one,
/// so the diff, the missing case and the several-match case are the keyed list's own.
fn compare_selected(
    selector: &crate::embedded::Selector<'_>,
    declared: &Value,
    actual: &yaml_serde::Mapping,
    root: &Value,
    path: &mut Vec<String>,
    mismatches: &mut Vec<Mismatch>,
    keys: &ListKeys,
) {
    path.push(selector.element.to_string());

    let mut element = yaml_serde::Mapping::new();
    for (field, value) in &selector.fields {
        element.insert(Value::String(field.clone()), Value::String(value.clone()));
    }
    if let Some(fields) = declared.as_mapping() {
        for (key, value) in fields {
            element.insert(key.clone(), value.clone());
        }
    }
    let wanted = Value::Sequence(vec![Value::Mapping(element)]);

    let mut keys = keys.clone();
    keys.insert(schema_path(path), selector.field_names());

    match actual.get(selector.element) {
        Some(list @ Value::Sequence(_)) => {
            compare_values(&wanted, list, root, path, mismatches, &keys);
        }
        // Compared against an empty list, so it reads as the element missing, by its selector.
        None => compare_values(
            &wanted,
            &Value::Sequence(Vec::new()),
            root,
            path,
            mismatches,
            &keys,
        ),
        Some(other) => mismatches.push(Mismatch {
            segments: path.clone(),
            expected: format!(
                "a list to select [{}] from",
                crate::embedded::format_selector_fields(
                    selector
                        .fields
                        .iter()
                        .map(|(field, value)| (field.as_str(), value.as_str()))
                )
            ),
            actual: format_value(other),
            expected_block: None,
            actual_block: block(other),
        }),
    }

    path.pop();
}

/// The label and annotation keys an assertion names, so a key the test asks about survives the
/// strip below.
///
/// Walks the subtree rather than one level, because a directive wraps the declared map:
/// `metadata.labels.$jig/exact` holds the keys, not `metadata.labels`.
fn declared_metadata_keys(expected: &Value) -> std::collections::HashSet<String> {
    fn collect(value: &Value, out: &mut std::collections::HashSet<String>) {
        if let Value::Mapping(map) = value {
            for (key, nested) in map {
                if let Some(key) = key.as_str() {
                    out.insert(key.to_string());
                }
                collect(nested, out);
            }
        }
    }

    let mut keys = std::collections::HashSet::new();
    if let Some(metadata) = expected.get("metadata") {
        for field in ["labels", "annotations"] {
            if let Some(node) = metadata.get(field) {
                collect(node, &mut keys);
            }
        }
    }
    keys
}

/// Remove jig's own labels and annotations from a live object before matching, except any the
/// assertion declares.
///
/// Without the removal, `$jig/exact` on `metadata.labels` fails on jig's own provenance keys.
/// Without the exception, no assertion can read `app.kubernetes.io/managed-by`: jig stamps that key
/// too, and every SDP operator sets it to its own controller name, so a test declaring the
/// product's value saw `<missing>` and could not pass whatever the cluster held.
fn strip_jig_metadata(value: &Value, declared: &std::collections::HashSet<String>) -> Value {
    let is_ours = |key: &str| {
        (key.starts_with(crate::stamp::PREFIX) || key == crate::stamp::MANAGED_BY_KEY)
            && !declared.contains(key)
    };

    let Some(metadata) = value.get("metadata") else {
        return value.clone();
    };
    let has_ours = ["labels", "annotations"].iter().any(|field| {
        metadata
            .get(field)
            .and_then(|m| m.as_mapping())
            .is_some_and(|map| map.keys().filter_map(|k| k.as_str()).any(is_ours))
    });
    // Cloning a live object is not free and most of them carry nothing of ours — anything asserted
    // before a stamping step ran, and anything the product created rather than jig.
    if !has_ours {
        return value.clone();
    }

    let mut value = value.clone();
    let Some(Value::Mapping(metadata)) = value.get_mut("metadata") else {
        return value;
    };
    for field in ["labels", "annotations"] {
        let key = Value::String(field.to_string());
        let emptied = match metadata.get_mut(&key) {
            Some(Value::Mapping(map)) => {
                map.retain(|k, _| k.as_str().is_none_or(|k| !is_ours(k)));
                map.is_empty()
            }
            _ => false,
        };
        if emptied {
            metadata.remove(&key);
        }
    }
    value
}

/// Remove the jig assertion and count labels from metadata.labels, and remove
/// the labels key entirely if it becomes empty.
fn strip_assertion_labels(value: &Value) -> Value {
    let mut value = value.clone();
    if let Some(metadata) = value.get_mut("metadata") {
        let emptied = match metadata.get_mut("labels") {
            Some(Value::Mapping(map)) => {
                map.remove(ASSERTION_LABEL_KEY);
                map.remove(COUNT_LABEL_KEY);
                map.is_empty()
            }
            _ => false,
        };
        // An assertion whose only label was ours would otherwise be left matching on an empty
        // labels map, which no real resource has.
        if let (true, Value::Mapping(meta_map)) = (emptied, metadata) {
            meta_map.remove("labels");
        }
    }
    value
}

/// How many differing lines to show per side before eliding, when a value is a whole file.
const MAX_DIFF_LINES: usize = 20;

/// One line naming what did not match, for the summary above the diff.
///
/// Reaches the one-per-task list in the failure report and the `FAILED:` line in a plain run, so it
/// must say something the diff beneath it does not.
pub fn summarise_diff(kind: &str, name: &str, diff: &FieldDiff) -> String {
    format!("{kind}/{name}: {}", summarise_mismatches(diff))
}

/// [`summarise_diff`] without the object it names, for a value that is not one.
pub fn summarise_mismatches(diff: &FieldDiff) -> String {
    match diff.mismatches.as_slice() {
        [only] => describe(only),
        // Every mismatch says what it is, rather than the fields being named and the claims left
        // to the diff. jig knows more than "these did not match": a matcher carries its claim, so
        // `is <empty>, expected not empty` is available, and it is why anyone reads this line.
        // Indented under the heading, the same shape a file with several failed assertions uses.
        many => {
            let listed = MAX_LISTED.min(many.len());
            let mut lines: Vec<String> = many[..listed].iter().map(describe).collect();
            if many.len() > listed {
                lines.push(format!("and {} more", many.len() - listed));
            }
            format!(
                "{} fields do not match:\n    {}",
                many.len(),
                lines.join("\n    ")
            )
        }
    }
}

/// One mismatch as a sentence: what the field is, and what it was declared to be.
fn describe(mismatch: &Mismatch) -> String {
    if differs_only_in_whitespace(&mismatch.actual, &mismatch.expected) {
        return format!("{} {WHITESPACE_ONLY}", mismatch.path());
    }

    let actual = short_value(&mismatch.actual);
    let expected = short_value(&mismatch.expected);

    // Two long values differing past the fortieth character clip to the same text, and a summary
    // reading `is listen.port=8080…, expected listen.port=8080…` claims a difference while showing
    // none, so compare them by line instead.
    if actual == expected {
        return format!(
            "{} {}",
            mismatch.path(),
            describe_lines(&mismatch.actual, &mismatch.expected)
        );
    }

    format!("{} is {actual}, expected {expected}", mismatch.path())
}

/// What differs between two multi-line values, by line: the first line one has and the other
/// lacks, and how many there are.
fn describe_lines(actual: &str, expected: &str) -> String {
    let missing: Vec<&str> = expected
        .lines()
        .filter(|line| !actual.lines().any(|other| other == *line))
        .collect();
    let unexpected: Vec<&str> = actual
        .lines()
        .filter(|line| !expected.lines().any(|other| other == *line))
        .collect();
    let lines = |n: usize| if n == 1 { "line" } else { "lines" };
    match (missing.as_slice(), unexpected.as_slice()) {
        ([], []) => "has the expected lines, but not in the expected order or number".to_string(),
        ([first, ..], []) => format!(
            "lacks {} expected {}, first: {}",
            missing.len(),
            lines(missing.len()),
            short_value(first)
        ),
        ([], [first, ..]) => format!(
            "has {} {} not expected, first: {}",
            unexpected.len(),
            lines(unexpected.len()),
            short_value(first)
        ),
        ([expected_line, ..], [actual_line, ..]) => {
            let more = match unexpected.len().max(missing.len()) - 1 {
                0 => String::new(),
                n => format!(", and {n} more {} differ", lines(n)),
            };
            if short_value(actual_line) != short_value(expected_line) {
                return format!(
                    "has line {}, expected {}{more}",
                    short_value(actual_line),
                    short_value(expected_line)
                );
            }
            let (column, actual_window, expected_window) =
                first_difference(actual_line, expected_line);
            let subject = if actual.lines().count() > 1 || expected.lines().count() > 1 {
                "has a line that differs"
            } else {
                "differs"
            };
            format!(
                "{subject} at column {column}: {actual_window}, expected {expected_window}{more}"
            )
        }
    }
}

/// The 1-based column of the first character two lines differ in, and each line quoted from a
/// little before it, for two lines whose first 40 characters are the same.
fn first_difference(actual: &str, expected: &str) -> (usize, String, String) {
    const LEAD: usize = 16;
    const WIDTH: usize = 40;

    let index = actual
        .chars()
        .zip(expected.chars())
        .take_while(|(a, e)| a == e)
        .count();
    let start = index.saturating_sub(LEAD);
    let window = |line: &str| {
        let mut out = "…".to_string();
        out.extend(line.chars().skip(start).take(WIDTH));
        if line.chars().count() > start + WIDTH {
            out.push('…');
        }
        out
    };
    (index + 1, window(actual), window(expected))
}

/// How many field names a summary lists before it starts counting instead.
const MAX_LISTED: usize = 6;

/// One bounded line, for a summary. The whole value is in the diff directly below.
fn short_value(value: &str) -> String {
    const MAX: usize = 40;

    if value.is_empty() {
        return "<empty>".to_string();
    }

    let first = value.lines().next().unwrap_or("");
    let clipped = first.chars().count() > MAX || value.lines().count() > 1;
    let mut out: String = first.chars().take(MAX).collect();
    if out.trim().is_empty() {
        // A leading blank line, so the first line says nothing about why this mismatched.
        return format!("<{} blank lines>", value.lines().count());
    }
    if clipped {
        out.push('…');
    }
    out
}

/// `-` is what the cluster has and `+` is what the assertion declared, which is the opposite way
/// round from `diff -u`. Travels with the diff, which is shown inline and again in the report.
const DIFF_LEGEND: &str = "(- actual, + expected)";

pub fn render_diff(kind: &str, name: &str, diff: &FieldDiff) -> String {
    render_titled_diff(&format!("Assertion failed: {kind}/{name}"), diff)
}

/// A diff under a heading of its own, for a value that is not an object.
pub fn render_titled_diff(title: &str, diff: &FieldDiff) -> String {
    let mut output = format!("{title}  {DIFF_LEGEND}\n\n");
    write_mismatches(&mut output, diff);
    output
}

/// How many of the objects failing an `all` assertion get their diff shown. The rest are named.
const MAX_OBJECTS_DIFFED: usize = 3;

/// How many objects an `all` assertion names in one list: the ones found, when the count is wrong,
/// or the failing ones after those it shows a diff for.
const MAX_OBJECTS_NAMED: usize = 10;

/// The summary of an `all` assertion that did not hold: nothing was selected, `expected` is given
/// and that many were not, or some of the `selected` objects did not match. `failing` is in the
/// order to report, by name. `selector` is the label selector the objects were listed with, if any.
pub fn summarise_every(
    kind: &str,
    subject: &str,
    selector: Option<&str>,
    expected: Option<usize>,
    selected: &[String],
    failing: &[(String, FieldDiff)],
) -> String {
    let found = selected.len();
    let heading = match expected {
        // The objects left over are the whole failure, so they are named here too.
        Some(0) if found > 0 => {
            return format!(
                "{kind}/{subject}: 0 expected, {found} found: {}",
                name_bounded(kind, selected)
            );
        }
        Some(expected) if expected != found => format!("{expected} expected, {found} found"),
        _ if found == 0 => {
            return format!("{kind}/{subject}: {}", nothing_selected(kind, selector));
        }
        _ => String::new(),
    };
    if failing.is_empty() {
        return format!("{kind}/{subject}: {heading}");
    }
    let listed = MAX_LISTED.min(failing.len());
    let mut lines: Vec<String> = failing[..listed]
        .iter()
        .map(|(name, diff)| summarise_diff(kind, name, diff).replace('\n', "\n    "))
        .collect();
    if failing.len() > listed {
        lines.push(format!("and {} more", failing.len() - listed));
    }
    let separator = if heading.is_empty() { "" } else { ", and " };
    format!(
        "{kind}/{subject}: {heading}{separator}{} of {found} do not match:\n    {}",
        failing.len(),
        lines.join("\n    ")
    )
}

/// The diff of an `all` assertion that did not hold, bounded: the objects found when that many
/// were not `expected`, then a diff for each of the first few failing objects, then the names of
/// some more, then a count. The rest is as for [`summarise_every`].
pub fn render_every_diff(
    kind: &str,
    subject: &str,
    selector: Option<&str>,
    expected: Option<usize>,
    selected: &[String],
    failing: &[(String, FieldDiff)],
) -> String {
    let found = selected.len();
    let mut output = match expected {
        // One per line, because a name can carry its deletionTimestamp.
        Some(0) if found > 0 => {
            let mut output =
                format!("Assertion failed: {kind}/{subject}, 0 expected, {found} found:\n");
            for name in selected.iter().take(MAX_OBJECTS_NAMED) {
                let _ = writeln!(output, "  {kind}/{name}");
            }
            if found > MAX_OBJECTS_NAMED {
                let _ = writeln!(output, "  and {} others", found - MAX_OBJECTS_NAMED);
            }
            return output;
        }
        // The count goes first: with too few objects, the diffs of the ones there are explain
        // nothing about the ones missing.
        Some(expected) if expected != found => {
            let mut heading =
                format!("Assertion failed: {kind}/{subject}, {expected} expected, {found} found");
            if found > 0 {
                let _ = write!(heading, ": {}", name_bounded(kind, selected));
            }
            if failing.is_empty() {
                return heading + "\n";
            }
            let _ = writeln!(
                heading,
                "\n\n{} of {found} do not match  {DIFF_LEGEND}",
                failing.len()
            );
            heading
        }
        _ if found == 0 => {
            return format!(
                "Assertion failed: {kind}/{subject}\n\n{}\n",
                nothing_selected(kind, selector)
            );
        }
        _ => format!(
            "Assertion failed: {kind}/{subject}, {} of {found} do not match  {DIFF_LEGEND}\n",
            failing.len()
        ),
    };
    for (name, diff) in failing.iter().take(MAX_OBJECTS_DIFFED) {
        let _ = writeln!(output, "\n{kind}/{name}");
        write_mismatches(&mut output, diff);
    }
    let rest: Vec<String> = failing
        .get(MAX_OBJECTS_DIFFED..)
        .unwrap_or_default()
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    if !rest.is_empty() {
        let _ = writeln!(
            output,
            "\nand {} more that do not match: {}",
            rest.len(),
            name_bounded(kind, &rest)
        );
    }
    output
}

/// The first few of `names` as `kind/name`, then how many others there are.
fn name_bounded(kind: &str, names: &[String]) -> String {
    let shown: Vec<String> = names
        .iter()
        .take(MAX_OBJECTS_NAMED)
        .map(|name| format!("{kind}/{name}"))
        .collect();
    let mut out = shown.join(", ");
    if names.len() > shown.len() {
        let _ = write!(out, " and {} others", names.len() - shown.len());
    }
    out
}

/// Zero objects fail an `all` assertion, since a kind with nothing in it is usually the breakage:
/// a demo that created no Jobs is broken, not finished.
fn nothing_selected(kind: &str, selector: Option<&str>) -> String {
    match selector {
        Some(labels) => format!(
            "no {kind} in the namespace carries {labels}, and an 'all' assertion needs at least one"
        ),
        None => format!("no {kind} in the namespace, and an 'all' assertion needs at least one"),
    }
}

/// The body of a diff: each mismatch under its path, without a heading.
fn write_mismatches(output: &mut String, diff: &FieldDiff) {
    let mut previous: Vec<String> = Vec::new();

    for m in &diff.mismatches {
        let segments = display_segments(&m.segments);
        let last = segments.len().saturating_sub(1);
        // Parents already on screen from the previous mismatch are not repeated. Counted as a
        // common prefix rather than compared per level: once the paths diverge, every deeper level
        // has to be printed even if a name happens to coincide.
        let shared = segments
            .iter()
            .zip(&previous)
            .take_while(|(a, b)| a == b)
            .count();

        for (i, segment) in segments.iter().enumerate() {
            let indent = "  ".repeat(i + 1);

            if i < last {
                if i >= shared {
                    let _ = writeln!(output, "{indent}{segment}:");
                }
            } else if m.actual_block.is_some() || m.expected_block.is_some() {
                // A structure holding a multi-line string, shown whole and in order rather than
                // as the lines differing from the other side, which is a scalar.
                let _ = writeln!(output, "{indent}{segment}:");
                let inner = "  ".repeat(i + 2);
                write_side(output, &inner, '-', &m.actual, m.actual_block.as_deref());
                write_side(
                    output,
                    &inner,
                    '+',
                    &m.expected,
                    m.expected_block.as_deref(),
                );
            } else if m.actual.contains('\n') || m.expected.contains('\n') {
                // Whole-file values. Printing both in full buries the one changed line, which is
                // what exact matching exists to catch, so show only what differs.
                let _ = writeln!(output, "{indent}{segment}:");
                let inner = "  ".repeat(i + 2);
                if differs_only_in_whitespace(&m.actual, &m.expected) {
                    let _ = writeln!(output, "{inner}{WHITESPACE_ONLY}");
                }
                write_lines(output, &inner, '-', &lines_only_in(&m.actual, &m.expected));
                write_lines(output, &inner, '+', &lines_only_in(&m.expected, &m.actual));
            } else {
                let _ = writeln!(output, "{indent}-   {segment}: {}", visible(&m.actual));
                let _ = writeln!(output, "{indent}+   {segment}: {}", visible(&m.expected));
            }
        }

        previous = segments;
    }
}

fn write_side(output: &mut String, indent: &str, marker: char, text: &str, block: Option<&str>) {
    let Some(block) = block else {
        let _ = writeln!(output, "{indent}{marker}   {}", visible(text));
        return;
    };
    for line in block.lines().take(MAX_DIFF_LINES) {
        if line.is_empty() {
            let _ = writeln!(output, "{indent}{marker}");
        } else {
            let _ = writeln!(output, "{indent}{marker}   {line}");
        }
    }
    if let Some(elided) = block
        .lines()
        .count()
        .checked_sub(MAX_DIFF_LINES)
        .filter(|n| *n > 0)
    {
        let _ = writeln!(output, "{indent}{marker}   ... {elided} more line(s)");
    }
}

fn write_lines(output: &mut String, indent: &str, marker: char, lines: &[&str]) {
    for line in lines.iter().take(MAX_DIFF_LINES) {
        let _ = writeln!(output, "{indent}{marker}   {}", visible(line));
    }
    if let Some(elided) = lines.len().checked_sub(MAX_DIFF_LINES).filter(|n| *n > 0) {
        let _ = writeln!(output, "{indent}{marker}   ... {elided} more line(s)");
    }
}

/// `text` as a diff line shows it: quoted with YAML's escapes when it is empty or holds something
/// a terminal does not show, an [`unprintable`] character such as `\r` or a trailing space or tab,
/// and as itself otherwise.
fn visible(text: &str) -> String {
    let hides_something = text.is_empty()
        || text.ends_with([' ', '\t'])
        || text.chars().any(|c| c != '\n' && unprintable(c));
    if hides_something {
        flow_string(text)
    } else {
        text.to_string()
    }
}

/// Outside YAML's printable set, so a parser would reject or fold it unescaped, and a terminal
/// shows it as nothing or as something else.
fn unprintable(c: char) -> bool {
    matches!(
        c,
        '\u{0}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{feff}'
            | '\u{fffe}'
            | '\u{ffff}'
    )
}

/// What the diff and the summary say when [`differs_only_in_whitespace`] holds.
const WHITESPACE_ONLY: &str = "differs only in line endings, trailing whitespace or blank lines";

/// Whether `a` and `b` differ, but not once trailing spaces, tabs and `\r` are dropped from each
/// line and blank lines are skipped.
fn differs_only_in_whitespace(a: &str, b: &str) -> bool {
    fn significant(text: &str) -> Vec<&str> {
        text.split('\n')
            .map(|line| line.trim_end_matches([' ', '\t', '\r']))
            .filter(|line| !line.is_empty())
            .collect()
    }
    a != b && significant(a) == significant(b)
}

/// Lines occurring in `a` more often than in `b`, in their original order.
///
/// A multiset difference, not a positional one: an inserted line must not report every line after
/// it as changed. Split on `\n` alone, so a `\r` stays part of its line and a missing final newline
/// is an empty line: `str::lines` hides both.
fn lines_only_in<'a>(a: &'a str, b: &str) -> Vec<&'a str> {
    let mut available: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for line in b.split('\n') {
        *available.entry(line).or_default() += 1;
    }

    a.split('\n')
        .filter(|line| match available.get_mut(line) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

/// `root` is the whole live object, for `$jig/sameAs` to read its path from.
fn compare_values(
    expected: &Value,
    actual: &Value,
    root: &Value,
    path: &mut Vec<String>,
    mismatches: &mut Vec<Mismatch>,
    keys: &ListKeys,
) {
    // Before the mapping arm: a matcher looks like a one-key mapping but stands for a scalar. A
    // payload of the wrong type, which the parse-time guard rules out, falls through to ordinary
    // comparison and reports a mismatch rather than passing.
    match matcher(expected) {
        Some((Directive::Regex, Value::String(pattern))) => {
            match_regex(pattern, actual, path, mismatches);
            return;
        }
        Some((Directive::Contains, Value::String(wanted))) => {
            match_contains(wanted, actual, path, mismatches);
            return;
        }
        Some((Directive::Lines, Value::Sequence(lines))) => {
            let wanted: Vec<String> = lines
                .iter()
                .map(|line| line.as_str().unwrap_or_default().to_string())
                .collect();
            match_lines(&wanted, actual, path, mismatches);
            return;
        }
        Some((Directive::NotEmpty, _)) => {
            match_not_empty(actual, path, mismatches);
            return;
        }
        Some((Directive::SameAs, Value::String(reference))) => {
            match_same_as(reference, root, actual, path, mismatches);
            return;
        }
        Some((Directive::Absent, _)) => {
            mismatches.push(Mismatch {
                segments: path.clone(),
                expected: "<absent>".to_string(),
                actual: format_value(actual),
                expected_block: None,
                actual_block: block(actual),
            });
            return;
        }
        Some((
            directive @ (Directive::Gt
            | Directive::Ge
            | Directive::Lt
            | Directive::Le
            | Directive::Between),
            payload,
        )) => {
            match_number(directive, payload, actual, path, mismatches);
            return;
        }
        Some((Directive::Metric, claims)) => {
            match_metric(claims, actual, root, path, mismatches, keys);
            return;
        }
        _ => {}
    }
    if let Some((format, declared)) = embedded_format(expected) {
        match_embedded(format, declared, actual, root, path, mismatches, keys);
        return;
    }

    // An XML element occurring once parses to a mapping and twice to a sequence, so a selector —
    // which desugars to a keyed sequence — has to match both. Gated on the path being a keyed list,
    // which for a Kubernetes field is never a single mapping, so this only ever fires inside a parsed
    // document. Without it a selector would work on `<property>` four times and fail on one.
    if let (Value::Sequence(_), Value::Mapping(_)) = (expected, actual)
        && keys.contains_key(&schema_path(path))
    {
        let single = Value::Sequence(vec![actual.clone()]);
        compare_values(expected, &single, root, path, mismatches, keys);
        return;
    }

    match (expected, actual) {
        (Value::Mapping(exp_map), Value::Mapping(act_map)) => {
            compare_mapping(exp_map, act_map, root, path, mismatches, keys);
        }
        (Value::Sequence(exp_seq), Value::Sequence(act_seq)) => {
            // Keying only applies if every declared element carries the key fields. `ownerReferences`
            // is keyed by `uid` and every assertion in the suite omits it deliberately — the uid is
            // random per install — so without this the element can never be found and the assertion
            // polls to its deadline instead of matching. Positional is the only thing that can be
            // right when the assertion has not said which element it means. An empty list declares
            // no element to key on, and says there are none, which only the whole list can check.
            let usable = keys.get(&schema_path(path)).filter(|key_fields| {
                !exp_seq.is_empty()
                    && exp_seq
                        .iter()
                        .all(|item| key_of(item, key_fields).is_some())
            });

            match usable {
                // Identified by field: find each declared element wherever it is, and label it by
                // its key so a diff reads `env[name=COMMON_VAR]` rather than an index that means
                // nothing to the person reading it.
                Some(key_fields) => {
                    compare_keyed_seq(exp_seq, act_seq, key_fields, root, path, mismatches, keys);
                }
                None => compare_positional_seq(exp_seq, act_seq, root, path, mismatches, keys),
            }
        }
        _ => compare_scalar(expected, actual, path, mismatches),
    }
}

fn compare_mapping(
    exp_map: &yaml_serde::Mapping,
    act_map: &yaml_serde::Mapping,
    root: &Value,
    path: &mut Vec<String>,
    mismatches: &mut Vec<Mismatch>,
    keys: &ListKeys,
) {
    let exact = exp_map
        .get(EXACT_KEY)
        .and_then(yaml_serde::Value::as_bool)
        .unwrap_or(false);

    for (key, exp_val) in exp_map {
        if key.as_str() == Some(EXACT_KEY) {
            continue;
        }
        if let Some(selector) = list_selector(key, exp_val, act_map) {
            compare_selected(&selector, exp_val, act_map, root, path, mismatches, keys);
            continue;
        }

        path.push(key_name(key));

        match act_map.get(key) {
            Some(act_val) => compare_values(exp_val, act_val, root, path, mismatches, keys),
            None if satisfied_by_absence(exp_val) => {}
            None => mismatches.push(missing(exp_val, root, path)),
        }

        path.pop();
    }

    if exact {
        for (key, act_val) in act_map {
            if exp_map.contains_key(key) || selected_from(key, exp_map, act_map) {
                continue;
            }

            path.push(key_name(key));
            mismatches.push(Mismatch {
                segments: path.clone(),
                expected: "<absent>".to_string(),
                actual: format_value(act_val),
                expected_block: None,
                actual_block: block(act_val),
            });
            path.pop();
        }
    }
}

fn compare_keyed_seq(
    exp_seq: &[Value],
    act_seq: &[Value],
    key_fields: &[String],
    root: &Value,
    path: &mut Vec<String>,
    mismatches: &mut Vec<Mismatch>,
    keys: &ListKeys,
) {
    for exp_item in exp_seq {
        let wanted = key_of(exp_item, key_fields)
            .expect("every element must carry the key fields, as filtered above");
        let values: Vec<String> = wanted.iter().map(format_value).collect();
        path.push(format!(
            "[{}]",
            crate::embedded::format_selector_fields(
                key_fields
                    .iter()
                    .map(String::as_str)
                    .zip(values.iter().map(String::as_str))
            )
        ));

        let found: Vec<&Value> = act_seq
            .iter()
            .filter(|a| key_of(a, key_fields).is_some_and(|key| same_key(&key, &wanted)))
            .collect();

        match found.as_slice() {
            [act_item] => {
                let exp_item = with_key_of(exp_item, act_item, key_fields);
                compare_values(&exp_item, act_item, root, path, mismatches, keys);
            }
            [] => mismatches.push(Mismatch {
                segments: path.clone(),
                expected: format_value(exp_item),
                actual: missing_among(act_seq, key_fields),
                expected_block: block(exp_item),
                actual_block: None,
            }),
            // The API server usually rejects two under one schema key. A
            // selector or a parsed document can hold them, and comparing against
            // either one would make the verdict depend on the order.
            several => mismatches.push(Mismatch {
                segments: path.clone(),
                expected: "exactly one element".to_string(),
                actual: several_matching(several),
                expected_block: None,
                actual_block: None,
            }),
        }

        path.pop();
    }
}

fn compare_positional_seq(
    exp_seq: &[Value],
    act_seq: &[Value],
    root: &Value,
    path: &mut Vec<String>,
    mismatches: &mut Vec<Mismatch>,
    keys: &ListKeys,
) {
    for (i, exp_item) in exp_seq.iter().enumerate() {
        path.push(format!("[{i}]"));

        match act_seq.get(i) {
            Some(act_item) => {
                compare_values(exp_item, act_item, root, path, mismatches, keys);
            }
            None if satisfied_by_absence(exp_item) => {}
            None => mismatches.push(missing(exp_item, root, path)),
        }

        path.pop();
    }

    // A list matched by position is matched whole, as kuttl's did. As a prefix, `command: [sh, -c]`
    // passes whatever follows it, and a ported assertion silently loses its length check.
    for (i, act_item) in act_seq.iter().enumerate().skip(exp_seq.len()) {
        path.push(format!("[{i}]"));
        mismatches.push(Mismatch {
            segments: path.clone(),
            expected: "<absent>".to_string(),
            actual: format_value(act_item),
            expected_block: None,
            actual_block: block(act_item),
        });
        path.pop();
    }
}

fn compare_scalar(
    expected: &Value,
    actual: &Value,
    path: &[String],
    mismatches: &mut Vec<Mismatch>,
) {
    if expected != actual {
        // Across types the string side is quoted the way YAML would: otherwise `8080` and
        // `'8080'` print alike, and `8081` against `'8080'` hides the second difference.
        let (expected_text, actual_text) =
            if std::mem::discriminant(expected) == std::mem::discriminant(actual) {
                (format_value(expected), format_value(actual))
            } else {
                (typed(expected), typed(actual))
            };
        mismatches.push(Mismatch {
            segments: path.to_vec(),
            expected: expected_text,
            actual: actual_text,
            expected_block: block(expected),
            actual_block: block(actual),
        });
    }
}

/// Parses the live value as `format`, then matches the declared structure against the result.
///
/// Selectors are rewritten into keyed sequences, so subset matching, `$jig/exact`, nested matchers
/// and diff labelling all apply inside the parsed document.
fn match_embedded(
    format: crate::embedded::Format,
    declared: &Value,
    actual: &Value,
    root: &Value,
    path: &mut Vec<String>,
    mismatches: &mut Vec<Mismatch>,
    keys: &ListKeys,
) {
    let Value::String(text) = actual else {
        mismatches.push(Mismatch {
            segments: path.clone(),
            expected: format.describe().to_string(),
            actual: format_value(actual),
            expected_block: None,
            actual_block: block(actual),
        });
        return;
    };

    let parsed = match crate::embedded::parse(format, text) {
        Ok(parsed) => parsed,
        // A value that is not the document it claims to be is a finding about the product, so it is
        // reported as itself rather than as every declared field being missing from a tree that was
        // never built.
        Err(error) => {
            mismatches.push(Mismatch {
                segments: path.clone(),
                expected: format.describe().to_string(),
                actual: format!("{error:#}"),
                expected_block: None,
                actual_block: None,
            });
            return;
        }
    };

    let mut keys = keys.clone();
    let declared = match crate::embedded::desugar(declared, &schema_path(path), &mut keys) {
        Ok(declared) => declared,
        // Guarded at parse time, so reaching this means the guard and the matcher disagree.
        Err(error) => {
            mismatches.push(Mismatch {
                segments: path.clone(),
                expected: format!("{error:#}"),
                actual: format_value(actual),
                expected_block: None,
                actual_block: block(actual),
            });
            return;
        }
    };

    compare_values(&declared, &parsed, root, path, mismatches, &keys);
}

fn match_lines(wanted: &[String], actual: &Value, path: &[String], mismatches: &mut Vec<Mismatch>) {
    let Value::String(text) = actual else {
        mismatches.push(Mismatch {
            segments: path.to_vec(),
            expected: format!("lines: {}", wanted.join(", ")),
            actual: format_value(actual),
            expected_block: None,
            actual_block: block(actual),
        });
        return;
    };

    // Trailing whitespace is stripped from the file's lines but not from what was declared: a
    // trailing space in a generated config is invisible and would otherwise produce a failure
    // nobody can read. Leading whitespace is kept — indentation is part of a line in YAML or XML.
    let present: Vec<&str> = text.lines().map(str::trim_end).collect();

    for line in wanted {
        if present.contains(&line.as_str()) {
            continue;
        }
        mismatches.push(Mismatch {
            segments: path.to_vec(),
            expected: format!("line {line:?}"),
            actual: match nearest_line(line, &present) {
                // The overwhelmingly common failure is the right key with the wrong value, so
                // saying which line the file has instead is the difference between "something is
                // missing" and a diagnosis.
                Some(near) => format!("{near:?}"),
                None => "<no similar line>".to_string(),
            },
            expected_block: None,
            actual_block: None,
        });
    }
}

/// The line in the file most like `wanted`, if any is like it at all.
///
/// Measured as how much of the start *and* the end the two share, so `-Xms3276m` still matches
/// `-Xmx3276m`. A shared prefix alone would miss it.
///
/// The one line with the same key before the first `=` is near however little else it shares. On a
/// short properties line the value is most of the line, so `=error` against `=warn` shares too
/// little to pass on affixes alone. A key several lines share (`--conf`, `<Logger name`) says
/// nothing about which of them was meant, so it counts for nothing.
fn nearest_line<'a>(wanted: &str, present: &[&'a str]) -> Option<&'a str> {
    let key = |line: &str| line.split_once('=').map(|(key, _)| key.to_string());
    let same_key: Vec<&str> = match key(wanted) {
        Some(wanted_key) => present
            .iter()
            .copied()
            .filter(|line| key(line).as_ref() == Some(&wanted_key))
            .collect(),
        None => Vec::new(),
    };
    present
        .iter()
        .map(|line| (shared_ends(wanted, line), *line))
        .filter(|(shared, line)| *shared * 2 >= wanted.chars().count() || same_key == [*line])
        .max_by_key(|(shared, _)| *shared)
        .map(|(_, line)| line)
}

/// Characters shared at the start plus characters shared at the end, never counting more than
/// either string has.
fn shared_ends(a: &str, b: &str) -> usize {
    let common = |x: &mut dyn Iterator<Item = (char, char)>| x.take_while(|(p, q)| p == q).count();
    let front = common(&mut a.chars().zip(b.chars()));
    let back = common(&mut a.chars().rev().zip(b.chars().rev()));
    (front + back).min(a.chars().count()).min(b.chars().count())
}

/// Matches a live value against a pattern.
///
/// A mapping or sequence is a mismatch, as is a pattern that does not compile: both fail rather
/// than pass.
fn match_regex(pattern: &str, actual: &Value, path: &[String], mismatches: &mut Vec<Mismatch>) {
    let text = match actual {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    };

    let matched = match (&text, compile_pattern(pattern)) {
        (Some(text), Ok(compiled)) => compiled.is_match(text),
        _ => false,
    };

    if !matched {
        mismatches.push(Mismatch {
            segments: path.to_vec(),
            // Marked as a pattern, or a failure reads as a mismatch against a literal nobody wrote.
            expected: format!("=~ {pattern}"),
            actual: text.unwrap_or_else(|| format_value(actual)),
            expected_block: None,
            actual_block: None,
        });
    }
}

/// Matches a live value against a numeric matcher. A value that is not a number fails, and says so.
fn match_number(
    directive: Directive,
    payload: &Value,
    actual: &Value,
    path: &[String],
    mismatches: &mut Vec<Mismatch>,
) {
    let live = number(actual);
    if live.and_then(|n| holds_number(directive, payload, n)) == Some(true) {
        return;
    }
    mismatches.push(Mismatch {
        segments: path.to_vec(),
        expected: number_claim(directive, payload).unwrap_or_else(|| format_value(payload)),
        actual: match live {
            Some(_) => format_value(actual),
            None => format!("{} (not a number)", typed(actual)),
        },
        expected_block: None,
        actual_block: None,
    });
}

/// The claims a `$jig/metric` payload makes: one mapping, or each entry of a list.
fn metric_claims(payload: &Value) -> Vec<&Value> {
    match payload {
        Value::Sequence(claims) => claims.iter().collect(),
        claim => vec![claim],
    }
}

/// Matches a live value, read as Prometheus text, against each claim of a `$jig/metric`.
///
/// Each claim that no sample satisfies is its own mismatch, at `path` and then the metric's name, so
/// the summary line leads with the name rather than clipping it.
fn match_metric(
    claims: &Value,
    actual: &Value,
    root: &Value,
    path: &[String],
    mismatches: &mut Vec<Mismatch>,
    keys: &ListKeys,
) {
    const DESCRIBED: &str = "Prometheus metrics";
    let samples = match actual {
        Value::String(text) => crate::prometheus::parse(text).map_err(|error| format!("{error:#}")),
        other => Err(format_value(other)),
    };
    let samples = match samples {
        Ok(samples) => samples,
        Err(actual) => {
            mismatches.push(Mismatch {
                segments: path.to_vec(),
                expected: DESCRIBED.to_string(),
                actual,
                expected_block: None,
                actual_block: None,
            });
            return;
        }
    };

    for claim in metric_claims(claims) {
        if let Some(found) = metric_failure(claim, &samples, root, keys) {
            let name = claim
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mut segments = path.to_vec();
            segments.push(name.to_string());
            let detail = metric_claim_detail(claim);
            mismatches.push(Mismatch {
                segments,
                expected: if detail.is_empty() {
                    "a sample".to_string()
                } else {
                    detail
                },
                actual: found,
                expected_block: None,
                actual_block: None,
            });
        }
    }
}

/// The declared labels with every number and bool turned into its text, since a label value is
/// always text and `port: 9866` means `port="9866"`.
fn declared_labels(claim: &Value) -> Option<Value> {
    let labels = claim.get("labels")?.as_mapping()?;
    Some(Value::Mapping(
        labels
            .iter()
            .map(|(name, value)| {
                let value = match value {
                    Value::Number(_) | Value::Bool(_) if name.as_str() != Some(EXACT_KEY) => {
                        Value::String(scalar_text(value).unwrap_or_default())
                    }
                    other => other.clone(),
                };
                (name.clone(), value)
            })
            .collect(),
    ))
}

fn labels_match(
    claim: &Value,
    sample: &crate::prometheus::Sample,
    root: &Value,
    keys: &ListKeys,
) -> bool {
    let Some(declared) = declared_labels(claim) else {
        return true;
    };
    let live = Value::Mapping(
        sample
            .labels
            .iter()
            .map(|(name, value)| (Value::String(name.clone()), Value::String(value.clone())))
            .collect(),
    );
    let mut found = Vec::new();
    compare_values(&declared, &live, root, &mut Vec::new(), &mut found, keys);
    found.is_empty()
}

/// A plain number compares by value, so `3` matches a sample written `3.0`.
fn value_matches(claim: &Value, sample: &crate::prometheus::Sample) -> bool {
    match claim.get("value") {
        None => true,
        Some(declared) => match matcher(declared) {
            Some((directive, payload)) => {
                holds_number(directive, payload, sample.value) == Some(true)
            }
            None => number(declared) == Some(sample.value),
        },
    }
}

/// What the body has instead, when `claim` does not hold: the samples of that name, those whose
/// labels match but whose value does not first, or the nearest name when there is none of it.
///
/// A claim holds when at least one sample has its name and labels, and every such sample has its
/// value. Every, not any, so `{name: up, value: 1}` fails when one of several targets is down.
fn metric_failure(
    claim: &Value,
    samples: &[crate::prometheus::Sample],
    root: &Value,
    keys: &ListKeys,
) -> Option<String> {
    const MAX_SHOWN: usize = 3;

    let name = claim
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (labelled, others): (Vec<_>, Vec<_>) = samples
        .iter()
        .filter(|sample| sample.name == name)
        .partition(|sample| labels_match(claim, sample, root, keys));
    let wrong_value: Vec<_> = labelled
        .iter()
        .copied()
        .filter(|sample| !value_matches(claim, sample))
        .collect();
    if !labelled.is_empty() && wrong_value.is_empty() {
        return None;
    }

    let of_name: Vec<_> = wrong_value.into_iter().chain(others).collect();
    if of_name.is_empty() {
        let mut names: Vec<&str> = samples.iter().map(|sample| sample.name.as_str()).collect();
        names.dedup();
        let nearest = names
            .iter()
            .map(|candidate| (shared_ends(name, candidate), *candidate))
            .filter(|(shared, _)| *shared * 2 >= name.chars().count())
            .max_by_key(|(shared, _)| *shared);
        return Some(match nearest {
            Some((_, near)) => format!("<missing>, nearest name: {near}"),
            None => format!("<missing> among {} samples", samples.len()),
        });
    }

    let mut shown = of_name
        .iter()
        .take(MAX_SHOWN)
        .map(|sample| sample.labels_and_value())
        .collect::<Vec<_>>()
        .join(", ");
    if of_name.len() > MAX_SHOWN {
        let _ = write!(shown, " and {} more", of_name.len() - MAX_SHOWN);
    }
    Some(shown)
}

/// A claim as the exposition format would write the sample it wants, with any matcher in place of
/// a label value or the value: `metric requests_total{request="Metadata"} >= 1`.
fn metric_claim(claim: &Value) -> String {
    let name = claim
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let detail = metric_claim_detail(claim);
    if detail.is_empty() || detail.starts_with('{') {
        format!("metric {name}{detail}")
    } else {
        format!("metric {name} {detail}")
    }
}

/// [`metric_claim`] without the name: `{request="Metadata"} >= 1`, `>= 1`, or empty for a claim
/// that the name is there.
fn metric_claim_detail(claim: &Value) -> String {
    let mut out = String::new();
    if let Some(Value::Mapping(labels)) = declared_labels(claim) {
        let shown: Vec<String> = labels
            .iter()
            .filter(|(label, _)| label.as_str() != Some(EXACT_KEY))
            .map(|(label, value)| match value {
                Value::String(text) => format!("{}={}", key_name(label), double_quoted(text)),
                other => format!("{} {}", key_name(label), format_value(other)),
            })
            .collect();
        if !shown.is_empty() {
            let _ = write!(out, "{{{}}}", shown.join(","));
        }
    }
    if let Some(value) = claim.get("value") {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&format_value(value));
    }
    out
}

/// Matches a live value against a fixed text it has to contain.
///
/// A mapping, sequence or null is a mismatch.
fn match_contains(wanted: &str, actual: &Value, path: &[String], mismatches: &mut Vec<Mismatch>) {
    let text = match actual {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => {
            mismatches.push(Mismatch {
                segments: path.to_vec(),
                expected: contains_claim(wanted),
                actual: format_value(actual),
                expected_block: None,
                actual_block: block(actual),
            });
            return;
        }
    };

    if !text.contains(wanted) {
        mismatches.push(Mismatch {
            segments: path.to_vec(),
            expected: contains_claim(wanted),
            actual: contains_excerpt(&text, wanted),
            expected_block: None,
            actual_block: None,
        });
    }
}

/// Quoted, so a failure shows where the text starts and ends, spaces included.
fn contains_claim(wanted: &str) -> String {
    format!("contains {}", double_quoted(wanted))
}

/// What a failed `$jig/contains` shows of the value, always on one line: the whole value when it is
/// one short line, or else a window of one line, around the longest start of the wanted text found.
///
/// The value is often a whole response body or config file, and printed whole it buries the one
/// line that was nearly right.
fn contains_excerpt(text: &str, wanted: &str) -> String {
    const WIDTH: usize = 100;
    const LEAD: usize = 30;

    let total = text.chars().count();
    if !text.contains('\n') && total <= WIDTH {
        return text.to_string();
    }

    let window = |line: &str, start: usize| {
        let mut out = String::new();
        if start > 0 {
            out.push('…');
        }
        out.extend(line.chars().skip(start).take(WIDTH));
        if line.chars().count() > start + WIDTH {
            out.push('…');
        }
        double_quoted(&out)
    };

    let lines: Vec<&str> = text.lines().collect();
    let where_ = |index: usize| {
        if lines.len() > 1 {
            format!("line {} of {}", index + 1, lines.len())
        } else {
            format!("{total} characters")
        }
    };

    if let Some((index, column, shared)) = nearest_start(&lines, wanted) {
        return format!(
            "{} ({}, with the first {shared} characters of the text)",
            window(lines[index], column.saturating_sub(LEAD)),
            where_(index)
        );
    }
    let shape = if lines.len() > 1 {
        format!("{} lines", lines.len())
    } else {
        format!("{total} characters")
    };
    format!(
        "{} ({shape}, none holding the start of the text)",
        window(lines.first().copied().unwrap_or(""), 0)
    )
}

/// The line holding the longest start of `wanted`, the character column it begins at, and how many
/// characters of `wanted` it shares. At least half of `wanted`'s first line has to be there, or the
/// window would sit on a coincidence such as a shared first word.
///
/// Of several lines holding it, the shortest wins: in a metrics body or a config file the `# HELP`
/// line or a comment mentions the key too, and the line with least else in it is the value.
///
/// Leading line breaks are skipped: a text pinning a whole line, `"\ncommand &\n"`, has an empty
/// first line, which leaves nothing to look for.
fn nearest_start(lines: &[&str], wanted: &str) -> Option<(usize, usize, usize)> {
    let wanted = wanted.trim_start_matches(['\n', '\r']);
    let first_line = wanted.lines().next().unwrap_or(wanted);
    let length = first_line.chars().count();
    if length == 0 {
        return None;
    }
    let shortest = (length / 2).max(4).min(length);
    (shortest..=length).rev().find_map(|shared| {
        let prefix: String = first_line.chars().take(shared).collect();
        lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| line.find(&prefix).map(|byte| (index, line, byte)))
            .min_by_key(|(_, line, _)| line.len())
            .map(|(index, line, byte)| (index, line[..byte].chars().count(), shared))
    })
}

fn key_name(key: &Value) -> String {
    key.as_str()
        .map_or_else(|| flow(key), std::string::ToString::to_string)
}

fn format_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "<null>".to_string(),
        // A matcher reaches here when the key it stands for is *missing*, so the value is never
        // matched and the mapping is reported whole. Worded the way the matcher words its own
        // mismatch, so the two failures read alike.
        other => matcher_summary(other).unwrap_or_else(|| flow(other)),
    }
}

/// `value` as YAML flow syntax, on one line, so a mapping fits the `-`/`+` line of a diff and
/// clips like any other value in a summary.
///
/// `$jig/exact` is dropped, because it constrains keys the live mapping has and none of those are
/// shown here. Every other directive is shown as declared: a summary such as `lines: a, b` reads as
/// YAML inside a mapping and says something else. Each mapping and list stops listing entries past
/// `MAX_FLOW_LEN` characters and says how many it left out.
fn flow(value: &Value) -> String {
    match value {
        Value::Mapping(map) => {
            let entries = map
                .iter()
                .filter(|(key, _)| key.as_str() != Some(EXACT_KEY))
                .map(|(key, value)| format!("{}: {}", flow(key), flow(value)));
            let total = map.len() - usize::from(map.contains_key(EXACT_KEY));
            format!("{{{}}}", flow_entries(entries, total))
        }
        Value::Sequence(seq) => format!("[{}]", flow_entries(seq.iter().map(flow), seq.len())),
        Value::String(s) => flow_string(s),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Tagged(tagged) => format!("{} {}", tagged.tag, flow(&tagged.value)),
    }
}

/// As `flow`, except that `null` keeps the spelling every other diff line gives it.
fn typed(value: &Value) -> String {
    if value.is_null() {
        format_value(value)
    } else {
        flow(value)
    }
}

/// `value` as YAML block style, if it is a mapping or list holding a multi-line string, which is
/// written as a `|` literal. Nested values holding none stay in flow syntax, one line each.
fn block(value: &Value) -> Option<String> {
    if !matches!(value, Value::Mapping(_) | Value::Sequence(_))
        || matcher_summary(value).is_some()
        || !holds_multi_line(value)
    {
        return None;
    }
    let mut lines = Vec::new();
    write_block(value, 0, &mut lines);
    Some(lines.join("\n"))
}

fn holds_multi_line(value: &Value) -> bool {
    match value {
        Value::String(s) => is_literal(s),
        Value::Mapping(map) => map.values().any(holds_multi_line),
        Value::Sequence(seq) => seq.iter().any(holds_multi_line),
        _ => false,
    }
}

/// Whether `s` can be a `|` literal: it has several lines, and nothing a literal cannot hold.
fn is_literal(s: &str) -> bool {
    s.contains('\n') && !s.chars().any(|c| c != '\n' && unprintable(c))
}

fn write_block(value: &Value, depth: usize, lines: &mut Vec<String>) {
    let indent = "  ".repeat(depth);
    match value {
        Value::Mapping(map) => {
            for (key, entry) in map {
                if key.as_str() != Some(EXACT_KEY) {
                    write_block_entry(format!("{indent}{}:", flow(key)), entry, depth, lines);
                }
            }
        }
        Value::Sequence(seq) => {
            for entry in seq {
                write_block_entry(format!("{indent}-"), entry, depth, lines);
            }
        }
        other => lines.push(format!("{indent}{}", flow(other))),
    }
}

/// One mapping entry or list element: `head` is `key:` or `-`, already indented by `depth`.
fn write_block_entry(head: String, value: &Value, depth: usize, lines: &mut Vec<String>) {
    match value {
        Value::String(s) if is_literal(s) => {
            let chomp = if s.ends_with('\n') { "" } else { "-" };
            lines.push(format!("{head} |{chomp}"));
            let indent = "  ".repeat(depth + 1);
            for line in s.strip_suffix('\n').unwrap_or(s).split('\n') {
                // A blank line carries no indentation, which YAML allows, so it prints as nothing.
                if line.is_empty() {
                    lines.push(String::new());
                } else {
                    lines.push(format!("{indent}{line}"));
                }
            }
        }
        nested if holds_multi_line(nested) => {
            lines.push(head);
            write_block(nested, depth + 1, lines);
        }
        other => lines.push(format!("{head} {}", flow(other))),
    }
}

/// Characters of one mapping's or list's entries before the rest are counted instead of shown.
const MAX_FLOW_LEN: usize = 300;

fn flow_entries(entries: impl Iterator<Item = String>, total: usize) -> String {
    let mut out = String::new();
    let mut shown = 0;
    for entry in entries {
        if out.len() >= MAX_FLOW_LEN {
            break;
        }
        if shown > 0 {
            out.push_str(", ");
        }
        out.push_str(&entry);
        shown += 1;
    }
    if shown < total {
        let _ = write!(out, ", … ({} more)", total - shown);
    }
    out
}

/// Plain where the plain spelling reads back as this same string inside a flow sequence, double
/// quoted otherwise: `${ADDRESS}`, `a, b`, `true` and `8080` all need quotes there.
fn flow_string(s: &str) -> String {
    let plain = !s.chars().any(unprintable)
        && yaml_serde::from_str::<Value>(&format!("[{s}]")).is_ok_and(|parsed| {
            parsed
                .as_sequence()
                .is_some_and(|seq| seq.len() == 1 && seq[0].as_str() == Some(s))
        });
    if plain {
        return s.to_string();
    }
    double_quoted(s)
}

/// `s` in YAML's double-quoted style, whatever it holds.
fn double_quoted(s: &str) -> String {
    // YAML's escapes, not Rust's: `\u{1}` reads back as something else.
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if unprintable(c) && u32::from(c) <= 0x9f => {
                let _ = write!(out, "\\x{:02x}", u32::from(c));
            }
            c if unprintable(c) => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// How a matcher mapping describes itself, if that is what this value is.
fn matcher_summary(value: &Value) -> Option<String> {
    match matcher(value)? {
        (Directive::Regex, Value::String(pattern)) => Some(format!("=~ {pattern}")),
        (Directive::Contains, Value::String(wanted)) => Some(contains_claim(wanted)),
        (Directive::Lines, Value::Sequence(lines)) => {
            let wanted: Vec<&str> = lines.iter().filter_map(|l| l.as_str()).collect();
            Some(format!("lines: {}", wanted.join(", ")))
        }
        (Directive::NotEmpty, _) => Some("not empty".to_string()),
        (Directive::SameAs, Value::String(reference)) => Some(format!("same as {reference}")),
        (Directive::Absent, _) => Some("<absent>".to_string()),
        (
            directive @ (Directive::Gt
            | Directive::Ge
            | Directive::Lt
            | Directive::Le
            | Directive::Between),
            payload,
        ) => number_claim(directive, payload),
        (Directive::Metric, claims) => Some(
            metric_claims(claims)
                .into_iter()
                .map(metric_claim)
                .collect::<Vec<_>>()
                .join(", "),
        ),
        _ => None,
    }
}

/// Read one field out of a resource, addressed the way jig's diffs print a path.
///
/// Same syntax `Mismatch::path` produces: dotted segments, a quoted segment when it contains a dot,
/// `[n]` for an array index, `[field=value]` or `[a=1,b=2]` for the one list element whose fields
/// hold those values, compared as text. `data."zoo.cfg"`, `status.ingressAddresses[0].address`,
/// `status.conditions[type=Available].message`. The quoting is required, since Kubernetes keys
/// contain dots. A selector matching no element or several is an error.
pub fn read_field<'a>(value: &'a Value, path: &str) -> Result<&'a Value, String> {
    let mut current = value;
    let mut walked = String::new();

    for step in parse_path(path)? {
        match step {
            PathStep::Key(key) => {
                if !walked.is_empty() {
                    walked.push('.');
                }
                walked.push_str(&key);
                current = current.get(&key).ok_or_else(|| {
                    // Naming the keys that *are* there turns `ZOOKEEPER_HOST` against
                    // `ZOOKEEPER_HOSTS` into an answer rather than a hunt.
                    match current.as_mapping() {
                        Some(map) => {
                            let keys: Vec<String> = map
                                .keys()
                                .filter_map(|k| k.as_str())
                                .map(str::to_string)
                                .collect();
                            format!("no '{walked}' — this level has: {}", keys.join(", "))
                        }
                        None => format!("no '{walked}' — that level is not a mapping"),
                    }
                })?;
            }
            PathStep::Index(index) => {
                let _ = write!(walked, "[{index}]");
                let seq = current
                    .as_sequence()
                    .ok_or_else(|| format!("no '{walked}' — that level is not a list"))?;
                current = seq.get(index).ok_or_else(|| {
                    format!("no '{walked}' — the list has {} element(s)", seq.len())
                })?;
            }
            PathStep::Select(pairs) => {
                let shown = crate::embedded::format_selector_fields(
                    pairs
                        .iter()
                        .map(|(field, value)| (field.as_str(), value.as_str())),
                );
                let _ = write!(walked, "[{shown}]");
                let seq = current
                    .as_sequence()
                    .ok_or_else(|| format!("no '{walked}' — that level is not a list"))?;
                let found: Vec<&Value> = seq
                    .iter()
                    .filter(|element| {
                        pairs.iter().all(|(field, value)| {
                            element.get(field).and_then(scalar_text).as_deref() == Some(value)
                        })
                    })
                    .collect();
                current = match found.as_slice() {
                    [only] => only,
                    [] => {
                        let fields: Vec<String> = pairs.iter().map(|(f, _)| f.clone()).collect();
                        return Err(format!("no '{walked}' — {}", missing_among(seq, &fields)));
                    }
                    several => {
                        return Err(format!(
                            "'{walked}' is ambiguous — {}",
                            several_matching(several)
                        ));
                    }
                };
            }
        }
    }
    Ok(current)
}

#[derive(PartialEq, Eq)]
enum PathStep {
    Key(String),
    Index(usize),
    /// `[field=value]`, or `[a=1,b=2]` as a list keyed on two fields prints.
    Select(Vec<(String, String)>),
}

fn parse_path(path: &str) -> Result<Vec<PathStep>, String> {
    let mut steps = Vec::new();
    let mut chars = path.chars().peekable();
    let mut segment = String::new();

    // Pushed on `.`, on `[`, and at the end — an empty one is only an error mid-path, since a
    // trailing index legitimately leaves nothing behind it.
    macro_rules! flush {
        () => {
            if !segment.is_empty() {
                steps.push(PathStep::Key(std::mem::take(&mut segment)));
            }
        };
    }

    while let Some(c) = chars.next() {
        match c {
            '"' => {
                // A quoted segment runs to the closing quote, dots and all.
                for c in chars.by_ref() {
                    if c == '"' {
                        break;
                    }
                    segment.push(c);
                }
                if segment.is_empty() {
                    return Err(format!("empty quoted segment in path {path:?}"));
                }
            }
            '.' => flush!(),
            '[' => {
                flush!();
                let rest: String = chars.clone().collect();
                let close = crate::embedded::closing_bracket(&rest)
                    .ok_or_else(|| format!("a '[' in path {path:?} is never closed"))?;
                steps.push(parse_bracket(&rest[..close], path)?);
                for _ in rest[..=close].chars() {
                    chars.next();
                }
            }
            c => segment.push(c),
        }
    }
    flush!();

    if steps.is_empty() {
        return Err(format!("path {path:?} is empty"));
    }
    Ok(steps)
}

/// `[n]`, or the pairs of a selector as `embedded::selector_fields` reads them.
fn parse_bracket(inside: &str, path: &str) -> Result<PathStep, String> {
    if !inside.contains('=') {
        return inside
            .parse::<usize>()
            .map(PathStep::Index)
            .map_err(|_| format!("'[{inside}]' in path {path:?} is not an index"));
    }

    match crate::embedded::selector_fields(inside) {
        Some(pairs) => Ok(PathStep::Select(pairs)),
        None => Err(format!(
            "'[{inside}]' in path {path:?} must be written [field=value]"
        )),
    }
}

/// Present, and with something in it.
///
/// Empty means: a string of only whitespace, an empty list or mapping, or `null`. A number or a
/// bool is never empty, so `0` and `false` pass.
fn match_not_empty(actual: &Value, path: &[String], mismatches: &mut Vec<Mismatch>) {
    let empty = match actual {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Sequence(seq) => seq.is_empty(),
        Value::Mapping(map) => map.is_empty(),
        _ => false,
    };

    if empty {
        mismatches.push(Mismatch {
            segments: path.to_vec(),
            expected: "not empty".to_string(),
            actual: format_value(actual),
            expected_block: None,
            actual_block: block(actual),
        });
    }
}

/// A declared value nothing was found for.
///
/// A `$jig/sameAs` shows the value it was to equal, so a missing `readyReplicas` reads as missing
/// against `3`, not against a path.
fn missing(expected: &Value, root: &Value, path: &[String]) -> Mismatch {
    let expected_text = match matcher(expected) {
        Some((Directive::SameAs, Value::String(reference))) => {
            same_as_expected(reference, root, None)
        }
        _ => format_value(expected),
    };
    Mismatch {
        segments: path.to_vec(),
        expected: expected_text,
        actual: "<missing>".to_string(),
        expected_block: block(expected),
        actual_block: None,
    }
}

/// Whether a missing value satisfies everything declared for it: a `$jig/absent`, or a mapping of
/// fields declaring nothing else. A config map that is not there has no key in it.
fn satisfied_by_absence(expected: &Value) -> bool {
    if let Some((Directive::Absent, _)) = matcher(expected) {
        return true;
    }
    match expected.as_mapping() {
        Some(map) if !is_matcher(expected) && embedded_format(expected).is_none() => {
            let declared: Vec<&Value> = map
                .iter()
                .filter(|(key, _)| key.as_str() != Some(EXACT_KEY))
                .map(|(_, value)| value)
                .collect();
            !declared.is_empty() && declared.into_iter().all(satisfied_by_absence)
        }
        _ => false,
    }
}

/// The live value equals the one at `reference` in the same object, and both are there.
fn match_same_as(
    reference: &str,
    root: &Value,
    actual: &Value,
    path: &[String],
    mismatches: &mut Vec<Mismatch>,
) {
    if read_field(root, reference).is_ok_and(|wanted| wanted == actual) {
        return;
    }
    let actual_text = match read_field(root, reference) {
        Ok(wanted) if std::mem::discriminant(wanted) != std::mem::discriminant(actual) => {
            typed(actual)
        }
        _ => format_value(actual),
    };
    mismatches.push(Mismatch {
        segments: path.to_vec(),
        expected: same_as_expected(reference, root, Some(actual)),
        actual: actual_text,
        expected_block: None,
        actual_block: block(actual),
    });
}

/// What a `$jig/sameAs` wanted, as a diff shows it: the value at the path, then the path.
///
/// Quoted the way YAML would when its type differs from `actual`'s, so `3` against `"3"` shows.
fn same_as_expected(reference: &str, root: &Value, actual: Option<&Value>) -> String {
    match read_field(root, reference) {
        Ok(wanted) => {
            let shown = match actual {
                Some(actual)
                    if std::mem::discriminant(wanted) != std::mem::discriminant(actual) =>
                {
                    typed(wanted)
                }
                _ => format_value(wanted),
            };
            format!("{shown}   ({reference})")
        }
        Err(error) => format!("<missing>   ({reference}: {error})"),
    }
}

/// Whether `path` names the field at `segments`, the place a `$jig/sameAs` is written, so the
/// matcher would compare a field with itself.
///
/// Compared after parsing both, so quoting and `[field=value]` spelling do not matter.
pub fn names_field(segments: &[String], path: &str) -> bool {
    let location = display_segments(segments).join(".");
    match (parse_path(&location), parse_path(path)) {
        (Ok(location), Ok(path)) => location == path,
        _ => false,
    }
}

/// Checks a path the way [`read_field`] reads it, without an object to read from.
pub fn validate_field_path(path: &str) -> Result<(), String> {
    parse_path(path).map(|_| ())
}
