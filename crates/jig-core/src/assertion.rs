//! Matching a declared subset of an object against the live one, and rendering what differs.
//!
//! Subset by default, because `metadata` carries a uid and a resourceVersion nobody wants to
//! declare. `$jig/exact` opts one mapping into "these are all the keys", and the matchers stand in
//! for a value that is only knowable at run time.
use std::fmt::Write;

use serde_yaml::Value;

const ASSERTION_LABEL_KEY: &str = "jig.stackable.tech/assertion";

/// `$jig/exact: true` inside a mapping makes that mapping an exact match: keys the live object
/// carries but the assertion does not declare become mismatches.
///
/// It lives in the document rather than in a label because it is a per-subtree matching rule, not
/// a fact about the document. Writing it inside the mapping it governs also means there is no path
/// syntax to invent, and no separator to pack several paths into.
///
/// Scoped to the mapping it appears in and deliberately not inherited: `metadata` carries a uid and
/// a resourceVersion nobody wants to declare, so an exactness that spread downwards would be
/// unusable on any real resource.
pub const EXACT_KEY: &str = "$jig/exact";

/// `$jig/regex: '<pattern>'`, written as a mapping's only key, stands in for the value itself:
/// `ZOOKEEPER_CHROOT: {$jig/regex: '^/znode-[0-9a-f-]+$'}`. It is for values only knowable at run
/// time, which `$jig/exact` turns from "omit the key" into a problem — under exact matching an
/// undeclared key is a mismatch.
///
/// The pattern must match the value **whole** (see `compile_pattern`).
pub const REGEX_KEY: &str = "$jig/regex";

/// `$jig/lines: [...]`, written as a mapping's only key, asserts that each entry appears as a
/// complete line of the value. For a generated config file where a handful of lines are the claim
/// and the rest moves with the product.
///
/// Every use of this before it existed was a regex — `(?s).*\n-Xmx3276m\n(.*\n)?-Xmx...` — and
/// those went wrong twice on the first attempt, once at the cost of a five-minute cluster run,
/// because the escaping and the newline handling are fiddly in exactly the way a list of strings is
/// not. `$jig/exact` is not the alternative: `jvm.config` and `config.properties` carry a
/// generated shared secret and a dozen keys that change every release.
///
/// Order-independent on purpose. The lines being adjacent, or in the order declared, is not part of
/// the claim, and a matcher that quietly required it is the trap the regex version fell into.
pub const LINES_KEY: &str = "$jig/lines";

/// `$jig/notEmpty: true`, written as a mapping's only key, asserts the field is there and has
/// something in it, without saying what.
///
/// For a value the product generates and changes every release, where the claim is that it was
/// generated at all: a 174-line `vector.yaml` is not worth asserting line by line, and omitting the
/// key is not available under `$jig/exact`, which makes an undeclared key a mismatch.
///
/// A string counts as empty when it is whitespace, not only when it is `""` — a config file of
/// three newlines is not content. That is deliberately stricter than the `{$jig/regex: '(?s).+'}`
/// this replaces, which passes on a single newline.
pub const NOT_EMPTY_KEY: &str = "$jig/notEmpty";

/// `$jig/fromFile: <path>`, written as a mapping's only key, stands in for the value: the contents
/// of that file, relative to the case directory.
///
/// For a fixture too big or too awkward to inline — a ConfigMap of deliberately-malformed log
/// events, say, which wants to stay lintable as the thing it is. The alternative was
/// `kubectl create configmap --from-file`, which put a shell line in an otherwise declarative file
/// and resolved its path against jig's working directory rather than the case's.
///
/// Resolved *after* the document is parsed, so the contents become a string node. Splicing the
/// file into the YAML source instead would have to get block-scalar indentation right for
/// multi-line XML and quoting right for JSON, and getting either wrong yields a value that is
/// subtly not the fixture.
pub const FROM_FILE_KEY: &str = "$jig/fromFile";

