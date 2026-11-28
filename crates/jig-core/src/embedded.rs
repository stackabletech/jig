//! Parsing a ConfigMap value that is itself a document, so an assertion can be written against its
//! structure rather than its serialisation.
//!
//! Matching such a value as text cannot express a pairing: "the property named `common-var` has the
//! value `group-value`" is a claim about two fields, and the same lines appear under other
//! properties.

use anyhow::{Context, Result, bail};
use quick_xml::events::Event as XmlEvent;
use yaml_serde::{Mapping, Value};

/// The prefix marking an XML attribute in a parsed tree: `<property name="x">` becomes `@name: x`.
///
/// Shared with the assertion side, which needs it to tell an attribute selector from an element one.
pub const ATTRIBUTE_PREFIX: &str = "@";

/// Where an element's own text goes when it also carries attributes or child elements.
///
/// An element with nothing but text is the string itself: `<id>local-provider</id>` is
/// `id: local-provider`, not `id: {#text: local-provider}`.
pub const TEXT_KEY: &str = "#text";

/// A format jig can parse out of a string value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Xml,
    Yaml,
    Json,
}

impl Format {
    /// Whether a keyed selector (`property[@name=x]`) may appear in an assertion against this
    /// format.
    ///
    /// XML only: `[` cannot occur in an XML element name, but a JSON or YAML key may contain it.
    pub fn allows_selectors(self) -> bool {
        self == Self::Xml
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Xml => "XML",
            Self::Yaml => "YAML",
            Self::Json => "JSON",
        }
    }

    /// What the value was expected to be, for a diff. Carries its own article, since "a XML" reads
    /// as a typo.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Xml => "an XML document",
            Self::Yaml => "a YAML document",
            Self::Json => "a JSON document",
        }
    }
}

/// Parse `text` as `format`.
///
/// The error names the format and the position, rather than reporting a missing field inside a tree
/// that was never built.
pub fn parse(format: Format, text: &str) -> Result<Value> {
    match format {
        Format::Xml => parse_xml(text),
        Format::Yaml => yaml_serde::from_str(text).context("not valid YAML"),
        Format::Json => {
            let json: serde_json::Value = serde_json::from_str(text).context("not valid JSON")?;
            yaml_serde::to_value(json).context("parsed JSON could not be represented")
        }
    }
}

/// One selected element: `property[@name=Directory]` picks the `property` whose `@name` is
/// `Directory`, and `ports[containerPort=8080,protocol=TCP]` the port holding both.
#[derive(Debug, PartialEq, Eq)]
pub struct Selector<'a> {
    pub element: &'a str,
    /// Never empty, in the order written, values unquoted.
    pub fields: Vec<(String, String)>,
}

impl Selector<'_> {
    pub fn field_names(&self) -> Vec<String> {
        self.fields.iter().map(|(field, _)| field.clone()).collect()
    }
}

/// Read a mapping key as a selector, or `None` if it is an ordinary key.
///
/// A key containing `[` but not shaped like a selector is an error: `[` is illegal in an XML
/// element name, so it can only be a mistyped selector.
pub fn parse_selector(key: &str) -> Result<Option<Selector<'_>>> {
    let Some(open) = key.find('[') else {
        return Ok(None);
    };

    let rest = &key[open + 1..];
    let close = closing_bracket(rest)
        .filter(|close| close + 1 == rest.len())
        .with_context(|| format!("selector '{key}' must end with its closing ']'"))?;
    let fields = selector_fields(&rest[..close])
        .with_context(|| format!("selector '{key}' must be written [field=value]"))?;
    let element = &key[..open];

    if element.is_empty() {
        bail!("selector '{key}' must name an element and a field, as element[field=value]");
    }

    Ok(Some(Selector { element, fields }))
}

/// The position of the `]` closing a bracket that opened just before `rest`: the first one outside
/// a double-quoted value.
pub(crate) fn closing_bracket(rest: &str) -> Option<usize> {
    let mut quoted = false;
    let mut escaped = false;
    for (index, c) in rest.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ']' if !quoted => return Some(index),
            _ => {}
        }
    }
    None
}

