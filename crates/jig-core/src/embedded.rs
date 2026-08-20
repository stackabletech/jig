//! Parsing a ConfigMap value that is itself a document, so an assertion can be written against its
//! structure rather than its serialisation.
//!
//! A generated config file is text to Kubernetes and a document to the product reading it. Matching
//! it as text means a claim about one property is spelled as a claim about the bytes around it: the
//! pairing "the property named `common-var` has the value `group-value`" becomes a regex spanning
//! two lines, and a line-based matcher cannot express it at all, because the same lines appear under
//! a different property.

use anyhow::{Context, Result, bail};
use quick_xml::events::Event as XmlEvent;
use serde_yaml::{Mapping, Value};

/// The prefix marking an XML attribute in a parsed tree: `<property name="x">` becomes `@name: x`.
///
/// Shared with the assertion side, which needs it to tell an attribute selector from an element one.
pub const ATTRIBUTE_PREFIX: &str = "@";

/// Where an element's own text goes when it also carries attributes or child elements.
///
/// An element with nothing but text is the string itself — `<id>local-provider</id>` is
/// `id: local-provider`, not `id: {#text: local-provider}` — since the wrapper would be noise in
/// every assertion that never sees a mixed element.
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
    /// XML only. `[` cannot occur in an XML element name, which is what makes `property[@name=x]`
    /// unambiguous; a JSON or YAML key may contain it literally, so the same spelling there would be
    /// a guess about whether a selector was meant.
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
/// The error is the reader-facing half of this feature: a value that is not the document it claims
/// to be is a real finding about the product, so it says which format failed and where, rather than
/// reporting a missing field somewhere inside a tree that was never built.
pub fn parse(format: Format, text: &str) -> Result<Value> {
    match format {
        Format::Xml => parse_xml(text),
        Format::Yaml => serde_yaml::from_str(text).context("not valid YAML"),
        Format::Json => {
            let json: serde_json::Value = serde_json::from_str(text).context("not valid JSON")?;
            serde_yaml::to_value(json).context("parsed JSON could not be represented")
        }
    }
}

/// One selected element: `property[@name=Directory]` picks the `property` whose `@name` is
/// `Directory`.
#[derive(Debug, PartialEq, Eq)]
pub struct Selector<'a> {
    pub element: &'a str,
    pub field: &'a str,
    pub value: &'a str,
}

/// Read a mapping key as a selector, or `None` if it is an ordinary key.
///
/// A key containing `[` but not shaped like a selector is an error rather than a plain key: `[` is
/// illegal in an XML element name, so it can only be a mistyped selector, and treating it as a name
/// would poll to the deadline reporting an element the document cannot contain.
pub fn parse_selector(key: &str) -> Result<Option<Selector<'_>>> {
    let Some(open) = key.find('[') else {
        return Ok(None);
    };

    let inside = key[open + 1..]
        .strip_suffix(']')
        .with_context(|| format!("selector '{key}' is missing its closing ']'"))?;
    let (field, value) = inside
        .split_once('=')
        .with_context(|| format!("selector '{key}' must be written [field=value]"))?;
    let element = &key[..open];

    if element.is_empty() || field.is_empty() {
        bail!("selector '{key}' must name an element and a field, as element[field=value]");
    }

    Ok(Some(Selector {
        element,
        field,
        value,
    }))
}

/// Rewrite selector keys into the keyed sequences the matcher already walks, collecting the key
/// fields as it goes.
///
/// `property[@name=Directory]: /stackable/data/state` becomes
/// `property: [{"@name": Directory, "#text": /stackable/data/state}]` plus a `ListKeys` entry saying
/// `property` is identified by `@name`. So the selector is sugar over keyed list matching rather
/// than a second matching path: one implementation of "find the element I meant", and the diff
/// labels it the same way it labels a keyed array in a CRD.
///
/// `prefix` is the schema path of the value being desugared, since `ListKeys` is keyed by full path.
pub fn desugar(
    expected: &Value,
    prefix: &str,
    keys: &mut crate::assertion::ListKeys,
) -> Result<Value> {
    match expected {
        Value::Mapping(map) => {
            let mut out = Mapping::new();
            // Element name, its key field, and the elements selected from it — in the order the
            // assertion declared them, so a diff reads in the order it was written.
            let mut selected: Vec<(String, String, Vec<Value>)> = Vec::new();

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
                            Some((_, field, elements)) => {
                                if field != selector.field {
                                    bail!(
                                        "selectors on '{}' use both '{field}' and '{}' — one element \
                                         is identified by one field",
                                        selector.element,
                                        selector.field
                                    );
                                }
                                elements.push(element);
                            }
                            None => selected.push((
                                selector.element.to_string(),
                                selector.field.to_string(),
                                vec![element],
                            )),
                        }
                    }
                }
            }

            for (element, field, elements) in selected {
                if out.contains_key(Value::String(element.clone())) {
                    bail!(
                        "'{element}' is declared both plainly and with a selector — the selector \
                         already says which one is meant"
                    );
                }
                keys.insert(child(prefix, &element), vec![field]);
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
/// A mapping on the right declares child elements and attributes; anything else — a scalar, or a
/// matcher like `$jig/regex` — is a claim about the element's own text.
fn selected_element(
    selector: &Selector<'_>,
    declared: &Value,
    path: &str,
    keys: &mut crate::assertion::ListKeys,
) -> Result<Value> {
    let mut element = Mapping::new();
    element.insert(
        Value::String(selector.field.to_string()),
        Value::String(selector.value.to_string()),
    );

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
/// The model, and why each part of it is needed by a real assertion:
///
/// - Attributes become `@name` keys. nifi's `<property name="Directory">/stackable/data/state</property>`
///   puts the identity in an attribute and the value in the text, so an attribute-dropping model
///   cannot express the claim at all.
/// - An element repeated among its siblings becomes a sequence. Four `<property>` elements under one
///   provider are four elements, not four collisions.
/// - Text is the element's value when it has nothing else, and `#text` when it also has attributes
///   or children.
/// - Comments, processing instructions and the XML declaration are dropped, as is whitespace-only
///   text between elements. Every one of those is formatting rather than content — logback's
///   ten-line comment about `checkIncrement` is the clearest case, and a byte-exact assertion
///   currently freezes it.
///
/// Namespaces are kept as written: `<ns:foo>` is the key `ns:foo` and `xmlns:ns` is an ordinary
/// `@xmlns:ns` attribute. Resolving prefixes to URIs would make the assertion depend on a
/// declaration it cannot see, and no config file in any operator repo needs it.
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
/// A name occurring once is the value itself and occurring twice is a two-element sequence, so the
/// parsed shape depends on how many siblings happen to share a name. That is XML's ambiguity rather
/// than a choice made here, and it is why an assertion selects an element (`property[@name=x]`)
/// instead of writing the sequence out: the selector reads the same whether there is one or four.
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