/// `$jig/xml: {...}`, written as a mapping's only key, parses the value as XML and matches the
/// declared structure against the result.
///
/// A generated config file is text to Kubernetes and a document to the product reading it, and the
/// difference is not cosmetic: the claim "the property named `common-var` has the value
/// `group-value`" is about a *pairing*, which no matcher over the text can express. `$jig/lines`
/// passes on Hive's `hive-site.xml` with the two values swapped, because both lines still occur —
/// under different properties. That is the mistake the assertion exists to catch.
///
/// Attributes are `@name` keys, an element's own text is the value or `#text`, and a repeated
/// element is a sequence. Since a single occurrence is not a sequence and a repeated one is, an
/// element is picked with a selector — `property[@name=Directory]` — rather than by writing the
/// sequence out, which keeps the assertion the same whether the document has one or four.
pub const XML_KEY: &str = "$jig/xml";

/// `$jig/yaml: {...}`, as `$jig/xml` but for a YAML value — `vector.yaml`, asserted as
/// `$jig/notEmpty` in both `logging` cases because there was nothing better to say.
///
/// Selectors are XML-only: `[` cannot appear in an XML element name, which is what makes
/// `property[@name=x]` unambiguous, while a YAML key may contain it literally. Sequences here match
/// by position, which is what a list of Vector inputs wants.
pub const YAML_KEY: &str = "$jig/yaml";

/// `$jig/json: {...}`, as `$jig/yaml`. Scalars keep their type, so a port is `8443` and not `"8443"`.
pub const JSON_KEY: &str = "$jig/json";

/// Which kind of document a directive belongs in.
///
/// An assertion directive in a document that will be applied is the destructive case — it reaches
/// the API server — and one in the wrong direction polls to the deadline before reporting a key no
/// live resource has. Neither is a failure anyone can read backwards to a typo, so the parser
/// rejects both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectiveScope {
    /// Only in a document labelled as an assertion.
    Assertion,
    /// Only in a document that will be applied to the cluster.
    Applied,
}

/// Every `$jig/` directive there is, and where it belongs.
///
/// One list, so the parser's "unknown directive" message and the check that each one is documented
/// cannot disagree with each other or with reality. Adding a directive without adding it here makes
/// the parser reject it, so this cannot be forgotten the way a doc section can.
pub const KNOWN_DIRECTIVES: &[(&str, DirectiveScope)] = &[
    (EXACT_KEY, DirectiveScope::Assertion),
    (REGEX_KEY, DirectiveScope::Assertion),
    (LINES_KEY, DirectiveScope::Assertion),
    (NOT_EMPTY_KEY, DirectiveScope::Assertion),
    (XML_KEY, DirectiveScope::Assertion),
    (YAML_KEY, DirectiveScope::Assertion),
    (JSON_KEY, DirectiveScope::Assertion),
    (FROM_FILE_KEY, DirectiveScope::Applied),
];

/// The format a parse directive names, if this expected value is one.
///
/// A matcher is a mapping whose only key is the directive, as with every other one.
pub fn embedded_format(expected: &Value) -> Option<(crate::embedded::Format, &Value)> {
    let map = expected.as_mapping().filter(|map| map.len() == 1)?;
    for (key, format) in [
        (XML_KEY, crate::embedded::Format::Xml),
        (YAML_KEY, crate::embedded::Format::Yaml),
        (JSON_KEY, crate::embedded::Format::Json),
    ] {
        if let Some(declared) = map.get(key) {
            return Some((format, declared));
        }
    }
    None
}

/// Whether this value is a matcher standing in for a scalar, rather than a mapping of fields.
///
/// Needed where a mapping on the right of a selector means "these child elements" but a matcher
/// means "this element's text".
pub fn is_matcher(value: &Value) -> bool {
    let Some(map) = value.as_mapping() else {
        return false;
    };
    map.len() == 1
        && map
            .keys()
            .filter_map(|key| key.as_str())
            .any(|key| key == REGEX_KEY || key == LINES_KEY || key == NOT_EMPTY_KEY)
}

