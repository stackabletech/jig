use jig_core::embedded::{Format, parse};
use serde_yaml::Value;

fn xml(text: &str) -> Value {
    parse(Format::Xml, text).expect("the fixture must be valid XML")
}

/// Trimmed from nifi's `state-management.xml`, the document that decided the tree model.
const STATE_MANAGEMENT: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
        <stateManagement>
          <local-provider>
            <id>local-provider</id>
            <class>org.apache.nifi.controller.state.providers.local.WriteAheadLocalStateProvider</class>
            <property name="Directory">/stackable/data/state</property>
            <property name="Always Sync">false</property>
            <property name="Partitions">16</property>
          </local-provider>
          <cluster-provider>
            <id>kubernetes-provider</id>
          </cluster-provider>
        </stateManagement>"#;

#[test]
fn the_root_element_is_a_key_so_its_name_is_asserted_too() {
    let tree = xml(STATE_MANAGEMENT);
    assert!(tree.get("stateManagement").is_some(), "got {tree:?}");
}

#[test]
fn an_attribute_becomes_an_at_prefixed_key() {
    let tree = xml(STATE_MANAGEMENT);
    let properties = tree["stateManagement"]["local-provider"]["property"]
        .as_sequence()
        .expect("the three properties must be a sequence");
    assert_eq!(properties[0]["@name"], Value::String("Directory".into()));
}

#[test]
fn text_is_the_value_when_the_element_also_has_attributes() {
    let tree = xml(STATE_MANAGEMENT);
    let properties = tree["stateManagement"]["local-provider"]["property"]
        .as_sequence()
        .unwrap();
    assert_eq!(
        properties[0]["#text"],
        Value::String("/stackable/data/state".into())
    );
}

#[test]
fn an_element_with_only_text_is_that_text() {
    let tree = xml(STATE_MANAGEMENT);
    assert_eq!(
        tree["stateManagement"]["local-provider"]["id"],
        Value::String("local-provider".into())
    );
}

#[test]
fn a_repeated_element_becomes_a_sequence() {
    let tree = xml(STATE_MANAGEMENT);
    assert_eq!(
        tree["stateManagement"]["local-provider"]["property"]
            .as_sequence()
            .map(Vec::len),
        Some(3)
    );
}

/// The ambiguity that made the selector notation necessary: the same element name is a mapping when
/// it occurs once and a sequence when it occurs twice, so the parsed shape depends on the data.
#[test]
fn a_single_occurrence_is_not_a_sequence() {
    let tree = xml(STATE_MANAGEMENT);
    assert!(tree["stateManagement"]["cluster-provider"].is_mapping());
    assert!(
        tree["stateManagement"]["cluster-provider"]
            .as_sequence()
            .is_none()
    );
}

#[test]
fn an_empty_element_with_attributes_is_a_mapping_of_them() {
    let tree = xml(r#"<encoder><layout class="XMLLayout" /></encoder>"#);
    assert_eq!(
        tree["encoder"]["layout"]["@class"],
        Value::String("XMLLayout".into())
    );
}

/// logback's `<triggeringPolicy>` carries a ten-line comment about `checkIncrement` that a
/// byte-exact assertion freezes. It is formatting, so it does not reach the tree.
#[test]
fn comments_are_dropped() {
    let tree = xml("<policy><!-- ten lines about checkIncrement --><size>5MB</size></policy>");
    assert_eq!(
        tree["policy"],
        serde_yaml::from_str::<Value>("size: 5MB").unwrap()
    );
}

#[test]
fn whitespace_between_elements_is_not_content() {
    let tree = xml("<a>\n\n   <b>1</b>\n\n</a>");
    assert_eq!(tree["a"], serde_yaml::from_str::<Value>("b: '1'").unwrap());
}

#[test]
fn escapes_are_resolved() {
    let tree = xml("<pattern>%msg &amp; &lt;more&gt;</pattern>");
    assert_eq!(tree["pattern"], Value::String("%msg & <more>".into()));
}

#[test]
fn a_namespace_prefix_stays_part_of_the_name() {
    let tree = xml(r#"<log4j:configuration xmlns:log4j="http://x"><a>1</a></log4j:configuration>"#);
    assert_eq!(
        tree["log4j:configuration"]["@xmlns:log4j"],
        Value::String("http://x".into())
    );
}

/// Hive's shape: the key is a child element rather than an attribute, so the same tree serves both
/// without the model knowing anything about Hadoop.
#[test]
fn a_key_carried_by_a_child_element_needs_no_special_case() {
    let tree = xml("<configuration>\
           <property><name>common-var</name><value>group-value</value></property>\
           <property><name>role-var</name><value>role-value</value></property>\
         </configuration>");
    let properties = tree["configuration"]["property"].as_sequence().unwrap();
    assert_eq!(properties[1]["name"], Value::String("role-var".into()));
    assert_eq!(properties[1]["value"], Value::String("role-value".into()));
}

#[test]
fn xml_that_is_not_xml_says_so() {
    let error = parse(Format::Xml, "not a document").unwrap_err();
    assert!(
        format!("{error:#}").contains("XML"),
        "the error must name the format that failed: {error:#}"
    );
}

#[test]
fn an_unclosed_element_is_reported_by_name() {
    let error = parse(Format::Xml, "<a><b>1</a>").unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("XML"), "{message}");
}

#[test]
fn yaml_parses_to_the_same_shape_the_matcher_already_walks() {
    let tree = parse(Format::Yaml, "sinks:\n  out:\n    inputs: [files]").unwrap();
    assert_eq!(
        tree["sinks"]["out"]["inputs"][0],
        Value::String("files".into())
    );
}

#[test]
fn json_parses_and_keeps_its_types() {
    let tree = parse(Format::Json, r#"{"port": 8443, "tls": true}"#).unwrap();
    assert_eq!(tree["port"], Value::Number(8443.into()));
    assert_eq!(tree["tls"], Value::Bool(true));
}

#[test]
fn json_that_is_not_json_says_which_format_failed() {
    let error = parse(Format::Json, "{oops").unwrap_err();
    assert!(format!("{error:#}").contains("JSON"), "{error:#}");
}

/// An attribute value is normalised the way the XML specification says, so an assertion sees what
/// the product's own XML reader sees rather than the raw bytes: entities resolve, and a tab or a
/// line break inside the value becomes a single space.
///
/// A config file wraps a long attribute across lines often enough that this is the difference
/// between an assertion matching and reporting a mismatch nobody can see.
#[test]
fn an_attribute_value_is_normalised_the_way_an_xml_reader_would() {
    let tree = xml("<config><item note=\"first\tsecond\nthird\" name=\"a &amp; b\"/></config>");
    let item = &tree["config"]["item"];

    assert_eq!(
        item["@note"],
        Value::String("first second third".into()),
        "a tab and a line break in an attribute are each one space"
    );
    assert_eq!(
        item["@name"],
        Value::String("a & b".into()),
        "entities still resolve"
    );
}