/// The `field=value` pairs between a selector's brackets, or `None` when they are not shaped so.
///
/// A value in double quotes is taken whole, with `\"` and `\\` standing for `"` and `\`. Unquoted, a
/// comma separates pairs only when every comma-separated part is a pair, which is how a diff
/// prints an element of a list keyed on two fields; otherwise the comma belongs to the value.
pub(crate) fn selector_fields(inside: &str) -> Option<Vec<(String, String)>> {
    split_pairs(inside).or_else(|| {
        let (field, value) = inside.split_once('=')?;
        (!field.is_empty()).then(|| vec![(field.to_string(), value.to_string())])
    })
}

fn split_pairs(inside: &str) -> Option<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    let mut rest = inside;
    loop {
        let (field, after) = rest.split_once('=')?;
        if field.is_empty() {
            return None;
        }
        let (value, after) = if let Some(quoted) = after.strip_prefix('"') {
            let (value, used) = unquote(quoted)?;
            (value, &quoted[used..])
        } else {
            let end = after.find(',').unwrap_or(after.len());
            (after[..end].to_string(), &after[end..])
        };
        pairs.push((field.to_string(), value));
        if after.is_empty() {
            return Some(pairs);
        }
        rest = after.strip_prefix(',')?;
    }
}

/// The text up to the closing quote, and how many bytes that took including the quote.
fn unquote(quoted: &str) -> Option<(String, usize)> {
    let mut value = String::new();
    let mut escaped = false;
    for (index, c) in quoted.char_indices() {
        match c {
            _ if escaped => {
                value.push(c);
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => return Some((value, index + 1)),
            c => value.push(c),
        }
    }
    None
}

/// `field=value` pairs as a selector writes them, quoting a value that would not read back
/// otherwise.
pub(crate) fn format_selector_fields<'a>(
    pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> String {
    pairs
        .into_iter()
        .map(|(field, value)| {
            if value.contains([',', ']', '"']) {
                let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
                format!("{field}=\"{escaped}\"")
            } else {
                format!("{field}={value}")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Rewrite selector keys into the keyed sequences the matcher already walks, collecting the key
/// fields as it goes.
///
/// `property[@name=Directory]: /stackable/data/state` becomes
/// `property: [{"@name": Directory, "#text": /stackable/data/state}]`, plus a `ListKeys` entry
/// saying `property` is identified by `@name`.
///
/// `prefix` must be the schema path of the value being desugared, since `ListKeys` is keyed by
/// full path.
pub fn desugar(
    expected: &Value,
    prefix: &str,
    keys: &mut crate::assertion::ListKeys,
) -> Result<Value> {
    match expected {
        Value::Mapping(map) => {
            let mut out = Mapping::new();
            // Element name, its key fields, and the elements selected from it — in the order the
            // assertion declared them, so a diff reads in the order it was written.
            let mut selected: Vec<(String, Vec<String>, Vec<Value>)> = Vec::new();

            for (key, value) in map {
                let Some(name) = key.as_str() else {
                    out.insert(key.clone(), value.clone());
                    continue;
                };

                match parse_selector(name)? {
                    None => {
                        out.insert(key.clone(), desugar(value, &child(prefix, name), keys)?);
                    }
                    Some(selector) => {
                        let path = child(prefix, selector.element);
                        let element = selected_element(&selector, value, &path, keys)?;

                        match selected
                            .iter_mut()
                            .find(|(element, _, _)| element == selector.element)
                        {
                            Some((_, fields, elements)) => {
                                if *fields != selector.field_names() {
                                    bail!(
                                        "selectors on '{}' use both '{}' and '{}' — every element \
                                         is identified by the same fields",
                                        selector.element,
                                        fields.join(","),
                                        selector.field_names().join(",")
                                    );
                                }
                                elements.push(element);
                            }
                            None => selected.push((
                                selector.element.to_string(),
                                selector.field_names(),
                                vec![element],
                            )),
                        }
                    }
                }
            }

            for (element, fields, elements) in selected {
                if out.contains_key(Value::String(element.clone())) {
                    bail!(
                        "'{element}' is declared both plainly and with a selector — the selector \
                         already says which one is meant"
                    );
                }
                keys.insert(child(prefix, &element), fields);
                out.insert(Value::String(element), Value::Sequence(elements));
            }

            Ok(Value::Mapping(out))
        }
        // Indices are not part of a schema path, so a sequence keeps its parent's prefix.
        Value::Sequence(items) => items
            .iter()
            .map(|item| desugar(item, prefix, keys))
            .collect::<Result<Vec<_>>>()
            .map(Value::Sequence),
        scalar => Ok(scalar.clone()),
    }
}

/// The element a selector stands for: its key field, plus whatever the assertion said about it.
///
/// A mapping on the right declares child elements and attributes. Anything else, including a
/// matcher, is a claim about the element's own text.
fn selected_element(
    selector: &Selector<'_>,
    declared: &Value,
    path: &str,
    keys: &mut crate::assertion::ListKeys,
) -> Result<Value> {
    let mut element = Mapping::new();
    for (field, value) in &selector.fields {
        element.insert(Value::String(field.clone()), Value::String(value.clone()));
    }

    match declared {
        Value::Mapping(fields) if !crate::assertion::is_matcher(declared) => {
            for (key, value) in fields {
                element.insert(key.clone(), value.clone());
            }
        }
        text => {
            element.insert(Value::String(TEXT_KEY.to_string()), text.clone());
        }
    }

    // Desugared as a whole rather than field by field, so a selector nested inside a selected
    // element is rewritten too.
    desugar(&Value::Mapping(element), path, keys)
}

fn child(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}.{name}")
    }
}

/// Parse an XML document into a tree of mappings, sequences and strings.
///
/// The model:
///
/// - an attribute becomes an `@name` key,
/// - an element repeated among its siblings becomes a sequence,
/// - text is the element's value when it has nothing else, and `#text` when it also has attributes
///   or children,
/// - comments, processing instructions, the XML declaration and whitespace-only text between
///   elements are dropped.
///
/// Namespace prefixes are kept as written and never resolved to URIs: `<ns:foo>` is the key
/// `ns:foo`, and `xmlns:ns` is an ordinary `@xmlns:ns` attribute.
fn parse_xml(text: &str) -> Result<Value> {
    let mut reader = quick_xml::Reader::from_str(text);
    // Text is trimmed once per element, in `Frame::finish`, not per event. The reader splits a text
    // node at every entity reference, so trimming each fragment would eat the spaces around an
    // `&amp;` and silently shorten the value.
    reader.config_mut().expand_empty_elements = false;

    // One frame per open element. The root frame collects the document's single top-level element,
    // so the result is `{rootName: ...}` and the root's name is part of what gets asserted.
    let mut stack: Vec<Frame> = vec![Frame::default()];

    loop {
        match reader
            .read_event()
            // The reader's own message is interpolated rather than chained: quick-xml's `Display`
            // already includes its cause, so a chained context prints the same clause twice.
            .map_err(|error| {
                anyhow::anyhow!(
                    "not valid XML at byte {}: {error}",
                    reader.buffer_position()
                )
            })? {
            XmlEvent::Start(start) => stack.push(frame_for(&start)?),
            XmlEvent::Empty(empty) => {
                let frame = frame_for(&empty)?;
                let (name, value) = frame.finish();
                push_child(current(&mut stack), name, value);
            }
            XmlEvent::End(_) => {
                let frame = stack
                    .pop()
                    .filter(|frame| !frame.name.is_empty())
                    .context("not valid XML: a closing tag with nothing open")?;
                let (name, value) = frame.finish();
                push_child(current(&mut stack), name, value);
            }
            XmlEvent::Text(text) => {
                // XML 1.0 end-of-line rules: every config file in every operator repo declares 1.0,
                // and the two versions normalise line endings differently.
                let decoded = text.xml10_content().context("not valid XML: bad escape")?;
                current(&mut stack).text.push_str(decoded.as_ref());
            }
            // `&amp;` and `&#38;` arrive as their own event rather than inside the text. An
            // unresolvable one is an error: dropping it would shorten a value that an assertion is
            // about to be compared against, which is the one failure an assertion tool must not have.
            XmlEvent::GeneralRef(reference) => {
                let name = reference
                    .decode()
                    .context("not valid XML: entity name is not UTF-8")?;
                let resolved = match reference
                    .resolve_char_ref()
                    .context("not valid XML: bad character reference")?
                {
                    Some(character) => character.to_string(),
                    None => quick_xml::escape::resolve_predefined_entity(&name)
                        .map(str::to_string)
                        .with_context(|| format!("not valid XML: unknown entity '&{name};'"))?,
                };
                current(&mut stack).text.push_str(&resolved);
            }
            XmlEvent::CData(data) => {
                let raw = String::from_utf8(data.to_vec())
                    .context("not valid XML: CDATA is not UTF-8")?;
                current(&mut stack).text.push_str(&raw);
            }
            XmlEvent::Eof => break,
            _ => {}
        }
    }

    if stack.len() > 1 {
        bail!(
            "not valid XML: unclosed element <{}>",
            current(&mut stack).name
        );
    }
    let root = stack.pop().expect("the root frame must outlive the loop");
    if root.children.is_empty() {
        bail!("not valid XML: no elements");
    }
    Ok(Value::Mapping(root.children))
}

/// One open element while walking.
#[derive(Default)]
struct Frame {
    name: String,
    children: Mapping,
    text: String,
}

impl Frame {
    /// This element's name and its value, once its end tag is reached.
    fn finish(mut self) -> (String, Value) {
        let text = self.text.trim();

        if self.children.is_empty() {
            return (self.name, Value::String(text.to_string()));
        }
        if !text.is_empty() {
            self.children.insert(
                Value::String(TEXT_KEY.to_string()),
                Value::String(text.to_string()),
            );
        }
        (self.name, Value::Mapping(self.children))
    }
}

fn frame_for(start: &quick_xml::events::BytesStart) -> Result<Frame> {
    let name = String::from_utf8(start.name().as_ref().to_vec())
        .context("not valid XML: element name is not UTF-8")?;

    let mut children = Mapping::new();
    for attribute in start.attributes() {
        let attribute = attribute.context("not valid XML: malformed attribute")?;
        let key = String::from_utf8(attribute.key.as_ref().to_vec())
            .context("not valid XML: attribute name is not UTF-8")?;
        // `normalized_value` rather than the deprecated `unescape_value`: it applies XML
        // attribute-value normalisation as well as resolving entities, so a tab or a newline inside
        // an attribute becomes a space. That is what a conformant parser does, and it means an
        // assertion sees the value the way the product's own XML reader does.
        let value = attribute
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .context("not valid XML: bad escape in an attribute")?;
        children.insert(
            Value::String(format!("{ATTRIBUTE_PREFIX}{key}")),
            Value::String(value.into_owned()),
        );
    }

    Ok(Frame {
        name,
        children,
        text: String::new(),
    })
}

/// The innermost open element. The root frame is never popped, so this cannot fail.
fn current(stack: &mut [Frame]) -> &mut Frame {
    stack
        .last_mut()
        .expect("the root frame must outlive the loop")
}

/// Add a finished child to its parent, turning a repeated name into a sequence.
///
/// A name occurring once is the value itself; occurring twice it is a two-element sequence. So the
/// parsed shape depends on the number of siblings sharing a name, which is why an assertion selects
/// an element instead of writing the sequence out.
fn push_child(parent: &mut Frame, name: String, value: Value) {
    let key = Value::String(name);
    match parent.children.get_mut(&key) {
        None => {
            parent.children.insert(key, value);
        }
        Some(Value::Sequence(existing)) => existing.push(value),
        Some(slot) => {
            let first = std::mem::replace(slot, Value::Null);
            *slot = Value::Sequence(vec![first, value]);
        }
    }
}