/// Compile an assertion pattern. Anchored on both ends, so the pattern has to describe the entire
/// value rather than appear somewhere inside it.
///
/// A searching regex is how an assertion under-constrains without looking like it does, and this
/// suite already has one of those: upstream's ZooKeeper health check asserts the string
/// `quorum_size` is *present* in the metrics body and never reads the value, so three servers that
/// never formed a quorum pass it. `$jig/regex: 'leader'` matching `standalone-leader-ish` would be
/// the same bug with better syntax. Anchors in the pattern stay harmless.
///
/// Used by both the matcher and the parse-time guard, so a pattern cannot validate under one
/// anchoring and match under another.
pub fn compile_pattern(pattern: &str) -> Result<regex::Regex, regex::Error> {
    regex::Regex::new(&format!("^(?:{pattern})$"))
}

/// The pattern of a `$jig/regex` matcher, if that is what this expected value is.
///
/// A matcher is a mapping whose *only* key is the directive; siblings are rejected at parse time.
/// Anything else falls through to ordinary comparison, which reports a mismatch rather than passing.
fn regex_pattern(expected: &Value) -> Option<&str> {
    expected
        .as_mapping()
        .filter(|map| map.len() == 1)
        .and_then(|map| map.get(REGEX_KEY))
        .and_then(|pattern| pattern.as_str())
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
}

