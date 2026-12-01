use std::fmt::Write;

use jig_core::assertion::{
    match_fields, render_diff, render_every_diff, summarise_diff, summarise_every,
};
use rstest::rstest;
use yaml_serde::Value;

fn yaml(s: &str) -> Value {
    yaml_serde::from_str(s).expect("the fixture must be valid")
}

#[test]
fn render_diff_shows_mismatched_fields() {
    let expected = yaml("status:\n  readyReplicas: 2\n  replicas: 2");
    let actual = yaml("status:\n  readyReplicas: 1\n  replicas: 2");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("StatefulSet", "my-sts", &diff);
    assert!(output.contains("StatefulSet/my-sts"));
    assert!(output.contains('-'));
    assert!(output.contains('+'));
    assert!(output.contains("readyReplicas"));
}

#[test]
fn render_diff_shows_missing_field() {
    let expected = yaml("status:\n  readyReplicas: 2");
    let actual = yaml("status:\n  replicas: 2");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("StatefulSet", "my-sts", &diff);
    assert!(output.contains("<missing>"));
}

#[test]
fn a_failed_regex_renders_as_a_pattern_beside_the_value() {
    // Reading this diff is the whole point: `+ =~ ^/znode-...$` says "you declared a shape and the
    // value does not have it", where a bare pattern on the + line reads as a literal that was
    // expected verbatim.
    let expected = yaml("data:\n  ZOOKEEPER_CHROOT: {$jig/regex: '^/znode-[0-9a-f-]+$'}");
    let actual = yaml("data:\n  ZOOKEEPER_CHROOT: /znode-NOT-A-UID");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("ConfigMap", "test-znode", &diff);
    assert!(output.contains("ConfigMap/test-znode"));
    assert!(
        output.contains("-   ZOOKEEPER_CHROOT: /znode-NOT-A-UID"),
        "the live value should be on the - line: {output}"
    );
    assert!(
        output.contains("+   ZOOKEEPER_CHROOT: =~ ^/znode-[0-9a-f-]+$"),
        "the pattern should be on the + line, marked as a pattern: {output}"
    );
}

/// A `$jig/contains` usually runs against a whole response body or config file. Printed whole, the
/// diff buries the line that was nearly right, so it shows one line of it, around the longest start
/// of the wanted text, and says where that line is.
#[test]
fn a_failed_contains_shows_the_line_nearest_the_text() {
    let mut body = String::new();
    for n in 0..200 {
        let _ = writeln!(
            body,
            "padding line {n} with nothing of interest in it at all"
        );
    }
    let _ = writeln!(
        body,
        "2026-11-28T10:00:00.000Z WARN {{\"error\":{{\"reason\":\"no permissions for [indices:data/write/index] and User [name=alice, backend_roles=[], requestedTenant=null]\"}}}}"
    );
    for n in 0..200 {
        let _ = writeln!(body, "trailing line {n}");
    }
    let expected = yaml("body: {$jig/contains: 'no permissions for [indices:data/read/search]'}");
    let actual = Value::Mapping([("body".into(), Value::String(body))].into_iter().collect());

    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("Response", "search", &diff);

    assert_eq!(
        output,
        r#"Assertion failed: Response/search  (- actual, + expected)

  -   body: "…000Z WARN {\"error\":{\"reason\":\"no permissions for [indices:data/write/index] and User [name=alice, ba…" (line 201 of 401, with the first 33 characters of the text)
  +   body: contains "no permissions for [indices:data/read/search]"
"#
    );
    let summary = summarise_diff("Response", "search", &diff);
    assert!(
        summary.lines().count() == 1 && summary.len() < 200,
        "{summary}"
    );
}

/// The `# HELP` line names the metric too, and comes first, but the value line is the near miss.
#[test]
fn a_failed_contains_prefers_the_value_line_to_a_comment_naming_it() {
    let expected = yaml("body: {$jig/contains: 'zk_quorum_size 3'}");
    let actual = yaml(
        "body: \"# HELP zk_quorum_size Number of servers in the quorum\\nzk_quorum_size 1.0\\n\"",
    );
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(
        diff.mismatches[0].actual,
        "\"zk_quorum_size 1.0\" (line 2 of 2, with the first 15 characters of the text)"
    );
}