impl Mismatch {
    /// The path as one string, quoting any segment containing a dot so `data."zoo.cfg"` cannot be
    /// misread as two levels.
    ///
    /// A `[key=value]` segment joins without a separator, so the path reads `property[name=x]` —
    /// which is both how an element selector is written in an assertion and how an index reads
    /// everywhere else.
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
/// The diff prints one segment per line, and a selector on a line of its own reads as a level of
/// nesting that does not exist. Folded, the line says `property[name=common-var]` — the same text the
/// assertion used to select it.
/// Quoting happens per raw segment, before folding: the element name and the selector are judged
/// separately, so a dotted value inside the brackets does not drag quotes around the whole thing.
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

/// Which fields identify the elements of a list, keyed by document path with array indices removed —
/// `spec.template.spec.containers.env` rather than `spec.template.spec.containers[0].env`.
///
/// Read from the Kubernetes schema by the caller (`x-kubernetes-list-map-keys`) rather than guessed
/// here, because guessing is wrong for half the lists that matter: `ports` is identified by
/// `containerPort` *and* `protocol` together, and `volumeMounts` by `mountPath`, not by the `name`
/// they also carry. A list with no entry here keeps positional matching, which is both today's
/// behaviour and the right one for lists the schema calls `atomic` — `command` and `args`, where
/// position *is* the meaning.
pub type ListKeys = std::collections::HashMap<String, Vec<String>>;

/// Compare expected fields against actual. Extra fields in actual are ignored.
/// Returns Ok(()) if all expected fields match, or Err(FieldDiff) with mismatches.
pub fn match_fields(expected: &Value, actual: &Value) -> Result<(), FieldDiff> {
    match_fields_with_keys(expected, actual, &ListKeys::new())
}

/// As `match_fields`, but lists named in `keys` are matched by those fields instead of by position.
///
/// The reason this exists: the operator emits `MYID_OFFSET` into the same env array a test wants to
/// assert on, so the interesting element is never at a fixed index and a positional assertion breaks
/// whenever the operator reorders.
pub fn match_fields_with_keys(
    expected: &Value,
    actual: &Value,
    keys: &ListKeys,
) -> Result<(), FieldDiff> {
    let cleaned = strip_assertion_labels(expected);
    let actual = strip_jig_metadata(actual);
    let mut mismatches = Vec::new();
    compare_values(&cleaned, &actual, &mut Vec::new(), &mut mismatches, keys);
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

/// Remove jig's own labels and annotations from a live object before matching.
///
/// jig stamps what it applies with the run, combination and task that produced it. Those are
/// provenance, not part of what the object *is*, so an assertion must not see them — under
/// `$jig/exact` on `metadata.labels` every one of them would be an undeclared key and the assertion
/// would fail on jig's own bookkeeping. Stripping here rather than documenting the hazard makes it
/// impossible rather than merely known.
fn strip_jig_metadata(value: &Value) -> Value {
    let Some(metadata) = value.get("metadata") else {
        return value.clone();
    };
    let has_ours = ["labels", "annotations"].iter().any(|field| {
        metadata
            .get(field)
            .and_then(|m| m.as_mapping())
            .is_some_and(|map| {
                map.keys().filter_map(|k| k.as_str()).any(|k| {
                    k.starts_with(crate::stamp::PREFIX) || k == crate::stamp::MANAGED_BY_KEY
                })
            })
    });
    // Cloning a live object is not free and most of them carry nothing of ours — a namespaced object
    // asserted before any stamping, or any object in a test that predates this.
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
                map.retain(|k, _| {
                    k.as_str().is_none_or(|k| {
                        !k.starts_with(crate::stamp::PREFIX) && k != crate::stamp::MANAGED_BY_KEY
                    })
                });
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

/// Remove the jig assertion label from metadata.labels, and remove
/// the labels key entirely if it becomes empty.
fn strip_assertion_labels(value: &Value) -> Value {
    let mut value = value.clone();
    if let Some(metadata) = value.get_mut("metadata") {
        let emptied = match metadata.get_mut("labels") {
            Some(Value::Mapping(map)) => {
                map.remove(ASSERTION_LABEL_KEY);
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
/// The summary and the diff answer different questions. The diff shows every field; this says why
/// the task failed, and it is the line that reaches the one-per-task list in the failure report and
/// the `FAILED:` line in a plain run. Both used to read `<Kind>/<name> never matched`, which
/// repeated the heading of the diff directly beneath it and said nothing the diff did not.
pub fn summarise_diff(kind: &str, name: &str, diff: &FieldDiff) -> String {
    match diff.mismatches.as_slice() {
        [only] => format!("{kind}/{name}: {}", describe(only)),
        // Every mismatch says what it is, rather than the fields being named and the claims left
        // to the diff. jig knows more than "these did not match": a matcher carries its claim, so
        // `is <empty>, expected not empty` is available and is the whole point of reading this.
        // Indented under the heading, the same shape a file with several failed assertions uses.
        many => {
            let listed = MAX_LISTED.min(many.len());
            let mut lines: Vec<String> = many[..listed].iter().map(describe).collect();
            if many.len() > listed {
                lines.push(format!("and {} more", many.len() - listed));
            }
            format!(
                "{kind}/{name}: {} fields do not match:\n    {}",
                many.len(),
                lines.join("\n    ")
            )
        }
    }
}

/// One mismatch as a sentence: what the field is, and what it was declared to be.
fn describe(mismatch: &Mismatch) -> String {
    let actual = short_value(&mismatch.actual);
    let expected = short_value(&mismatch.expected);

    // Two long values differing past the fortieth character clip to the same text, and a summary
    // reading `is listen.port=8080…, expected listen.port=8080…` claims a difference while showing
    // none. The diff below is where that difference is legible; say so rather than quoting.
    if actual == expected {
        return format!(
            "{} differs further in than this line shows",
            mismatch.path()
        );
    }

    format!("{} is {actual}, expected {expected}", mismatch.path())
}

/// How many field names a summary lists before it starts counting instead.
const MAX_LISTED: usize = 6;

/// One bounded line, for a summary. The whole value is in the diff directly below.
///
/// Without this a mismatch on a generated config put the entire file on the line that is supposed
/// to be its one-line summary — `jvm.config` and `vector.yaml` are the values most likely to
/// mismatch and the least suitable for quoting.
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
/// round from `diff -u` and so gets said rather than assumed. A `$jig/regex` line makes it worse by
/// putting a literal `+` inside the value (`+   version: =~ 3\.9\.[0-9]+`), and the legend travels
/// with the diff because the diff is shown in two places — inline as it happens, and again in the
/// failure report.
const DIFF_LEGEND: &str = "(- actual, + expected)";

pub fn render_diff(kind: &str, name: &str, diff: &FieldDiff) -> String {
    let mut output = format!("Assertion failed: {kind}/{name}  {DIFF_LEGEND}\n\n");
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
            } else if m.actual.contains('\n') || m.expected.contains('\n') {
                // Whole-file values. Printing both in full buries the one changed line, which is
                // exactly what exact matching exists to catch, so show only what differs.
                let _ = writeln!(output, "{indent}{segment}:");
                let inner = "  ".repeat(i + 2);
                write_lines(
                    &mut output,
                    &inner,
                    '-',
                    &lines_only_in(&m.actual, &m.expected),
                );
                write_lines(
                    &mut output,
                    &inner,
                    '+',
                    &lines_only_in(&m.expected, &m.actual),
                );
            } else {
                let _ = writeln!(output, "{indent}-   {segment}: {}", m.actual);
                let _ = writeln!(output, "{indent}+   {segment}: {}", m.expected);
            }
        }

        previous = segments;
    }
    output
}

fn write_lines(output: &mut String, indent: &str, marker: char, lines: &[&str]) {
    for line in lines.iter().take(MAX_DIFF_LINES) {
        let _ = writeln!(output, "{indent}{marker}   {line}");
    }
    if let Some(elided) = lines.len().checked_sub(MAX_DIFF_LINES).filter(|n| *n > 0) {
        let _ = writeln!(output, "{indent}{marker}   ... {elided} more line(s)");
    }
}

/// Lines occurring in `a` more often than in `b`, in their original order.
///
/// A multiset difference rather than a positional one. These values are generated config files
/// with stable ordering, where the realistic change is a line added, removed or edited — and a
/// positional comparison would report every line after an insertion as changed. The TLS
/// combinations of `zoo.cfg` insert lines exactly like that.
fn lines_only_in<'a>(a: &'a str, b: &str) -> Vec<&'a str> {
    let mut available: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for line in b.lines() {
        *available.entry(line).or_default() += 1;
    }

    a.lines()
        .filter(|line| match available.get_mut(line) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

fn compare_values(
    expected: &Value,
    actual: &Value,
    path: &mut Vec<String>,
    mismatches: &mut Vec<Mismatch>,
    keys: &ListKeys,
) {
    // Before the mapping arm: a matcher looks like a one-key mapping but stands for a scalar.
    if let Some(pattern) = regex_pattern(expected) {
        match_regex(pattern, actual, path, mismatches);
        return;
    }
    if let Some(wanted) = expected_lines(expected) {
        match_lines(&wanted, actual, path, mismatches);
        return;
    }
    if is_not_empty_matcher(expected) {
        match_not_empty(actual, path, mismatches);
        return;
    }
    if let Some((format, declared)) = embedded_format(expected) {
        match_embedded(format, declared, actual, path, mismatches, keys);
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
        compare_values(expected, &single, path, mismatches, keys);
        return;
    }

    match (expected, actual) {
        (Value::Mapping(exp_map), Value::Mapping(act_map)) => {
            let exact = exp_map
                .get(EXACT_KEY)
                .and_then(serde_yaml::Value::as_bool)
                .unwrap_or(false);

            for (key, exp_val) in exp_map {
                if key.as_str() == Some(EXACT_KEY) {
                    continue;
                }

                path.push(key_name(key));

                match act_map.get(key) {
                    Some(act_val) => compare_values(exp_val, act_val, path, mismatches, keys),
                    None => mismatches.push(Mismatch {
                        segments: path.clone(),
                        expected: format_value(exp_val),
                        actual: "<missing>".to_string(),
                    }),
                }

                path.pop();
            }

            if exact {
                for (key, act_val) in act_map {
                    if exp_map.contains_key(key) {
                        continue;
                    }

                    path.push(key_name(key));
                    mismatches.push(Mismatch {
                        segments: path.clone(),
                        expected: "<absent>".to_string(),
                        actual: format_value(act_val),
                    });
                    path.pop();
                }
            }
        }
        (Value::Sequence(exp_seq), Value::Sequence(act_seq)) => {
            // Keying only applies if every declared element carries the key fields. `ownerReferences`
            // is keyed by `uid` and every assertion in the suite omits it deliberately — the uid is
            // random per install — so without this the element can never be found and the assertion
            // polls to its deadline instead of matching. Falling back to positional is both the old
            // behaviour and the only thing that can be right when the assertion has not said which
            // element it means.
            let usable = keys.get(&schema_path(path)).filter(|key_fields| {
                exp_seq
                    .iter()
                    .all(|item| key_of(item, key_fields).is_some())
            });

            match usable {
                // Identified by field: find each declared element wherever it is, and label it by
                // its key so a diff reads `env[name=COMMON_VAR]` rather than an index that means
                // nothing to the person reading it.
                Some(key_fields) => {
                    for exp_item in exp_seq {
                        let wanted = key_of(exp_item, key_fields)
                            .expect("every element must carry the key fields, as filtered above");
                        path.push(format!(
                            "[{}]",
                            key_fields
                                .iter()
                                .zip(&wanted)
                                .map(|(field, value)| format!("{field}={}", format_value(value)))
                                .collect::<Vec<_>>()
                                .join(",")
                        ));

                        let found = act_seq
                            .iter()
                            .find(|a| key_of(a, key_fields).as_ref() == Some(&wanted));

                        match found {
                            Some(act_item) => {
                                compare_values(exp_item, act_item, path, mismatches, keys);
                            }
                            None => mismatches.push(Mismatch {
                                segments: path.clone(),
                                expected: format_value(exp_item),
                                actual: "<missing>".to_string(),
                            }),
                        }

                        path.pop();
                    }
                }
                None => {
                    for (i, exp_item) in exp_seq.iter().enumerate() {
                        path.push(format!("[{i}]"));

                        match act_seq.get(i) {
                            Some(act_item) => {
                                compare_values(exp_item, act_item, path, mismatches, keys);
                            }
                            None => mismatches.push(Mismatch {
                                segments: path.clone(),
                                expected: format_value(exp_item),
                                actual: "<missing>".to_string(),
                            }),
                        }

                        path.pop();
                    }
                }
            }
        }
        _ => {
            if expected != actual {
                mismatches.push(Mismatch {
                    segments: path.clone(),
                    expected: format_value(expected),
                    actual: format_value(actual),
                });
            }
        }
    }
}

/// Match a live value against a pattern.
///
/// Only scalars have text to match, so a mapping or sequence is a mismatch rather than a pass — as
/// is a pattern that does not compile, which the parse-time guard normally catches first. Both err
/// towards failing, since a false pass is the one outcome an assertion must never produce.
/// Parse the live value as `format`, then match the declared structure against the result.
///
/// The comparison itself is the ordinary one: selectors are rewritten into the keyed sequences the
/// matcher already walks, so subset matching, `$jig/exact`, nested matchers and the diff labelling
/// all work inside a parsed document without a second implementation.
fn match_embedded(
    format: crate::embedded::Format,
    declared: &Value,
    actual: &Value,
    path: &mut Vec<String>,
    mismatches: &mut Vec<Mismatch>,
    keys: &ListKeys,
) {
    let Value::String(text) = actual else {
        mismatches.push(Mismatch {
            segments: path.clone(),
            expected: format.describe().to_string(),
            actual: format_value(actual),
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
            });
            return;
        }
    };

    compare_values(&declared, &parsed, path, mismatches, &keys);
}

/// The wanted lines of a `$jig/lines` matcher, if that is what this expected value is.
fn expected_lines(expected: &Value) -> Option<Vec<String>> {
    expected
        .as_mapping()
        .filter(|map| map.len() == 1)
        .and_then(|map| map.get(LINES_KEY))
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .map(|line| line.as_str().unwrap_or_default().to_string())
                .collect()
        })
}

fn match_lines(wanted: &[String], actual: &Value, path: &[String], mismatches: &mut Vec<Mismatch>) {
    let Value::String(text) = actual else {
        mismatches.push(Mismatch {
            segments: path.to_vec(),
            expected: format!("lines: {}", wanted.join(", ")),
            actual: format_value(actual),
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
        });
    }
}

/// The line in the file most like `wanted`, if any is like it at all.
///
/// Measured as how much of the start and the end the two share. A prefix alone is not enough: it
/// finds `key=wrong-value`, which is the common case, and misses `-Xms3276m` against `-Xmx3276m`,
/// where the difference is one character in the middle and the reader needs to see it most.
fn nearest_line<'a>(wanted: &str, present: &[&'a str]) -> Option<&'a str> {
    present
        .iter()
        .map(|line| (shared_ends(wanted, line), *line))
        .filter(|(shared, _)| *shared * 2 >= wanted.chars().count())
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
        });
    }
}

fn key_name(key: &Value) -> String {
    key.as_str()
        .map_or_else(|| format!("{key:?}"), std::string::ToString::to_string)
}

fn format_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "<null>".to_string(),
        // A matcher reaches here when the key it stands for is *missing*, so the value is never
        // matched and the mapping is reported whole. Worded the way the matcher words its own
        // mismatch, so the two failures read alike; the Debug spelling of the mapping —
        // `Mapping {"$jig/notEmpty": Bool(true)}` — is the internal representation, not the claim.
        other => match matcher_summary(other) {
            Some(summary) => summary,
            None => format!("{other:?}"),
        },
    }
}

/// How a matcher mapping describes itself, if that is what this value is.
fn matcher_summary(value: &Value) -> Option<String> {
    let map = value.as_mapping().filter(|map| map.len() == 1)?;

    if let Some(pattern) = map.get(REGEX_KEY).and_then(|v| v.as_str()) {
        return Some(format!("=~ {pattern}"));
    }
    if let Some(lines) = map.get(LINES_KEY).and_then(|v| v.as_sequence()) {
        let wanted: Vec<&str> = lines.iter().filter_map(|l| l.as_str()).collect();
        return Some(format!("lines: {}", wanted.join(", ")));
    }
    if map.contains_key(NOT_EMPTY_KEY) {
        return Some("not empty".to_string());
    }

    None
}