/// A text pinning a whole line starts with a line break, so its first line is empty.
#[test]
fn a_failed_contains_of_a_whole_line_finds_the_line() {
    let expected = yaml(r#"body: {$jig/contains: "\nairflow api-server --proxy-headers &\n"}"#);
    let actual = yaml(r#"body: "set -x\nprepare\nairflow api-server --proxy-headers\nwait\n""#);
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(
        diff.mismatches[0].actual,
        "\"airflow api-server --proxy-headers\" (line 3 of 4, with the first 34 characters of the text)"
    );
}

#[test]
fn a_failed_contains_with_nothing_near_shows_the_start() {
    let body = "x".repeat(5000);
    let expected = yaml("body: {$jig/contains: 'quorum_size'}");
    let actual = Value::Mapping([("body".into(), Value::String(body))].into_iter().collect());

    let diff = match_fields(&expected, &actual).unwrap_err();
    let actual = &diff.mismatches[0].actual;
    assert!(
        actual.ends_with("…\" (5000 characters, none holding the start of the text)"),
        "{actual}"
    );
    assert!(actual.len() < 200, "{actual}");
}

// Kubernetes keys contain dots constantly — zoo.cfg, logback.xml, security.properties — so a
// renderer that treats '.' as a path separator turns one key into two levels of nesting.

#[test]
fn dotted_keys_are_not_split_into_levels() {
    let expected = yaml("data:\n  zoo.cfg: a");
    let actual = yaml("data:\n  zoo.cfg: b");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("ConfigMap", "cm", &diff);
    assert!(
        output.contains("\"zoo.cfg\""),
        "the dotted key should be quoted, not nested: {output}"
    );
    assert!(
        !output.contains("  zoo:\n"),
        "'zoo' must not become its own level: {output}"
    );
}

// Exact matching is mostly used on whole rendered config files. Printing both versions in full
// buries the one changed line, which is the thing the assertion exists to catch.

#[test]
fn multiline_values_show_only_the_changed_lines() {
    let expected = yaml("data:\n  zoo.cfg: |\n    a=1\n    b=2\n    c=3\n");
    let actual = yaml("data:\n  zoo.cfg: |\n    a=1\n    b=999\n    c=3\n");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("ConfigMap", "cm", &diff);
    assert!(output.contains("b=999"), "actual's changed line: {output}");
    assert!(output.contains("b=2"), "expected's changed line: {output}");
    assert!(
        !output.contains("a=1"),
        "unchanged lines are noise: {output}"
    );
    assert!(
        !output.contains("c=3"),
        "unchanged lines are noise: {output}"
    );
}

#[test]
fn an_inserted_line_does_not_mark_everything_after_it_as_changed() {
    // Positional line comparison would report b, c and d as all having changed. The TLS
    // combinations insert lines into zoo.cfg exactly like this.
    let expected = yaml("data:\n  zoo.cfg: |\n    a=1\n    b=2\n    c=3\n");
    let actual = yaml("data:\n  zoo.cfg: |\n    a=1\n    inserted=x\n    b=2\n    c=3\n");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("ConfigMap", "cm", &diff);
    assert!(output.contains("inserted=x"), "{output}");
    assert!(!output.contains("b=2"), "b did not change: {output}");
    assert!(!output.contains("c=3"), "c did not change: {output}");
}

#[test]
fn a_wholly_different_multiline_value_is_capped() {
    let big_expected = (0..100).fold(String::new(), |mut acc, i| {
        let _ = writeln!(acc, "    e{i}=x");
        acc
    });
    let big_actual = (0..100).fold(String::new(), |mut acc, i| {
        let _ = writeln!(acc, "    a{i}=x");
        acc
    });
    let expected = yaml(&format!("data:\n  f: |\n{big_expected}"));
    let actual = yaml(&format!("data:\n  f: |\n{big_actual}"));
    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("ConfigMap", "cm", &diff);
    assert!(
        output.lines().count() < 60,
        "a 200-line difference should be capped, got {} lines",
        output.lines().count()
    );
    assert!(
        output.contains("more line"),
        "should say what was elided: {output}"
    );
}

#[test]
fn shared_path_prefixes_are_not_repeated() {
    // Two mismatches under the same parent should print `data:` once, not once each.
    let expected = yaml("data:\n  $jig/exact: true\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"2\"\n  b: \"3\"");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("ConfigMap", "cm", &diff);
    assert_eq!(
        output.matches("  data:\n").count(),
        1,
        "the shared parent should appear once: {output}"
    );
}

/// A matcher standing in for a key the live object does not have.
///
/// The key is missing, so the value is never matched and the whole matcher mapping is reported —
/// which rendered as `Mapping {"$jig/notEmpty": Bool(true)}`, the internal representation rather
/// than the claim. All three matchers went through the same path.
#[rstest]
#[case::not_empty("{$jig/notEmpty: true}", "not empty")]
#[case::regex("{$jig/regex: 'v[0-9]+'}", "=~ v[0-9]+")]
#[case::contains("{$jig/contains: 'v1'}", "contains \"v1\"")]
#[case::lines("{$jig/lines: ['a', 'b']}", "lines: a, b")]
fn a_matcher_on_a_missing_key_reads_as_its_claim(#[case] matcher: &str, #[case] wanted: &str) {
    let expected: yaml_serde::Value =
        yaml_serde::from_str(&format!("data:\n  wanted.yaml: {matcher}")).unwrap();
    let actual: yaml_serde::Value = yaml_serde::from_str("data:\n  other.yaml: x").unwrap();

    let diff = match_fields(&expected, &actual).unwrap_err();
    let rendered = render_diff("ConfigMap", "generated", &diff);

    assert!(
        rendered.contains(wanted),
        "should say {wanted:?}, got:\n{rendered}"
    );
    assert!(
        !rendered.contains("Mapping {"),
        "should not print the internal representation:\n{rendered}"
    );
}

/// One mismatch gets the whole diagnosis, because that is the common case and the summary line is
/// often all anyone reads.
#[test]
fn a_single_mismatch_is_summarised_in_full() {
    let expected = yaml("status:\n  readyReplicas: 2");
    let actual = yaml("status:\n  readyReplicas: 1");
    let diff = match_fields(&expected, &actual).unwrap_err();

    assert_eq!(
        summarise_diff("StatefulSet", "zk-server", &diff),
        "StatefulSet/zk-server: status.readyReplicas is 1, expected 2"
    );
}

/// Past one, the field names are the useful part — every value is directly below in the diff.
#[test]
fn several_mismatches_are_summarised_by_field() {
    let expected = yaml("data:\n  a: 1\n  b: 2");
    let actual = yaml("data:\n  a: 9\n  b: 9");
    let diff = match_fields(&expected, &actual).unwrap_err();

    assert_eq!(
        summarise_diff("ConfigMap", "config", &diff),
        "ConfigMap/config: 2 fields do not match:\n    \
         data.a is 9, expected 1\n    \
         data.b is 9, expected 2"
    );
}

/// A matcher summarises as its claim rather than its internal mapping, in the summary line too.
#[test]
fn a_matcher_summarises_as_its_claim() {
    let expected = yaml("data:\n  vector.yaml: {$jig/notEmpty: true}");
    let actual = yaml("data:\n  vector.yaml: \"  \"");
    let diff = match_fields(&expected, &actual).unwrap_err();

    let summary = summarise_diff("ConfigMap", "generated", &diff);
    assert!(
        summary.contains("expected not empty"),
        "should state the claim: {summary}"
    );
    assert!(!summary.contains("Mapping {"), "{summary}");
}

/// A summary line is one line. A mismatch on a generated config file must not paste the file into
/// it.
#[test]
fn a_long_value_does_not_take_over_the_summary() {
    let big = (0..60).fold(String::new(), |mut acc, n| {
        let _ = writeln!(acc, "line {n}");
        acc
    });
    let expected = yaml("data:\n  jvm.config: wanted");
    let actual: Value = yaml_serde::from_str(&format!(
        "data:\n  jvm.config: |\n{}",
        big.lines().fold(String::new(), |mut acc, l| {
            let _ = writeln!(acc, "    {l}");
            acc
        })
    ))
    .unwrap();

    let diff = match_fields(&expected, &actual).unwrap_err();
    let summary = summarise_diff("ConfigMap", "trino", &diff);

    for line in summary.lines() {
        assert!(line.len() < 200, "{} chars: {line}", line.len());
    }
    assert!(
        !summary.contains("line 30"),
        "the value must not be pasted in whole:\n{summary}"
    );
}

/// Enough mismatches and the list itself becomes the wall of text it was meant to avoid.
#[test]
fn a_long_list_of_fields_starts_counting() {
    let keys: Vec<String> = (0..12).map(|n| format!("  k{n}: want{n}")).collect();
    let expected = yaml(&format!("data:\n{}", keys.join("\n")));
    let actual = yaml(&format!(
        "data:\n{}",
        (0..12)
            .map(|n| format!("  k{n}: other"))
            .collect::<Vec<_>>()
            .join("\n")
    ));

    let diff = match_fields(&expected, &actual).unwrap_err();
    let summary = summarise_diff("ConfigMap", "big", &diff);

    assert!(
        summary.starts_with("ConfigMap/big: 12 fields do not match:"),
        "{summary}"
    );
    assert!(summary.contains("and 6 more"), "{summary}");
    for line in summary.lines() {
        assert!(line.len() < 200, "{} chars: {line}", line.len());
    }
}

/// An empty value renders as something, rather than as a gap in the sentence.
#[test]
fn an_empty_value_is_named_in_the_summary() {
    let expected = yaml("data:\n  vector.yaml: {$jig/notEmpty: true}");
    let actual = yaml("data:\n  vector.yaml: \"\"");
    let diff = match_fields(&expected, &actual).unwrap_err();

    assert_eq!(
        summarise_diff("ConfigMap", "generated", &diff),
        "ConfigMap/generated: data.\"vector.yaml\" is <empty>, expected not empty"
    );
}

/// Two long values differing past the clip point must not be quoted as if they were the same.
#[test]
fn values_that_clip_identically_say_so_instead_of_quoting() {
    let shared = "listen.port=8080\nlisten.host=0.0.0.0\nlog.level=";
    let expected = yaml(&format!(
        "data:\n  app.properties: |\n    {}",
        format!("{shared}DEBUG").replace('\n', "\n    ")
    ));
    let actual = yaml(&format!(
        "data:\n  app.properties: |\n    {}",
        format!("{shared}INFO").replace('\n', "\n    ")
    ));

    let diff = match_fields(&expected, &actual).unwrap_err();
    let summary = summarise_diff("ConfigMap", "config", &diff);

    assert_eq!(
        summary,
        "ConfigMap/config: data.\"app.properties\" has line log.level=INFO, expected \
         log.level=DEBUG"
    );
    assert!(!summary.contains("is listen.port=8080…, expected listen.port=8080…"));
}

/// A selected element is one line of the tree, not two. On its own line the selector reads as a
/// level of nesting the document does not have.
#[test]
fn a_selector_stays_on_the_line_of_the_element_it_selects() {
    let expected = yaml(
        "data:\n  hive-site.xml:\n    $jig/xml:\n      configuration:\n        \
         property[name=common-var]:\n          value: group-value",
    );
    let actual = yaml(
        "data:\n  hive-site.xml: \"<configuration><property><name>common-var</name>\
         <value>role-value</value></property></configuration>\"",
    );

    let diff = match_fields(&expected, &actual).unwrap_err();
    let rendered = render_diff("ConfigMap", "generated", &diff);

    assert!(
        rendered.contains("property[name=common-var]:"),
        "the element and its selector are one line: {rendered}"
    );
    assert!(
        !rendered.contains("[name=common-var]:\n")
            || rendered.contains("property[name=common-var]:\n"),
        "the selector must not start a line of its own: {rendered}"
    );
}

/// A selector value with dots in it is not quoted: the brackets already delimit it, and
/// `property."[name=a.b.c]"` reads as a key that does not exist.
#[test]
fn a_dotted_selector_value_is_not_quoted() {
    let expected = yaml(
        "data:\n  hive-site.xml:\n    $jig/xml:\n      configuration:\n        \
         property[name=hive.metastore.warehouse.dir]:\n          value: /wanted",
    );
    let actual = yaml(
        "data:\n  hive-site.xml: \"<configuration><property>\
         <name>hive.metastore.warehouse.dir</name><value>/other</value>\
         </property></configuration>\"",
    );

    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(
        diff.mismatches[0].path(),
        "data.\"hive-site.xml\".configuration.property[name=hive.metastore.warehouse.dir].value"
    );
}

/// `-` is actual and `+` is expected, the opposite way round from `diff -u`, so the diff says which
/// is which rather than leaving a reader fluent in diffs to guess. A `$jig/regex` value can itself
/// contain a `+`, which is what makes guessing genuinely ambiguous.
#[test]
fn a_diff_says_which_side_is_which() {
    let expected = yaml("data:\n  variant: b");
    let actual = yaml("data:\n  variant: a");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let rendered = render_diff("ConfigMap", "demo-config", &diff);

    let heading = rendered.lines().next().unwrap_or_default();
    assert!(
        heading.contains("- actual") && heading.contains("+ expected"),
        "the heading carries the legend: {heading}"
    );
    // And the legend describes what is actually below it.
    assert!(rendered.contains("-   variant: a"), "{rendered}");
    assert!(rendered.contains("+   variant: b"), "{rendered}");
}

/// A declared mapping the live object does not have is reported whole, on one line, as the YAML it
/// was written as. `$jig/exact` says nothing about a mapping that is not there.
#[test]
fn a_missing_mapping_reads_as_yaml_without_the_exact_marker() {
    let expected = yaml(
        "sinks:\n  aggregator:\n    routing:\n      $jig/exact: true\n      endpoints: ['${VECTOR_AGGREGATOR_ADDRESS}']",
    );
    let actual = yaml("sinks:\n  aggregator:\n    type: vector");
    let diff = match_fields(&expected, &actual).unwrap_err();

    let output = render_diff("ConfigMap", "vector", &diff);
    assert!(
        output.contains("+   routing: {endpoints: [\"${VECTOR_AGGREGATOR_ADDRESS}\"]}\n"),
        "{output}"
    );
    assert_eq!(
        summarise_diff("ConfigMap", "vector", &diff),
        "ConfigMap/vector: sinks.aggregator.routing is <missing>, expected {endpoints: [\"${VECTOR_AGGREGATOR_ADDRES…"
    );
}

/// A live mapping `$jig/exact` does not allow is the actual side, and an empty one is `{}`.
#[test]
fn an_undeclared_mapping_under_exact_reads_as_yaml() {
    let expected = yaml("sink:\n  $jig/exact: true\n  type: vector");
    let actual =
        yaml("sink:\n  type: vector\n  keepalive: {}\n  buffer: {type: memory, max_events: 500}");
    let diff = match_fields(&expected, &actual).unwrap_err();

    let output = render_diff("ConfigMap", "vector", &diff);
    assert!(output.contains("-   keepalive: {}\n"), "{output}");
    assert!(
        output.contains("-   buffer: {type: memory, max_events: 500}\n"),
        "{output}"
    );
}

/// A declared list where the live value is a scalar.
#[test]
fn a_declared_sequence_reads_as_yaml() {
    let expected = yaml("inputs: [extended_logs, vector_logs]");
    let actual = yaml("inputs: extended_logs");
    let diff = match_fields(&expected, &actual).unwrap_err();

    let output = render_diff("ConfigMap", "vector", &diff);
    assert!(output.contains("-   inputs: extended_logs\n"), "{output}");
    assert!(
        output.contains("+   inputs: [extended_logs, vector_logs]\n"),
        "{output}"
    );
}

/// Inside a parsed document the same, and a matcher nested in the reported mapping is shown as it
/// was declared.
#[test]
fn a_missing_mapping_inside_an_embedded_document_reads_as_yaml() {
    let expected = yaml(
        "data:\n  vector.yaml:\n    $jig/yaml:\n      sinks:\n        aggregator:\n          routing: {endpoints: [a], timeout: {$jig/regex: '[0-9]+s'}}",
    );
    let actual = yaml("data:\n  vector.yaml: \"sinks:\\n  aggregator:\\n    type: vector\\n\"");
    let diff = match_fields(&expected, &actual).unwrap_err();

    let output = render_diff("ConfigMap", "vector", &diff);
    assert!(
        output.contains("+   routing: {endpoints: [a], timeout: {$jig/regex: \"[0-9]+s\"}}\n"),
        "{output}"
    );
}

/// A string nested in a reported mapping is quoted wherever its plain spelling would read as
/// something else, so `"8080"` and `8080` do not look alike.
#[rstest]
#[case::number_as_string("'8080'", "\"8080\"")]
#[case::number("8080", "8080")]
#[case::bool_as_string("'true'", "\"true\"")]
#[case::empty("''", "\"\"")]
#[case::comma("'a, b'", "\"a, b\"")]
#[case::null("null", "null")]
#[case::plain("hdfs-site.xml", "hdfs-site.xml")]
fn a_nested_scalar_is_quoted_where_it_is_ambiguous(#[case] declared: &str, #[case] shown: &str) {
    let expected = yaml(&format!("spec:\n  config: {{key: {declared}}}"));
    let actual = yaml("spec: {}");
    let diff = match_fields(&expected, &actual).unwrap_err();

    let output = render_diff("Thing", "t", &diff);
    assert!(
        output.contains(&format!("+   config: {{key: {shown}}}\n")),
        "{output}"
    );
}

/// A structure declared where the live value is a string that spells the same, which is common for
/// JSON kept in a ConfigMap or an annotation.
#[rstest]
#[case::mapping("{}", "'{}'", "\"{}\"")]
#[case::sequence("[a, b]", "'[a, b]'", "\"[a, b]\"")]
fn a_structure_against_a_string_spelling_it_is_told_apart(
    #[case] declared: &str,
    #[case] live: &str,
    #[case] shown: &str,
) {
    let expected = yaml(&format!("config: {declared}"));
    let actual = yaml(&format!("config: {live}"));
    let diff = match_fields(&expected, &actual).unwrap_err();

    let output = render_diff("ConfigMap", "c", &diff);
    assert!(
        output.contains(&format!("-   config: {shown}\n")),
        "{output}"
    );
    assert!(
        output.contains(&format!("+   config: {declared}\n")),
        "{output}"
    );
    assert_eq!(
        summarise_diff("ConfigMap", "c", &diff),
        format!("ConfigMap/c: config is {shown}, expected {declared}")
    );
}

/// A missing mapping can be a whole generated document. It is one line of a diff, so it is cut
/// short and says how much it left out.
#[test]
fn a_large_missing_mapping_is_clipped() {
    let keys = (0..20_000).fold(String::new(), |mut acc, n| {
        let _ = writeln!(acc, "    key{n}: value{n}");
        acc
    });
    let expected = yaml(&format!("spec:\n  config:\n{keys}"));
    let actual = yaml("spec: {}");
    let diff = match_fields(&expected, &actual).unwrap_err();

    let output = render_diff("Thing", "t", &diff);
    let line = output
        .lines()
        .find(|line| line.contains("+   config:"))
        .expect("the declared mapping should be on a + line");
    assert!(line.len() < 500, "{} characters: {line}", line.len());
    assert!(
        line.starts_with("    +   config: {key0: value0, "),
        "{line}"
    );
    assert!(line.ends_with(" more)}"), "{line}");
}

/// The quoted form is YAML, so a control character in it reads back as itself.
#[rstest]
#[case::soh("a\u{1}b")]
#[case::esc("\u{1b}[31m")]
#[case::del("\u{7f}")]
#[case::next_line("\u{85}")]
#[case::line_separator("a\u{2028}b")]
#[case::quote_and_backslash("say \"\\\"")]
fn a_quoted_string_reads_back_as_itself(#[case] text: &str) {
    let mut config = yaml_serde::Mapping::new();
    config.insert(Value::from("key"), Value::from(text));
    let mut spec = yaml_serde::Mapping::new();
    spec.insert(Value::from("config"), Value::Mapping(config));
    let diff = match_fields(&Value::Mapping(spec), &yaml("{}")).unwrap_err();

    let output = render_diff("Thing", "t", &diff);
    let shown = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("+   config: "))
        .expect("the declared mapping should be on a + line");
    let read_back: Value = yaml_serde::from_str(shown).expect(shown);
    assert_eq!(read_back["key"].as_str(), Some(text), "{shown}");
}

/// A string declared where the live value is a number or a bool, or the reverse. The difference is
/// the type, so the string side is quoted on its diff line and in the summary.
#[rstest]
#[case::string_against_number("'8080'", "8080", "\"8080\"", "8080")]
#[case::number_against_string("8080", "'8080'", "8080", "\"8080\"")]
#[case::string_against_bool("'true'", "true", "\"true\"", "true")]
#[case::string_against_another_number("'8080'", "8081", "\"8080\"", "8081")]
#[case::null_against_string("null", "'8080'", "<null>", "\"8080\"")]
fn a_type_difference_between_scalars_is_shown(
    #[case] declared: &str,
    #[case] live: &str,
    #[case] expected_shown: &str,
    #[case] actual_shown: &str,
) {
    let expected = yaml(&format!("spec:\n  port: {declared}"));
    let actual = yaml(&format!("spec:\n  port: {live}"));
    let diff = match_fields(&expected, &actual).unwrap_err();

    let output = render_diff("Service", "s", &diff);
    assert!(
        output.contains(&format!("-   port: {actual_shown}\n")),
        "{output}"
    );
    assert!(
        output.contains(&format!("+   port: {expected_shown}\n")),
        "{output}"
    );
    assert_eq!(
        summarise_diff("Service", "s", &diff),
        format!("Service/s: spec.port is {actual_shown}, expected {expected_shown}")
    );
}

/// A key that is not a string, which YAML allows and a parsed `$jig/yaml` document can carry, is
/// named in the path as it is written.
#[test]
fn a_non_string_key_is_named_as_written() {
    let expected = yaml("ports:\n  8080: http\n  true: on");
    let actual = yaml("ports:\n  8080: https\n  true: off");
    let diff = match_fields(&expected, &actual).unwrap_err();

    let output = render_diff("Thing", "t", &diff);
    assert!(output.contains("-   8080: https\n"), "{output}");
    assert!(output.contains("-   true: off\n"), "{output}");
    assert_eq!(
        summarise_diff("Thing", "t", &diff),
        "Thing/t: 2 fields do not match:\n    ports.8080 is https, expected http\n    ports.true is off, expected on"
    );
}

/// A selected list element renders like a schema-keyed one, its selector on the list's own line,
/// and a selector that found nothing names what the list holds.
#[test]
fn a_selected_list_element_renders_under_its_selector() {
    let expected = yaml(
        "status:\n  conditions[type=Available]:\n    status: \"True\"\n  \
         conditions[type=Stopped]:\n    status: \"False\"",
    );
    let actual = yaml(
        "status:\n  conditions:\n    - type: Available\n      status: \"False\"\n    \
         - type: Degraded\n      status: \"True\"",
    );

    let diff = match_fields(&expected, &actual).unwrap_err();
    let rendered = render_diff("KafkaCluster", "test-kafka", &diff);

    assert_eq!(
        rendered,
        "Assertion failed: KafkaCluster/test-kafka  (- actual, + expected)\n\n\
         \x20 status:\n\
         \x20   conditions[type=Available]:\n\
         \x20     -   status: False\n\
         \x20     +   status: True\n\
         \x20   -   conditions[type=Stopped]: <missing> among Available, Degraded\n\
         \x20   +   conditions[type=Stopped]: {type: Stopped, status: \"False\"}\n"
    );
}

fn string_values(expected: &str, actual: &str) -> (String, String) {
    let mut expected_map = yaml_serde::Mapping::new();
    expected_map.insert(Value::from("data"), Value::from(expected));
    let mut actual_map = yaml_serde::Mapping::new();
    actual_map.insert(Value::from("data"), Value::from(actual));
    let diff = match_fields(&Value::Mapping(expected_map), &Value::Mapping(actual_map))
        .expect_err("the values differ");
    (
        render_diff("ConfigMap", "cm", &diff),
        summarise_diff("ConfigMap", "cm", &diff),
    )
}

/// `str::lines` drops a `\r`, so a file differing only in its line endings would show no line.
#[test]
fn a_file_differing_only_in_line_endings_shows_where() {
    let (output, summary) = string_values("a=1\nb=2\n", "a=1\r\nb=2\r\n");

    assert!(
        output.contains("differs only in line endings, trailing whitespace or blank lines"),
        "{output}"
    );
    assert!(output.contains("-   \"a=1\\r\""), "{output}");
    assert!(output.contains("+   a=1\n"), "{output}");
    assert_eq!(
        summary,
        "ConfigMap/cm: data differs only in line endings, trailing whitespace or blank lines"
    );
}

#[test]
fn a_trailing_space_is_shown_on_one_line_values() {
    let (output, summary) = string_values("value", "value ");

    assert!(output.contains("-   data: \"value \""), "{output}");
    assert!(output.contains("+   data: value\n"), "{output}");
    assert_eq!(
        summary,
        "ConfigMap/cm: data differs only in line endings, trailing whitespace or blank lines"
    );
}

#[test]
fn a_control_character_is_shown_escaped() {
    let (output, _) = string_values("a\nb\n", "a\x07\nb\n");

    assert!(output.contains("-   \"a\\x07\""), "{output}");
}

/// A byte order mark is not a control character, and a terminal shows it as nothing.
#[test]
fn a_byte_order_mark_is_shown_escaped() {
    let (output, _) = string_values("a\nb\n", "\u{feff}a\nb\n");
    assert!(output.contains("-   \"\\ufeffa\""), "{output}");

    let (output, _) = string_values("value", "\u{feff}value");
    assert!(output.contains("-   data: \"\\ufeffvalue\""), "{output}");
}

#[test]
fn a_missing_final_newline_is_shown() {
    let (output, _) = string_values("a\nb\n", "a\nb");

    assert!(
        output.contains("differs only in line endings, trailing whitespace or blank lines"),
        "{output}"
    );
    assert!(output.contains("+   \"\""), "{output}");
}

/// Each failing object of an `all` assertion under its own name, with the same body a named
/// assertion's diff has, and one legend for all of them.
#[test]
fn an_all_assertion_shows_each_failing_object_under_its_name() {
    let expected = yaml("status:\n  succeeded: 1");
    let failing = vec![
        (
            "a".to_string(),
            match_fields(&expected, &yaml("status:\n  failed: 3")).unwrap_err(),
        ),
        (
            "b".to_string(),
            match_fields(&expected, &yaml("status:\n  succeeded: 0")).unwrap_err(),
        ),
    ];
    let selected = names(&["a", "b", "c", "d", "e"]);

    assert_eq!(
        render_every_diff("Job", "*", None, None, &selected, &failing),
        "Assertion failed: Job/*, 2 of 5 do not match  (- actual, + expected)\n\
         \n\
         Job/a\n  status:\n    -   succeeded: <missing>\n    +   succeeded: 1\n\
         \n\
         Job/b\n  status:\n    -   succeeded: 0\n    +   succeeded: 1\n"
    );
    assert_eq!(
        summarise_every("Job", "*", None, None, &selected, &failing),
        "Job/*: 2 of 5 do not match:\n    \
         Job/a: status.succeeded is <missing>, expected 1\n    \
         Job/b: status.succeeded is 0, expected 1"
    );
}

/// An object with several wrong fields keeps its own list, indented under its line.
#[test]
fn an_all_assertion_summary_indents_an_objects_own_list() {
    let expected = yaml("status:\n  succeeded: 1\n  ready: 0");
    let failing = vec![(
        "a".to_string(),
        match_fields(&expected, &yaml("status:\n  succeeded: 0\n  ready: 1")).unwrap_err(),
    )];

    assert_eq!(
        summarise_every(
            "Job",
            "*[app=x]",
            Some("app=x"),
            None,
            &names(&["a"]),
            &failing
        ),
        "Job/*[app=x]: 1 of 1 do not match:\n    \
         Job/a: 2 fields do not match:\n        \
         status.succeeded is 0, expected 1\n        \
         status.ready is 1, expected 0"
    );
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

/// A wrong count comes first and names what was found, since the diffs of the objects there say
/// nothing about the ones missing.
#[test]
fn an_all_assertion_with_too_few_objects_names_the_ones_found() {
    let selected = names(&["zk-0"]);

    assert_eq!(
        render_every_diff("Pod", "*[app=zk]", Some("app=zk"), Some(3), &selected, &[]),
        "Assertion failed: Pod/*[app=zk], 3 expected, 1 found: Pod/zk-0\n"
    );
    assert_eq!(
        summarise_every("Pod", "*[app=zk]", Some("app=zk"), Some(3), &selected, &[]),
        "Pod/*[app=zk]: 3 expected, 1 found"
    );
}

#[test]
fn an_all_assertion_with_a_wrong_count_still_diffs_the_failing_objects() {
    let expected = yaml("status:\n  phase: Running");
    let failing = vec![(
        "zk-1".to_string(),
        match_fields(&expected, &yaml("status:\n  phase: Pending")).unwrap_err(),
    )];
    let selected = names(&["zk-0", "zk-1"]);

    assert_eq!(
        render_every_diff("Pod", "*", None, Some(3), &selected, &failing),
        "Assertion failed: Pod/*, 3 expected, 2 found: Pod/zk-0, Pod/zk-1\n\
         \n\
         1 of 2 do not match  (- actual, + expected)\n\
         \n\
         Pod/zk-1\n  status:\n    -   phase: Pending\n    +   phase: Running\n"
    );
    assert_eq!(
        summarise_every("Pod", "*", None, Some(3), &selected, &failing),
        "Pod/*: 3 expected, 2 found, and 1 of 2 do not match:\n    \
         Pod/zk-1: status.phase is Pending, expected Running"
    );
}

#[test]
fn an_all_assertion_with_a_count_and_nothing_found_says_so() {
    assert_eq!(
        render_every_diff("Pod", "*", None, Some(3), &[], &[]),
        "Assertion failed: Pod/*, 3 expected, 0 found\n"
    );
}

#[test]
fn an_all_assertion_with_many_too_many_bounds_the_names() {
    let selected: Vec<String> = (0..15).map(|n| format!("p{n:02}")).collect();

    let output = render_every_diff("Pod", "*", None, Some(3), &selected, &[]);

    assert!(
        output.starts_with("Assertion failed: Pod/*, 3 expected, 15 found: Pod/p00, "),
        "{output}"
    );
    assert!(output.ends_with("Pod/p09 and 5 others\n"), "{output}");
}

/// With a count of 0 the objects left over are the failure, so the summary names them as well.
#[test]
fn an_all_assertion_with_a_count_of_zero_lists_what_is_left() {
    let selected = names(&[
        "broker-default",
        "router-default (terminating, deletionTimestamp t)",
    ]);

    assert_eq!(
        render_every_diff(
            "StatefulSet",
            "*[g=default]",
            Some("g=default"),
            Some(0),
            &selected,
            &[]
        ),
        "Assertion failed: StatefulSet/*[g=default], 0 expected, 2 found:\n  \
         StatefulSet/broker-default\n  \
         StatefulSet/router-default (terminating, deletionTimestamp t)\n"
    );
    assert_eq!(
        summarise_every(
            "StatefulSet",
            "*[g=default]",
            Some("g=default"),
            Some(0),
            &selected,
            &[]
        ),
        "StatefulSet/*[g=default]: 0 expected, 2 found: StatefulSet/broker-default, \
         StatefulSet/router-default (terminating, deletionTimestamp t)"
    );
}

#[test]
fn an_all_assertion_with_a_count_of_zero_bounds_the_list() {
    let selected: Vec<String> = (0..15).map(|n| format!("p{n:02}")).collect();

    let output = render_every_diff("Pod", "*", None, Some(0), &selected, &[]);

    assert!(output.contains("  Pod/p09\n  and 5 others\n"), "{output}");
    assert!(!output.contains("p10"), "{output}");
}

/// A mapping holding a script is the usual missing Vector transform. In flow syntax its `source:`
/// is one escaped line of thousands of characters, so the diff prints it as YAML blocks, with the
/// script as a `|` literal and as many lines as a whole-file diff shows.
#[test]
fn a_missing_mapping_holding_a_multi_line_string_reads_as_a_block() {
    let script = (0..30).fold(String::new(), |mut acc, n| {
        let _ = writeln!(acc, "        .field_{n} = \"value\"");
        acc
    });
    let expected = yaml(&format!(
        "transforms:\n  processed:\n    inputs: [files]\n    type: remap\n    source: |\n        raw_message = string!(.message)\n\n{script}"
    ));
    let actual = yaml("transforms: {}");
    let diff = match_fields(&expected, &actual).unwrap_err();

    let output = render_diff("ConfigMap", "vector", &diff);
    assert!(
        output.contains(
            "    processed:\n\
             \x20     -   <missing>\n\
             \x20     +   inputs: [files]\n\
             \x20     +   type: remap\n\
             \x20     +   source: |\n\
             \x20     +     raw_message = string!(.message)\n\
             \x20     +\n\
             \x20     +     .field_0 = \"value\"\n"
        ),
        "{output}"
    );
    assert!(output.contains("+   ... 15 more line(s)\n"), "{output}");
    for line in output.lines() {
        assert!(line.len() < 100, "{} characters: {line}", line.len());
    }
    assert_eq!(
        summarise_diff("ConfigMap", "vector", &diff),
        "ConfigMap/vector: transforms.processed is <missing>, expected {inputs: [files], type: remap, source: \"…"
    );
}

/// The shape of a config file an operator stopped writing some lines to, the commonest drift.
#[test]
fn values_that_clip_identically_name_the_first_missing_line() {
    let shared = "listen.port=8080\nlisten.host=0.0.0.0";
    let expected = yaml(&format!(
        "data:\n  app.properties: |\n    {}",
        format!("{shared}\nadmin.port=8081\nadmin.host=0.0.0.0").replace('\n', "\n    ")
    ));
    let actual = yaml(&format!(
        "data:\n  app.properties: |\n    {}",
        shared.replace('\n', "\n    ")
    ));

    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(
        summarise_diff("ConfigMap", "config", &diff),
        "ConfigMap/config: data.\"app.properties\" lacks 2 expected lines, first: admin.port=8081"
    );
}

/// A single line past the clip width, differing only past it: both quotes would read alike.
#[test]
fn a_long_line_differing_past_the_clip_names_the_column() {
    let prefix = "jvm.options=-Xmx512m -XX:+UseG1GC -Dlisten.port=";
    let expected = yaml(&format!("data:\n  app.properties: \"{prefix}8080\""));
    let actual = yaml(&format!("data:\n  app.properties: \"{prefix}8081\""));

    let diff = match_fields(&expected, &actual).unwrap_err();
    let summary = summarise_diff("ConfigMap", "config", &diff);
    assert_eq!(
        summary,
        "ConfigMap/config: data.\"app.properties\" differs at column 52: …Dlisten.port=8081, \
         expected …Dlisten.port=8080"
    );
}

#[test]
fn a_long_line_inside_a_multi_line_value_names_the_column() {
    let prefix = "jvm.options=-Xmx512m -XX:+UseG1GC -Dlisten.port=";
    let expected = yaml(&format!(
        "data:\n  app.properties: |\n    a=1\n    {prefix}8080"
    ));
    let actual = yaml(&format!(
        "data:\n  app.properties: |\n    a=1\n    {prefix}8081"
    ));

    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(
        summarise_diff("ConfigMap", "config", &diff),
        "ConfigMap/config: data.\"app.properties\" has a line that differs at column 52: \
         …Dlisten.port=8081, expected …Dlisten.port=8080"
    );
}

/// A `$jig/sameAs` mismatch shows the value it was to equal and the path it came from, so the
/// reader does not have to look the other field up.
#[test]
fn a_same_as_mismatch_shows_the_other_value_and_its_path() {
    let expected = yaml("status:\n  readyReplicas: {$jig/sameAs: spec.replicas}");
    let actual = yaml("spec:\n  replicas: 3\nstatus:\n  readyReplicas: 2");
    let diff = match_fields(&expected, &actual).unwrap_err();

    assert_eq!(
        render_diff("StatefulSet", "zk", &diff),
        "Assertion failed: StatefulSet/zk  (- actual, + expected)\n\n  \
         status:\n    \
         -   readyReplicas: 2\n    \
         +   readyReplicas: 3   (spec.replicas)\n"
    );
    assert_eq!(
        summarise_diff("StatefulSet", "zk", &diff),
        "StatefulSet/zk: status.readyReplicas is 2, expected 3   (spec.replicas)"
    );
}

/// A field the StatefulSet leaves out while nothing is ready still shows what it should have been.
#[test]
fn a_same_as_on_a_missing_field_shows_the_other_value() {
    let expected = yaml("status:\n  readyReplicas: {$jig/sameAs: spec.replicas}");
    let actual = yaml("spec:\n  replicas: 3\nstatus:\n  replicas: 3");
    let rendered = render_diff(
        "StatefulSet",
        "zk",
        &match_fields(&expected, &actual).unwrap_err(),
    );

    assert!(
        rendered.contains("-   readyReplicas: <missing>"),
        "{rendered}"
    );
    assert!(
        rendered.contains("+   readyReplicas: 3   (spec.replicas)"),
        "{rendered}"
    );
}

/// The other field being missing is said as such, with the levels that are there.
#[test]
fn a_same_as_whose_path_is_missing_says_so() {
    let expected = yaml("status:\n  readyReplicas: {$jig/sameAs: spec.replicas}");
    let actual = yaml("spec:\n  selector: {}\nstatus:\n  readyReplicas: 2");
    let rendered = render_diff(
        "StatefulSet",
        "zk",
        &match_fields(&expected, &actual).unwrap_err(),
    );

    assert!(
        rendered.contains("+   readyReplicas: <missing>   (spec.replicas: no 'spec.replicas'"),
        "{rendered}"
    );
}

/// A key that should be absent shows its live value against `<absent>`.
#[test]
fn an_absent_mismatch_shows_the_value_that_is_there() {
    let expected = yaml("metadata:\n  finalizers: {$jig/absent: true}");
    let actual = yaml("metadata:\n  finalizers: [kafka.stackable.tech/topic]");
    let rendered = render_diff(
        "KafkaTopic",
        "orders",
        &match_fields(&expected, &actual).unwrap_err(),
    );

    assert!(
        rendered.contains("-   finalizers: [kafka.stackable.tech/topic]"),
        "{rendered}"
    );
    assert!(rendered.contains("+   finalizers: <absent>"), "{rendered}");
}

/// A positional list is matched whole, so a live element past the declared ones is reported by its
/// index and value, and an element the live list lacks reads as missing.
#[test]
fn a_positional_list_of_the_wrong_length_names_each_extra_or_missing_element() {
    let expected = yaml("rules:\n  - verbs: [get]\n    resources: [pods, secrets]");
    let actual = yaml("rules:\n  - verbs: [get, list, delete]\n    resources: [pods]");
    let diff = match_fields(&expected, &actual).unwrap_err();

    let rendered = render_diff("Role", "reader", &diff);
    assert_eq!(
        rendered,
        "Assertion failed: Role/reader  (- actual, + expected)\n\n\
         \x20 rules[0]:\n\
         \x20   -   verbs[1]: list\n\
         \x20   +   verbs[1]: <absent>\n\
         \x20   -   verbs[2]: delete\n\
         \x20   +   verbs[2]: <absent>\n\
         \x20   -   resources[1]: <missing>\n\
         \x20   +   resources[1]: secrets\n"
    );
    assert_eq!(
        summarise_diff("Role", "reader", &diff),
        "Role/reader: 3 fields do not match:\n    \
         rules[0].verbs[1] is list, expected <absent>\n    \
         rules[0].verbs[2] is delete, expected <absent>\n    \
         rules[0].resources[1] is <missing>, expected secrets"
    );
}

/// A JSON body whose top level is a list: the index is the path, and an element past the declared
/// ones reads as one the assertion did not allow.
#[test]
fn a_json_list_body_of_the_wrong_length_names_the_extra_element() {
    let expected = yaml("body:\n  $jig/json:\n    - name: a\n      attempts: [{completed: true}]");
    let actual =
        yaml(r#"body: '[{"name": "a", "attempts": [{"completed": false}]}, {"name": "b"}]'"#);
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(
        summarise_diff("GET", "/api/v1/applications", &diff),
        "GET//api/v1/applications: 2 fields do not match:\n    \
         body[0].attempts[0].completed is false, expected true\n    \
         body[1] is {name: b}, expected <absent>"
    );
}

/// A numeric matcher's claim goes on the + line as a comparison, so `+ 3` cannot be misread as the
/// value that was wanted exactly.
#[test]
fn a_failed_numeric_matcher_renders_as_a_comparison() {
    let expected =
        yaml("status:\n  readyReplicas: {$jig/ge: 3}\n  memory: {$jig/between: [1Gi, 2Gi]}");
    let actual = yaml("status:\n  readyReplicas: 1\n  memory: 512Mi");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(
        render_diff("StatefulSet", "zk", &diff),
        "Assertion failed: StatefulSet/zk  (- actual, + expected)\n\n  status:\n    -   readyReplicas: 1\n    +   readyReplicas: >= 3\n    -   memory: 512Mi\n    +   memory: between 1Gi and 2Gi\n"
    );
}

/// A failed `$jig/metric` shows each claim under the metric's name, beside the samples of that
/// name the body has, rather than the whole body.
#[test]
fn a_failed_metric_renders_the_samples_of_its_name() {
    let expected = yaml(
        "body:\n  $jig/metric:\n    - {name: requests_total, labels: {request: Metadata}, value: {$jig/ge: 1}}\n    - {name: up}",
    );
    let body = "# HELP requests_total Requests\nrequests_total{request=\"Metadata\"} 0\nrequests_total{request=\"Produce\"} 4\n";
    let actual = Value::Mapping(
        [("body".into(), Value::String(body.into()))]
            .into_iter()
            .collect(),
    );
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(
        render_diff("Response", "metrics", &diff),
        "Assertion failed: Response/metrics  (- actual, + expected)\n\n  body:\n    -   requests_total: {request=\"Metadata\"} 0, {request=\"Produce\"} 4\n    +   requests_total: {request=\"Metadata\"} >= 1\n    -   up: <missing> among 2 samples\n    +   up: a sample\n"
    );
}