/// Read one field out of a resource, addressed the way jig's diffs print a path.
///
/// The syntax is deliberately the same one `Mismatch::path` produces: dotted segments, a quoted
/// segment when it contains a dot, `[n]` for an array index. So a path copied out of a failure can
/// be pasted into a `vars:` binding — `data."zoo.cfg"`, `status.ingressAddresses[0].address`.
///
/// The quoting is not decoration. Kubernetes keys contain dots (`zoo.cfg`, `logback.xml`), which is
/// why paths are a `Vec<String>` everywhere else in this file rather than a joined string.
pub fn read_field<'a>(value: &'a Value, path: &str) -> Result<&'a Value, String> {
    let mut current = value;
    let mut walked = String::new();

    for step in parse_path(path)? {
        if !walked.is_empty() {
            walked.push('.');
        }
        match step {
            PathStep::Key(key) => {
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
        }
    }
    Ok(current)
}

enum PathStep {
    Key(String),
    Index(usize),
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
                let mut digits = String::new();
                for c in chars.by_ref() {
                    if c == ']' {
                        break;
                    }
                    digits.push(c);
                }
                let index = digits
                    .parse::<usize>()
                    .map_err(|_| format!("'[{digits}]' in path {path:?} is not an index"))?;
                steps.push(PathStep::Index(index));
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

/// Whether this expected value is a `$jig/notEmpty` matcher.
///
/// The payload is required to be `true` at parse time, so its value is not consulted here.
fn is_not_empty_matcher(expected: &Value) -> bool {
    expected
        .as_mapping()
        .filter(|map| map.len() == 1)
        .is_some_and(|map| map.contains_key(NOT_EMPTY_KEY))
}

/// Present, and with something in it.
///
/// What "empty" means per kind, and why each is not just an omission:
///
/// - a string of only whitespace, so a generated config of three newlines fails rather than passing
///   the way `{$jig/regex: '(?s).+'}` did
/// - an empty list or mapping, where the claim is that the product populated it
/// - `null`, which is a key present with nothing behind it
///
/// A number or a bool is never empty. `0` and `false` are values, and a matcher that called them
/// empty would be a threshold wearing the wrong name — see the task for why that is deliberately
/// a different matcher.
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
        });
    }
}
