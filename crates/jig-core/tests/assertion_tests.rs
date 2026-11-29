use jig_core::assertion::match_fields;
use rstest::rstest;
use yaml_serde::Value;

fn yaml(s: &str) -> Value {
    yaml_serde::from_str(s).expect("the fixture must be valid")
}

#[test]
fn undeclared_fields_are_ignored_by_default() {
    let expected = yaml("status:\n  readyReplicas: 2\n  replicas: 2");
    let actual = yaml("status:\n  readyReplicas: 2\n  replicas: 2\n  extra: ignored");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn mismatch_returns_diff() {
    let expected = yaml("status:\n  readyReplicas: 2");
    let actual = yaml("status:\n  readyReplicas: 1");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert!(!diff.mismatches.is_empty());
    assert_eq!(diff.mismatches[0].path(), "status.readyReplicas");
}

#[test]
fn missing_field_returns_diff() {
    let expected = yaml("status:\n  readyReplicas: 2");
    let actual = yaml("status:\n  replicas: 2");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches[0].path(), "status.readyReplicas");
}

#[test]
fn nested_objects_matched_recursively() {
    let expected = yaml("spec:\n  config:\n    replicas: 3");
    let actual = yaml("spec:\n  config:\n    replicas: 3\n    other: value");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn top_level_scalar_match() {
    let expected = yaml("replicas: 2");
    let actual = yaml("replicas: 2");
    assert!(match_fields(&expected, &actual).is_ok());
}

// `$jig/exact: true` inside a mapping makes that mapping an exact match. This is what upstream ZK
// smoke/14-assert.yaml.j2 hand-rolls in 647 lines of shell, because kuttl cannot say "this map,
// exactly".

#[test]
fn exact_reports_undeclared_keys() {
    let expected = yaml("data:\n  $jig/exact: true\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"1\"\n  b: \"2\"");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "data.b");
    assert_eq!(diff.mismatches[0].expected, "<absent>");
    assert_eq!(diff.mismatches[0].actual, "2");
}

#[test]
fn exact_passes_when_the_map_matches_completely() {
    let expected = yaml("data:\n  $jig/exact: true\n  a: \"1\"\n  b: \"2\"");
    let actual = yaml("data:\n  b: \"2\"\n  a: \"1\"");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn exact_sentinel_is_not_itself_asserted() {
    // The live object never carries `$jig/exact`, so treating it as a declared key would make
    // every exact assertion fail with a missing-key diff.
    let expected = yaml("data:\n  $jig/exact: true\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"1\"");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn exact_still_reports_value_mismatches() {
    let expected = yaml("data:\n  $jig/exact: true\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"999\"");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "data.a");
    assert_eq!(diff.mismatches[0].actual, "999");
}

#[test]
fn exact_still_reports_missing_keys() {
    let expected = yaml("data:\n  $jig/exact: true\n  a: \"1\"\n  b: \"2\"");
    let actual = yaml("data:\n  a: \"1\"");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "data.b");
    assert_eq!(diff.mismatches[0].actual, "<missing>");
}

#[test]
fn exact_is_scoped_to_the_mapping_it_appears_in() {
    // Sibling maps stay subset. Inheriting exactness downward would make `metadata` unusable,
    // since it carries uid and resourceVersion nobody declares.
    let expected = yaml("data:\n  $jig/exact: true\n  a: \"1\"\nmetadata:\n  name: foo");
    let actual = yaml("data:\n  a: \"1\"\nmetadata:\n  name: foo\n  uid: abc-123");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn exact_does_not_inherit_into_nested_maps() {
    let expected = yaml("spec:\n  $jig/exact: true\n  config:\n    a: \"1\"");
    let actual = yaml("spec:\n  config:\n    a: \"1\"\n    undeclared: \"x\"");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn nested_map_can_opt_into_exact_independently() {
    let expected = yaml("spec:\n  config:\n    $jig/exact: true\n    a: \"1\"");
    let actual = yaml("spec:\n  config:\n    a: \"1\"\n    undeclared: \"x\"");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "spec.config.undeclared");
}

#[test]
fn exact_false_is_the_default_subset_behaviour() {
    let expected = yaml("data:\n  $jig/exact: false\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"1\"\n  b: \"2\"");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn exact_reports_every_undeclared_key_not_just_the_first() {
    let expected = yaml("data:\n  $jig/exact: true\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"1\"\n  b: \"2\"\n  c: \"3\"");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let mut paths: Vec<String> = diff
        .mismatches
        .iter()
        .map(jig_core::assertion::Mismatch::path)
        .collect();
    paths.sort();
    assert_eq!(paths, vec!["data.b", "data.c"]);
}

// `$jig/regex` replaces a value rather than flagging a mapping, so it is written as the value's
// only key: `ZOOKEEPER_CHROOT: {$jig/regex: '...'}`. It exists because under `$jig/exact` you
// cannot simply omit a key whose value is only knowable at run time.

#[test]
fn regex_matches_a_value_only_knowable_at_run_time() {
    // The 14-assert case: the discovery ConfigMap carries the ZookeeperZnode's uid.
    let expected = yaml("data:\n  ZOOKEEPER_CHROOT: {$jig/regex: '^/znode-[0-9a-f-]+$'}");
    let actual = yaml("data:\n  ZOOKEEPER_CHROOT: /znode-8f3c1e2a-4b7d-11ef-9c2a-0242ac110002");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn regex_mismatch_reports_the_pattern_as_a_pattern() {
    // The diff has to distinguish "you declared this pattern" from "you declared this literal",
    // or a failing regex reads as a plain string mismatch against nonsense.
    let expected = yaml("data:\n  ZOOKEEPER_CHROOT: {$jig/regex: '^/znode-[0-9a-f-]+$'}");
    let actual = yaml("data:\n  ZOOKEEPER_CHROOT: /wrong");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "data.ZOOKEEPER_CHROOT");
    assert_eq!(diff.mismatches[0].actual, "/wrong");
    assert_eq!(
        diff.mismatches[0].expected, "=~ ^/znode-[0-9a-f-]+$",
        "the pattern should be marked as one, not printed as an expected literal"
    );
}

#[test]
fn regex_must_match_the_whole_value_not_a_substring() {
    // Deliberate: a searching regex is how an assertion under-constrains by accident. Upstream's ZK
    // health check asserts the string `quorum_size` is *present* in the metrics and never reads the
    // value, which is the same bug one layer up.
    let expected = yaml("data:\n  mode: {$jig/regex: 'leader'}");
    let actual = yaml("data:\n  mode: standalone-leader-ish");
    assert!(
        match_fields(&expected, &actual).is_err(),
        "an unanchored pattern must not pass on a substring"
    );
}

#[test]
fn regex_survives_exact_matching() {
    // The real 14-assert shape: an exact map where one value is a pattern. The matcher must not be
    // mistaken for a declared key, and must not make the key look undeclared either.
    let expected = yaml(
        "data:\n  $jig/exact: true\n  ZOOKEEPER: test-zk-server\n  ZOOKEEPER_CHROOT: {$jig/regex: '^/znode-[0-9a-f-]+$'}",
    );
    let actual =
        yaml("data:\n  ZOOKEEPER: test-zk-server\n  ZOOKEEPER_CHROOT: /znode-8f3c1e2a-4b7d");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn regex_against_a_non_scalar_does_not_pass() {
    // A pattern cannot say anything about a mapping. Passing would be a false pass, which is the
    // one direction that must never happen.
    let expected = yaml("data:\n  key: {$jig/regex: '.*'}");
    let actual = yaml("data:\n  key:\n    nested: value");
    assert!(match_fields(&expected, &actual).is_err());
}

#[test]
fn regex_matches_a_number_by_its_text() {
    let expected = yaml("status:\n  replicas: {$jig/regex: '^[0-9]+$'}");
    let actual = yaml("status:\n  replicas: 3");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn regex_on_a_missing_key_still_reports_missing() {
    let expected = yaml("data:\n  absent_key: {$jig/regex: '.*'}");
    let actual = yaml("data:\n  other: value");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "data.absent_key");
    assert_eq!(diff.mismatches[0].actual, "<missing>");
}

// `$jig/contains` is the literal search `$jig/regex` refuses to be: a presence check on a metrics
// body or a refusal message, written without `(?s).*` around it.

#[test]
fn contains_matches_a_fixed_substring() {
    let expected = yaml("data:\n  body: {$jig/contains: 'zk_server_state follower'}");
    let actual = yaml(
        "data:\n  body: \"zk_version 3.9.4\\nzk_server_state follower\\nzk_znode_count 5\\n\"",
    );
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn contains_reads_its_text_literally() {
    // `.` and `[` mean nothing: a regex reading would pass `indices:data/read/search` here.
    let expected =
        yaml("data:\n  body: {$jig/contains: 'no permissions for [indices:data/read/search]'}");
    let matching =
        yaml("data:\n  body: 'error: no permissions for [indices:data/read/search] and User'");
    assert!(match_fields(&expected, &matching).is_ok());

    let expected = yaml("data:\n  body: {$jig/contains: 'a.c'}");
    let actual = yaml("data:\n  body: abc");
    assert!(match_fields(&expected, &actual).is_err());
}

#[test]
fn contains_reports_the_text_it_wanted() {
    let expected = yaml("data:\n  mode: {$jig/contains: leader}");
    let actual = yaml("data:\n  mode: standalone");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].expected, "contains \"leader\"");
    assert_eq!(diff.mismatches[0].actual, "standalone");
}

/// The same choice `$jig/regex` makes: a scalar is matched as its text.
#[test]
fn contains_matches_a_scalar_by_its_text() {
    let expected = yaml("port: {$jig/contains: '44'}");
    assert!(match_fields(&expected, &yaml("port: 8443")).is_ok());
    let expected = yaml("enabled: {$jig/contains: ru}");
    assert!(match_fields(&expected, &yaml("enabled: true")).is_ok());
}

#[rstest]
#[case::mapping("key:\n  nested: value")]
#[case::list("key: [value]")]
#[case::null("key: null")]
fn contains_against_a_non_scalar_does_not_pass(#[case] actual: &str) {
    // `value` is in the YAML of each, so a match against its rendering would be a false pass.
    let expected = yaml("key: {$jig/contains: value}");
    let diff = match_fields(&expected, &yaml(actual)).unwrap_err();
    assert_eq!(diff.mismatches[0].expected, "contains \"value\"");
}

#[test]
fn contains_on_a_missing_key_reports_missing() {
    let expected = yaml("data:\n  absent_key: {$jig/contains: x}");
    let actual = yaml("data:\n  other: x");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches[0].actual, "<missing>");
    assert_eq!(diff.mismatches[0].expected, "contains \"x\"");
}

#[test]
fn contains_works_inside_an_embedded_document() {
    let expected =
        yaml("body:\n  $jig/json:\n    error:\n      reason: {$jig/contains: 'no permissions'}");
    let passing =
        yaml("body: '{\"error\": {\"reason\": \"no permissions for [indices:data/read]\"}}'");
    assert!(match_fields(&expected, &passing).is_ok());
    let failing = yaml("body: '{\"error\": {\"reason\": \"index not found\"}}'");
    let diff = match_fields(&expected, &failing).unwrap_err();
    assert_eq!(diff.mismatches[0].path(), "body.error.reason");
}

#[test]
fn contains_selects_the_text_of_an_xml_element() {
    // A matcher on the right of a selector means the element's text, not its children.
    let expected = yaml(
        "$jig/xml:\n  configuration:\n    property[name=fs.defaultFS]:\n      value: {$jig/contains: '://hdfs'}",
    );
    let actual = Value::String(
        "<configuration><property><name>fs.defaultFS</name><value>hdfs://hdfs</value></property></configuration>".into(),
    );
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn ignores_metadata_labels_assertion_label() {
    let expected = yaml(
        "metadata:\n  name: foo\n  labels:\n    jig.stackable.tech/assertion: \"true\"\nstatus:\n  replicas: 1",
    );
    let actual = yaml("metadata:\n  name: foo\nstatus:\n  replicas: 1");
    assert!(match_fields(&expected, &actual).is_ok());
}

// Matching lists by key rather than position. Which field identifies an element is read from the
// Kubernetes schema by the caller and passed in — `env` by name, `ports` by containerPort+protocol,
// `volumeMounts` by mountPath — so there is no per-kind table here and no guessing.

use jig_core::assertion::{ListKeys, match_fields_with_keys};

fn keys(pairs: &[(&str, &[&str])]) -> ListKeys {
    pairs
        .iter()
        .map(|(path, ks)| {
            (
                path.to_string(),
                ks.iter().map(std::string::ToString::to_string).collect(),
            )
        })
        .collect()
}

#[test]
fn an_env_var_is_found_by_name_not_position() {
    // The case that keeps `check-overrides` in shell: the operator emits MYID_OFFSET into the same
    // array, so the var under test is never at a fixed index.
    let expected = yaml("env:\n  - name: COMMON_VAR\n    value: group-value");
    let actual = yaml(
        "env:\n  - name: MYID_OFFSET\n    value: \"10\"\n  - name: COMMON_VAR\n    value: group-value",
    );
    let k = keys(&[("env", &["name"])]);
    assert!(match_fields_with_keys(&expected, &actual, &k).is_ok());
}

#[test]
fn reordering_a_keyed_list_does_not_break_the_assertion() {
    let expected = yaml("env:\n  - name: A\n    value: one\n  - name: B\n    value: two");
    let actual = yaml("env:\n  - name: B\n    value: two\n  - name: A\n    value: one");
    let k = keys(&[("env", &["name"])]);
    assert!(match_fields_with_keys(&expected, &actual, &k).is_ok());
}

#[test]
fn a_wrong_value_is_still_caught_when_matching_by_key() {
    // The control: without this, matching by key could pass by finding nothing to compare.
    let expected = yaml("env:\n  - name: A\n    value: one");
    let actual = yaml("env:\n  - name: B\n    value: two\n  - name: A\n    value: WRONG");
    let k = keys(&[("env", &["name"])]);
    let diff = match_fields_with_keys(&expected, &actual, &k).unwrap_err();
    assert_eq!(diff.mismatches[0].actual, "WRONG");
}

#[test]
fn a_missing_element_is_reported_by_its_key_not_an_index() {
    let expected = yaml("env:\n  - name: ABSENT\n    value: x");
    let actual = yaml("env:\n  - name: A\n    value: one");
    let k = keys(&[("env", &["name"])]);
    let diff = match_fields_with_keys(&expected, &actual, &k).unwrap_err();
    let path = diff.mismatches[0].path();
    assert!(
        path.contains("ABSENT"),
        "the path should name the element, since its index is meaningless: {path}"
    );
}

#[test]
fn a_list_needing_two_keys_matches_on_both() {
    // ports is keyed on containerPort *and* protocol, so a single-key rule picks the wrong element.
    let expected = yaml("ports:\n  - containerPort: 2181\n    protocol: UDP\n    name: udp-port");
    let actual = yaml(
        "ports:\n  - containerPort: 2181\n    protocol: TCP\n    name: tcp-port\n  - containerPort: 2181\n    protocol: UDP\n    name: udp-port",
    );
    let k = keys(&[("ports", &["containerPort", "protocol"])]);
    assert!(match_fields_with_keys(&expected, &actual, &k).is_ok());
}

#[test]
fn a_list_with_no_declared_keys_is_positional() {
    let expected = yaml("command:\n  - sh\n  - -c");
    let swapped = yaml("command:\n  - -c\n  - sh");
    assert!(match_fields_with_keys(&expected, &swapped, &ListKeys::new()).is_err());
}

#[rstest]
#[case::equal("[sh, -c, echo hi]", true)]
#[case::longer_live("[sh, -c, echo hi, extra]", false)]
#[case::shorter_live("[sh, -c]", false)]
#[case::empty_live("[]", false)]
fn a_positional_list_has_to_match_whole(#[case] live: &str, #[case] passes: bool) {
    let expected = yaml("command: [sh, -c, echo hi]");
    let actual = yaml(&format!("command: {live}"));
    assert_eq!(
        match_fields_with_keys(&expected, &actual, &ListKeys::new()).is_ok(),
        passes,
        "{live}"
    );
}

#[test]
fn an_empty_positional_list_requires_an_empty_live_list() {
    let expected = yaml("finalizers: []");
    assert!(match_fields(&expected, &yaml("finalizers: []")).is_ok());
    assert!(match_fields(&expected, &yaml("finalizers: [kafka.stackable.tech/topic]")).is_err());
}

/// An empty list declares no element to find by key, so it is the whole list, and says there are
/// none.
#[test]
fn an_empty_keyed_list_requires_an_empty_live_list() {
    let expected = yaml("env: []");
    let k = keys(&[("env", &["name"])]);
    assert!(match_fields_with_keys(&expected, &yaml("env: []"), &k).is_ok());
    let diff = match_fields_with_keys(&expected, &yaml("env:\n  - name: A\n    value: one"), &k)
        .unwrap_err();
    assert_eq!(diff.mismatches[0].path(), "env[0]");
}

#[test]
fn each_extra_element_of_a_positional_list_is_a_mismatch() {
    let expected = yaml("rules:\n  - verbs: [get]");
    let actual = yaml("rules:\n  - verbs: [get, list, delete]\n  - verbs: ['*']");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let found: Vec<(String, &str, &str)> = diff
        .mismatches
        .iter()
        .map(|m| (m.path(), m.actual.as_str(), m.expected.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            ("rules[0].verbs[1]".to_string(), "list", "<absent>"),
            ("rules[0].verbs[2]".to_string(), "delete", "<absent>"),
            ("rules[1]".to_string(), r#"{verbs: ["*"]}"#, "<absent>"),
        ]
    );
}

#[test]
fn a_keyed_list_stays_partial() {
    let expected = yaml("env:\n  - name: B\n    value: two");
    let actual = yaml(
        "env:\n  - name: A\n    value: one\n  - name: B\n    value: two\n  - name: C\n    value: three",
    );
    let k = keys(&[("env", &["name"])]);
    assert!(match_fields_with_keys(&expected, &actual, &k).is_ok());
}

#[test]
fn a_keyed_list_declared_without_its_keys_is_matched_whole() {
    // Without the key on every element the list falls back to position, and so to the whole list.
    let expected = yaml("ownerReferences:\n  - kind: ZookeeperCluster\n    name: test-zk");
    let actual = yaml(
        "ownerReferences:\n  - kind: ZookeeperCluster\n    name: test-zk\n    uid: a\n  - kind: Other\n    name: intruder\n    uid: b",
    );
    let k = keys(&[("ownerReferences", &["uid"])]);
    assert!(match_fields_with_keys(&expected, &actual, &k).is_err());
}

#[test]
fn a_selector_reaches_into_a_list_without_matching_it_whole() {
    let expected = yaml("conditions[type=Available]:\n  status: \"True\"");
    let actual = yaml(
        "conditions:\n  - type: Available\n    status: \"True\"\n  - type: Degraded\n    status: \"False\"",
    );
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn exact_on_the_parent_does_not_change_how_a_list_is_matched() {
    // `$jig/exact` is about keys. The list under it is whole because it is positional, with or
    // without the flag, and a keyed one stays partial under it.
    let live = "spec:\n  args: [a, b]\n  env:\n    - name: A\n    - name: B";
    let k = keys(&[("spec.env", &["name"])]);
    for exact in ["", "  $jig/exact: true\n"] {
        let whole = yaml(&format!(
            "spec:\n{exact}  args: [a, b]\n  env:\n    - name: B"
        ));
        assert!(
            match_fields_with_keys(&whole, &yaml(live), &k).is_ok(),
            "{exact}"
        );
        let prefix = yaml(&format!("spec:\n{exact}  args: [a]\n  env:\n    - name: B"));
        assert!(
            match_fields_with_keys(&prefix, &yaml(live), &k).is_err(),
            "{exact}"
        );
    }
}

#[test]
fn a_list_inside_an_embedded_document_is_matched_whole() {
    let expected = yaml(
        "data:\n  vector.yaml:\n    $jig/yaml:\n      sinks:\n        out:\n          inputs: [a]",
    );
    let actual = yaml("data:\n  vector.yaml: |\n    sinks:\n      out:\n        inputs: [a, b]");
    assert!(match_fields(&expected, &actual).is_err());
}

#[test]
fn keys_are_looked_up_by_path_with_indices_removed() {
    // The schema says `spec.template.spec.containers.env`; the document path runs through an index.
    let expected = yaml(
        "spec:\n  template:\n    spec:\n      containers:\n        - name: zookeeper\n          env:\n            - name: WANTED\n              value: yes-please",
    );
    let actual = yaml(
        "spec:\n  template:\n    spec:\n      containers:\n        - name: vector\n          env: []\n        - name: zookeeper\n          env:\n            - name: OTHER\n              value: x\n            - name: WANTED\n              value: yes-please",
    );
    let k = keys(&[
        ("spec.template.spec.containers", &["name"]),
        ("spec.template.spec.containers.env", &["name"]),
    ]);
    assert!(match_fields_with_keys(&expected, &actual, &k).is_ok());
}

#[test]
fn a_list_whose_key_the_assertion_omits_stays_positional() {
    // Real and load-bearing: `metadata.ownerReferences` is keyed by `uid` in the schema, and every
    // assertion in the suite omits the uid on purpose because it is random per install. Keying on a
    // field the assertion never declares means the element can never be found, so the assertion
    // polls to its deadline instead of matching — a ten minute timeout, not a failure.
    let expected = yaml(
        "ownerReferences:\n  - kind: ZookeeperCluster\n    name: test-zk\n    controller: true",
    );
    let actual = yaml(
        "ownerReferences:\n  - kind: ZookeeperCluster\n    name: test-zk\n    controller: true\n    uid: 8f3c-random",
    );
    let k = keys(&[("ownerReferences", &["uid"])]);
    assert!(
        match_fields_with_keys(&expected, &actual, &k).is_ok(),
        "an assertion that does not declare the key must fall back to position"
    );
}

#[test]
fn one_element_missing_its_key_makes_the_whole_list_positional() {
    // All-or-nothing rather than per-element, so the rule is one sentence: to match by key, declare
    // the key on every element you assert.
    let expected = yaml("env:\n  - name: A\n    value: one\n  - value: two");
    let actual = yaml("env:\n  - name: A\n    value: one\n  - name: B\n    value: two");
    let k = keys(&[("env", &["name"])]);
    assert!(match_fields_with_keys(&expected, &actual, &k).is_ok());
}

// --- `$jig/lines` -------------------------------------------------------------------------------
//
// The claim it exists for: a handful of lines in a generated config file are the assertion and the
// rest moves with the product. Every use of it before it existed was a regex, and two of those went
// wrong on the first attempt — the escaping and the newline handling are fiddly in exactly the way
// a list of strings is not.

fn jvm_config() -> yaml_serde::Value {
    yaml_serde::from_str(
        "data:\n  jvm.config: |\n    -server\n    # Heap settings\n    -Xms3276m\n    -Xmx3276m\n    -XX:+UseG1GC\n",
    )
    .expect("the fixture must be valid")
}

#[test]
fn declared_lines_are_found_wherever_they_are_in_the_file() {
    // Declared in the opposite order to the file, and not adjacent to each other. Neither is part
    // of the claim, and the regex spelling of this accidentally required both.
    let expected: yaml_serde::Value = yaml_serde::from_str(
        "data:\n  jvm.config:\n    $jig/lines: [\"-XX:+UseG1GC\", \"-Xms3276m\"]\n",
    )
    .unwrap();

    assert!(match_fields(&expected, &jvm_config()).is_ok());
}

#[test]
fn a_line_that_is_not_there_is_reported_with_the_one_the_file_has_instead() {
    // The overwhelmingly common failure is the right key with the wrong value, so naming the near
    // miss is the difference between "something is missing" and a diagnosis.
    let expected: yaml_serde::Value =
        yaml_serde::from_str("data:\n  jvm.config:\n    $jig/lines: [\"-Xmx4096m\"]\n").unwrap();

    let diff = match_fields(&expected, &jvm_config()).unwrap_err();
    let rendered = diff.to_string();
    assert!(rendered.contains("-Xmx4096m"), "{rendered}");
    assert!(
        rendered.contains("-Xmx3276m"),
        "the near miss is the whole point of the failure message: {rendered}"
    );
}

#[test]
fn a_substring_is_not_a_line() {
    // The trap `$jig/regex` was anchored to avoid, in the other spelling: `-Xmx3276` appears inside
    // the file and asserting it must not pass, or the matcher under-constrains exactly the way
    // upstream's `grep quorum_size` does.
    let expected: yaml_serde::Value =
        yaml_serde::from_str("data:\n  jvm.config:\n    $jig/lines: [\"-Xmx3276\"]\n").unwrap();

    assert!(match_fields(&expected, &jvm_config()).is_err());
}

#[test]
fn trailing_whitespace_in_the_file_does_not_hide_a_line() {
    // Invisible in a generated config and would otherwise produce a failure nobody can read.
    let actual: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf: \"alpha   \\nbeta\\n\"\n").unwrap();
    let expected: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf:\n    $jig/lines: [\"alpha\"]\n").unwrap();

    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn leading_whitespace_is_part_of_the_line() {
    // Indentation is meaningful in a YAML or XML file embedded in a ConfigMap, so it is not trimmed.
    let actual: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf: \"  indented\\n\"\n").unwrap();
    let expected: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf:\n    $jig/lines: [\"indented\"]\n").unwrap();

    assert!(match_fields(&expected, &actual).is_err());
}

#[test]
fn a_one_character_difference_in_the_middle_is_still_found() {
    // The case a prefix heuristic misses, and the one where seeing the near miss matters most.
    let actual: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf: \"-Xmx3276m\\n\"\n").unwrap();
    let expected: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf:\n    $jig/lines: [\"-Xms3276m\"]\n").unwrap();

    let rendered = match_fields(&expected, &actual).unwrap_err().to_string();
    assert!(rendered.contains("-Xmx3276m"), "{rendered}");
}

#[test]
fn a_short_line_with_the_same_key_is_a_near_miss() {
    // Trino's `log.properties` sets the root level as `=error`: the value is most of the line, so
    // the two share one character and the affix measure alone finds nothing.
    let actual: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf: \"io.trino=info\\n=warn\\n\"\n").unwrap();
    let expected: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf:\n    $jig/lines: [\"=error\"]\n").unwrap();

    let rendered = match_fields(&expected, &actual).unwrap_err().to_string();
    assert!(rendered.contains("\"=warn\""), "{rendered}");
}

#[test]
fn a_line_with_another_key_is_not_a_near_miss() {
    // The key has to match: sharing the `=` is not enough.
    let actual: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf: \"io.trino=warn\\n\"\n").unwrap();
    let expected: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf:\n    $jig/lines: [\"=error\"]\n").unwrap();

    let rendered = match_fields(&expected, &actual).unwrap_err().to_string();
    assert!(rendered.contains("<no similar line>"), "{rendered}");
}

#[test]
fn a_key_several_lines_share_is_not_a_near_miss() {
    // `--conf` is the key of every line here, so sharing it says nothing about which was meant.
    let actual: yaml_serde::Value = yaml_serde::from_str(
        "data:\n  conf: \"--conf=spark.executor.memory=4g\\n--conf=spark.driver.cores=2\\n\"\n",
    )
    .unwrap();
    let expected: yaml_serde::Value = yaml_serde::from_str(
        "data:\n  conf:\n    $jig/lines: [\"--conf=spark.sql.adaptive.enabled=true\"]\n",
    )
    .unwrap();

    let rendered = match_fields(&expected, &actual).unwrap_err().to_string();
    assert!(rendered.contains("<no similar line>"), "{rendered}");
}

#[test]
fn a_declared_line_without_a_key_is_not_matched_on_one() {
    // `-server` has no `=`, so the file's one keyless line is not its near miss by that rule.
    let actual: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf: \"-XX:+UseG1GC\\nlog.level=info\\n\"\n").unwrap();
    let expected: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf:\n    $jig/lines: [\"-server\"]\n").unwrap();

    let rendered = match_fields(&expected, &actual).unwrap_err().to_string();
    assert!(rendered.contains("<no similar line>"), "{rendered}");
}

#[test]
fn an_unrelated_file_is_not_offered_as_a_near_miss() {
    // A wrong guess is worse than none: it sends the reader after a line that has nothing to do
    // with the one they declared.
    let actual: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf: \"-server\\nlog.format=json\\n\"\n").unwrap();
    let expected: yaml_serde::Value =
        yaml_serde::from_str("data:\n  conf:\n    $jig/lines: [\"-Xmx3276m\"]\n").unwrap();

    let rendered = match_fields(&expected, &actual).unwrap_err().to_string();
    assert!(rendered.contains("<no similar line>"), "{rendered}");
}

// --- reading a field for `vars:` ----------------------------------------------------------------

fn resource() -> yaml_serde::Value {
    yaml_serde::from_str(
        "data:\n  ZOOKEEPER_HOSTS: zk:2181\n  zoo.cfg: |\n    tickTime=2000\nstatus:\n  ingressAddresses:\n    - address: 10.0.0.1\n      ports:\n        https: 30629\n",
    )
    .expect("the fixture must be valid")
}

#[test]
fn a_field_path_is_the_one_the_diffs_print() {
    use jig_core::assertion::read_field;
    // Quoting a segment with a dot, and indexing an array — so a path copied out of a failure can
    // be pasted into a binding.
    assert_eq!(
        read_field(&resource(), r#"data."zoo.cfg""#)
            .unwrap()
            .as_str(),
        Some("tickTime=2000\n")
    );
    assert_eq!(
        read_field(&resource(), "status.ingressAddresses[0].ports.https")
            .unwrap()
            .as_u64(),
        Some(30629)
    );
}

#[test]
fn an_unquoted_dotted_key_is_not_silently_split_into_something_that_works() {
    use jig_core::assertion::read_field;
    // `data.zoo.cfg` means data -> zoo -> cfg, and there is no `zoo`. Failing is right; the quoted
    // form above is how you say the other thing.
    assert!(read_field(&resource(), "data.zoo.cfg").is_err());
}

#[test]
fn a_missing_field_names_the_keys_that_are_there() {
    use jig_core::assertion::read_field;
    // ZOOKEEPER_HOST against ZOOKEEPER_HOSTS should be an answer, not a hunt.
    let err = read_field(&resource(), "data.ZOOKEEPER_HOST").unwrap_err();
    assert!(err.contains("ZOOKEEPER_HOSTS"), "{err}");
}

#[test]
fn walking_off_the_end_of_a_list_says_how_long_it_is() {
    use jig_core::assertion::read_field;
    let err = read_field(&resource(), "status.ingressAddresses[3].address").unwrap_err();
    assert!(err.contains("1 element"), "{err}");
}

fn with_lists() -> yaml_serde::Value {
    yaml_serde::from_str(
        "status:\n  conditions:\n    - type: Available\n      message: all up\n    - type: Degraded\n      message: none\nspec:\n  ports:\n    - containerPort: 8080\n      protocol: TCP\n      name: http\n    - containerPort: 8080\n      protocol: UDP\n      name: dns\n",
    )
    .expect("the fixture must be valid")
}

/// The selector a failure prints, so a path copied out of a diff reads the element it named.
#[test]
fn a_field_path_selects_a_list_element_by_its_fields() {
    use jig_core::assertion::read_field;
    assert_eq!(
        read_field(&with_lists(), "status.conditions[type=Degraded].message")
            .unwrap()
            .as_str(),
        Some("none")
    );
    // A list keyed on two fields prints both, and a number is found by its text.
    assert_eq!(
        read_field(
            &with_lists(),
            "spec.ports[containerPort=8080,protocol=UDP].name"
        )
        .unwrap()
        .as_str(),
        Some("dns")
    );
}

#[test]
fn a_selector_matching_nothing_names_what_the_list_holds() {
    use jig_core::assertion::read_field;
    let err = read_field(&with_lists(), "status.conditions[type=available].message").unwrap_err();
    assert!(err.contains("status.conditions[type=available]"), "{err}");
    assert!(err.contains("Available, Degraded"), "{err}");
}

/// The first of several would make the value depend on an order nobody asserted.
#[test]
fn a_selector_matching_several_elements_is_an_error() {
    use jig_core::assertion::read_field;
    let err = read_field(&with_lists(), "spec.ports[containerPort=8080].name").unwrap_err();
    assert!(err.contains("2 elements"), "{err}");
}

/// A free-form map such as a config override may hold a key spelled like a selector.
#[test]
fn a_quoted_key_with_brackets_is_a_key() {
    use jig_core::assertion::read_field;
    let resource: yaml_serde::Value =
        yaml_serde::from_str("data:\n  a[b=c]: literal\n").expect("the fixture must be valid");
    assert_eq!(
        read_field(&resource, r#"data."a[b=c]""#).unwrap().as_str(),
        Some("literal")
    );
}

#[test]
fn a_bracket_that_is_neither_an_index_nor_a_selector_is_an_error() {
    use jig_core::assertion::read_field;
    assert!(read_field(&with_lists(), "status.conditions[=Available]").is_err());
    assert!(read_field(&with_lists(), "status.conditions[first]").is_err());
}

/// What `$jig/notEmpty` accepts and what it rejects.
///
/// The whitespace case is the deliberate difference from the `{$jig/regex: '(?s).+'}` it replaces,
/// which passes on a lone newline. A generated config of three newlines is not content.
#[rstest]
#[case::text("hello", true)]
#[case::multiline_config("\"a: 1\\nb: 2\\n\"", true)]
#[case::zero_is_a_value("0", true)]
#[case::empty_string("\"\"", false)]
#[case::only_a_newline("\"\\n\"", false)]
#[case::only_spaces("\"   \"", false)]
#[case::null("null", false)]
#[case::empty_list("[]", false)]
#[case::empty_mapping("{}", false)]
#[case::populated_list("[1]", true)]
fn not_empty_matches_content_and_rejects_the_absence_of_it(
    #[case] actual_yaml: &str,
    #[case] should_match: bool,
) {
    let expected: yaml_serde::Value = yaml_serde::from_str("field: {$jig/notEmpty: true}").unwrap();
    let actual: yaml_serde::Value = yaml_serde::from_str(&format!("field: {actual_yaml}")).unwrap();

    let result = match_fields(&expected, &actual);
    assert_eq!(
        result.is_ok(),
        should_match,
        "{actual_yaml} should {} match, got {result:?}",
        if should_match { "" } else { "not" }
    );
}

/// A number is never empty, so this matcher cannot be pressed into service as a threshold.
#[test]
fn not_empty_says_nothing_about_a_number_being_zero() {
    let expected: yaml_serde::Value = yaml_serde::from_str("port: {$jig/notEmpty: true}").unwrap();
    let actual: yaml_serde::Value = yaml_serde::from_str("port: 0").unwrap();

    assert!(
        match_fields(&expected, &actual).is_ok(),
        "0 is a value; wanting a non-zero port is a different matcher"
    );
}

/// A missing key is still a missing key — the matcher asserts content, not optionality.
#[test]
fn not_empty_fails_when_the_field_is_absent() {
    let expected: yaml_serde::Value =
        yaml_serde::from_str("data:\n  vector.yaml: {$jig/notEmpty: true}").unwrap();
    let actual: yaml_serde::Value = yaml_serde::from_str("data:\n  other.yaml: x").unwrap();

    assert!(match_fields(&expected, &actual).is_err());
}

// Asserting inside an embedded document. The pairing these prove is what no matcher over the text
// can express: `$jig/lines` and a regex both work on lines, and the claim spans two of them.

/// Hive's generated `hive-site.xml`, cut to the three properties the port asserts.
fn hive_site(common: &str, role: &str) -> Value {
    Value::String(format!(
        "<configuration>\n\
         \x20 <property>\n    <name>common-var</name>\n    <value>{common}</value>\n  </property>\n\
         \x20 <property>\n    <name>group-var</name>\n    <value>group-value</value>\n  </property>\n\
         \x20 <property>\n    <name>role-var</name>\n    <value>{role}</value>\n  </property>\n\
         </configuration>"
    ))
}

fn hive_claim() -> Value {
    yaml(
        "$jig/xml:\n  \
         configuration:\n    \
         property[name=common-var]:\n      value: group-value\n    \
         property[name=role-var]:\n      value: role-value",
    )
}

#[test]
fn the_declared_pairings_match_the_generated_document() {
    let actual = hive_site("group-value", "role-value");
    assert!(match_fields(&hive_claim(), &actual).is_ok());
}

/// The regression that motivated all of this. Regressing the operator so the *role* override wins
/// leaves every declared line present — `<value>group-value</value>` survives on `group-var` — so a
/// line-based matcher passes. Selecting the property cannot.
#[test]
fn a_value_landing_on_the_wrong_property_is_caught() {
    let regressed = hive_site("role-value", "role-value");
    let diff = match_fields(&hive_claim(), &regressed).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    let mismatch = &diff.mismatches[0];
    assert!(
        mismatch.path().contains("common-var"),
        "the path must name the property that is wrong: {}",
        mismatch.path()
    );
    assert_eq!(mismatch.actual, "role-value");
    assert_eq!(mismatch.expected, "group-value");
}

/// Under a swap the multiset of lines is identical, so no line-based matcher can ever see it.
#[test]
fn two_swapped_values_are_caught() {
    let swapped = Value::String(
        "<configuration>\
           <property><name>a</name><value>2</value></property>\
           <property><name>b</name><value>1</value></property>\
         </configuration>"
            .to_string(),
    );
    let expected = yaml(
        "$jig/xml:\n  configuration:\n    property[name=a]:\n      value: '1'\n    \
         property[name=b]:\n      value: '2'",
    );
    let diff = match_fields(&expected, &swapped).unwrap_err();
    assert_eq!(diff.mismatches.len(), 2, "both are wrong: {diff}");
}

/// nifi's shape: the key is an attribute and the value is the element's text.
fn state_management() -> Value {
    Value::String(
        r#"<stateManagement>
             <local-provider>
               <id>local-provider</id>
               <property name="Directory">/stackable/data/state</property>
               <property name="Always Sync">false</property>
               <property name="Partitions">16</property>
             </local-provider>
             <cluster-provider>
               <id>kubernetes-provider</id>
             </cluster-provider>
           </stateManagement>"#
            .to_string(),
    )
}

#[test]
fn an_attribute_keyed_element_is_selected_and_its_text_matched() {
    let expected = yaml(
        "$jig/xml:\n  stateManagement:\n    local-provider:\n      \
         id: local-provider\n      \
         property[@name=Directory]: /stackable/data/state\n      \
         property[@name=Partitions]: '16'",
    );
    assert!(match_fields(&expected, &state_management()).is_ok());
}

#[test]
fn a_wrong_text_value_is_reported_against_the_selected_element() {
    let expected = yaml(
        "$jig/xml:\n  stateManagement:\n    local-provider:\n      \
         property[@name=Partitions]: '32'",
    );
    let diff = match_fields(&expected, &state_management()).unwrap_err();
    assert_eq!(diff.mismatches[0].actual, "16");
    assert!(
        diff.mismatches[0].path().contains("@name=Partitions"),
        "{}",
        diff.mismatches[0].path()
    );
}

/// The payoff of selecting rather than writing the sequence: `<cluster-provider>` occurs once and
/// `<property>` four times, and the assertion reads the same either way.
#[test]
fn a_selector_reads_the_same_whether_the_element_repeats_or_not() {
    let expected = yaml(
        "$jig/xml:\n  stateManagement:\n    \
         cluster-provider:\n      id: kubernetes-provider\n    \
         local-provider:\n      property[@name=Always Sync]: 'false'",
    );
    assert!(match_fields(&expected, &state_management()).is_ok());
}

#[test]
fn undeclared_properties_are_ignored_inside_a_parsed_document() {
    let expected =
        yaml("$jig/xml:\n  stateManagement:\n    local-provider:\n      id: local-provider");
    assert!(match_fields(&expected, &state_management()).is_ok());
}

/// Structurally exact, which is the only honest way to say "these are all the properties" — the
/// byte-exact version is hostage to indentation, and nifi's own files show why.
#[test]
fn exact_applies_inside_a_parsed_document() {
    let expected = yaml(
        "$jig/xml:\n  stateManagement:\n    cluster-provider:\n      \
         $jig/exact: true\n      id: kubernetes-provider",
    );
    assert!(match_fields(&expected, &state_management()).is_ok());

    let missing_one = yaml(
        "$jig/xml:\n  stateManagement:\n    local-provider:\n      \
         $jig/exact: true\n      id: local-provider",
    );
    let diff = match_fields(&missing_one, &state_management()).unwrap_err();
    assert!(
        diff.mismatches
            .iter()
            .any(|m| m.path().contains("property")),
        "exact must report the undeclared properties: {diff}"
    );
}

#[test]
fn a_matcher_still_works_on_a_selected_elements_text() {
    let expected = yaml(
        "$jig/xml:\n  stateManagement:\n    local-provider:\n      \
         property[@name=Directory]:\n        $jig/regex: '/stackable/.*'",
    );
    assert!(match_fields(&expected, &state_management()).is_ok());
}

#[test]
fn a_value_that_is_not_the_declared_format_says_so() {
    let expected = yaml("$jig/xml:\n  configuration: {}");
    let diff = match_fields(&expected, &Value::String("not a document".into())).unwrap_err();
    assert_eq!(diff.mismatches[0].expected, "an XML document");
    assert!(
        diff.mismatches[0].actual.contains("XML"),
        "the parse error is the finding: {}",
        diff.mismatches[0].actual
    );
}

#[test]
fn a_non_string_value_cannot_be_a_document() {
    let expected = yaml("data:\n  file:\n    $jig/json:\n      a: 1");
    let actual = yaml("data:\n  file:\n    a: 1");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches[0].expected, "a JSON document");
}

#[test]
fn yaml_matches_a_list_by_position() {
    let expected = yaml("$jig/yaml:\n  sinks:\n    out:\n      inputs: [files]");
    let actual = Value::String("sinks:\n  out:\n    type: file\n    inputs: [files]".into());
    assert!(match_fields(&expected, &actual).is_ok());
}

/// Druid SQL and Spark's `/api/v1/applications` answer with a list at the top.
#[test]
fn json_matches_a_document_that_is_a_list() {
    let expected = yaml("$jig/json:\n  - n: 6");
    assert!(match_fields(&expected, &Value::String(r#"[{"n": 6, "x": 1}]"#.into())).is_ok());
    let diff = match_fields(&expected, &Value::String(r#"[{"n": 5}]"#.into())).unwrap_err();
    assert_eq!(diff.mismatches[0].path(), "[0].n");
}

/// A declared list without keys is positional, so it is strict on length at the top as anywhere.
#[test]
fn json_list_at_the_top_is_strict_on_length() {
    let expected = yaml("$jig/json:\n  - id: a");
    let actual = Value::String(r#"[{"id": "a"}, {"id": "b"}]"#.into());
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches[0].expected, "<absent>");
    let empty = match_fields(&expected, &Value::String("[]".into())).unwrap_err();
    assert_eq!(empty.mismatches[0].actual, "<missing>");
}

#[test]
fn json_matches_a_document_that_is_a_scalar() {
    assert!(match_fields(&yaml("$jig/json: true"), &Value::String("true\n".into())).is_ok());
    assert!(match_fields(&yaml("$jig/json: 42"), &Value::String("42".into())).is_ok());
    assert!(match_fields(&yaml("$jig/json: 42"), &Value::String(r#""42""#.into())).is_err());
}

#[test]
fn json_keeps_scalar_types() {
    let expected = yaml("$jig/json:\n  port: 8443");
    assert!(match_fields(&expected, &Value::String(r#"{"port": 8443}"#.into())).is_ok());
}

/// The other half of the regression, kept next to it: the same document, the same claim, and
/// `$jig/lines` passes. Both declared lines are still present — `<value>group-value</value>` moved to
/// `group-var` — which is exactly the failure a line matcher cannot see.
#[test]
fn lines_pass_on_the_document_that_the_selector_catches() {
    let regressed = hive_site("role-value", "role-value");
    let as_lines = yaml(
        "$jig/lines:\n  - '    <name>common-var</name>'\n  - '    <value>group-value</value>'",
    );
    assert!(
        match_fields(&as_lines, &regressed).is_ok(),
        "if this ever fails, the selector is no longer the only thing that catches it"
    );
}

/// The path reads the way the selector was written, so a failure can be pasted back into the
/// assertion. Unpinned before selectors existed, and it rendered `property.[name=x]`.
#[test]
fn a_selected_elements_path_reads_as_it_was_written() {
    let diff = match_fields(&hive_claim(), &hive_site("role-value", "role-value")).unwrap_err();
    assert_eq!(
        diff.mismatches[0].path(),
        "configuration.property[name=common-var].value"
    );
}

/// The whole point of selecting rather than writing the sequence. XML parses one `<property>` to a
/// mapping and two to a sequence, so the same assertion has to match both — otherwise it works on
/// nifi's four properties and breaks on a document that happens to have one.
#[test]
fn a_selector_matches_an_element_that_occurs_only_once() {
    let one = Value::String(
        "<configuration><property><name>a</name><value>1</value></property></configuration>".into(),
    );
    let two = Value::String(
        "<configuration>\
           <property><name>a</name><value>1</value></property>\
           <property><name>b</name><value>2</value></property>\
         </configuration>"
            .into(),
    );
    let claim = yaml("$jig/xml:\n  configuration:\n    property[name=a]:\n      value: '1'");

    assert!(match_fields(&claim, &one).is_ok(), "one occurrence");
    assert!(match_fields(&claim, &two).is_ok(), "two occurrences");
}

/// The coercion above must not hide a real absence: one element that is not the one selected.
#[test]
fn a_single_element_that_is_not_the_selected_one_still_fails() {
    let wrong = Value::String(
        "<configuration><property><name>b</name><value>2</value></property></configuration>".into(),
    );
    let claim = yaml("$jig/xml:\n  configuration:\n    property[name=a]:\n      value: '1'");
    let diff = match_fields(&claim, &wrong).unwrap_err();
    assert_eq!(diff.mismatches[0].actual, "<missing> among b");
}

// jig stamps what it applies with the run, combination and task that produced it. Those are
// provenance, not part of what the object is, so matching must not see them.

/// The hazard stamping introduced: under `$jig/exact` every one of jig's own labels would be an
/// undeclared key, so the assertion would fail on jig's bookkeeping rather than on the object.
#[test]
fn exact_matching_on_labels_ignores_jigs_own() {
    let expected = yaml("metadata:\n  labels:\n    $jig/exact: true\n    app: zookeeper");
    let actual = yaml(
        "metadata:\n  labels:\n    app: zookeeper\n    \
         app.kubernetes.io/managed-by: jig\n    \
         jig.stackable.tech/case: zk-smoke\n    \
         jig.stackable.tech/run: a1b2c3d4\n    \
         jig.stackable.tech/dim-use_server_tls: 'true'",
    );
    assert!(
        match_fields(&expected, &actual).is_ok(),
        "{:?}",
        match_fields(&expected, &actual).unwrap_err()
    );
}

#[test]
fn jigs_annotations_are_ignored_the_same_way() {
    let expected = yaml("metadata:\n  annotations:\n    $jig/exact: true\n    owner: platform");
    let actual = yaml(
        "metadata:\n  annotations:\n    owner: platform\n    \
         jig.stackable.tech/manifest: zookeeper.yaml\n    \
         jig.stackable.tech/reproduce: --set use_server_tls=true",
    );
    assert!(match_fields(&expected, &actual).is_ok());
}

/// And an object whose *only* labels were jig's must not be left asserting on an empty map, which no
/// real object has — the same reason the assertion label is stripped this way.
#[test]
fn an_object_labelled_only_by_jig_still_matches_exactly() {
    let expected = yaml("metadata:\n  name: demo\n  $jig/exact: true");
    let actual = yaml("metadata:\n  name: demo\n  labels:\n    jig.stackable.tech/case: smoke");
    assert!(
        match_fields(&expected, &actual).is_ok(),
        "{:?}",
        match_fields(&expected, &actual).unwrap_err()
    );
}

/// A real undeclared label is still caught: stripping jig's own must not become "ignore all labels".
#[test]
fn a_genuinely_undeclared_label_is_still_reported() {
    let expected = yaml("metadata:\n  labels:\n    $jig/exact: true\n    app: zookeeper");
    let actual = yaml(
        "metadata:\n  labels:\n    app: zookeeper\n    \
         jig.stackable.tech/case: smoke\n    someone-elses: label",
    );
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert!(
        diff.mismatches
            .iter()
            .any(|m| m.path().contains("someone-elses")),
        "{diff}"
    );
}

/// An operator sets `app.kubernetes.io/managed-by` to its own controller name, and a test has to be
/// able to assert that value.
///
/// jig stamps the same key on what it applies, and stripped it from every live object before
/// matching — so the assertion read `<missing>` whatever the cluster held, and no value could pass.
/// Ten documents in the ZooKeeper smoke test assert it.
#[test]
fn an_assertion_can_read_the_managed_by_label_the_product_set() {
    let expected = yaml(
        "metadata:\n  labels:\n    app.kubernetes.io/managed-by: \
         zookeeper.stackable.tech_zookeepercluster",
    );
    let actual = yaml(
        "metadata:\n  labels:\n    app.kubernetes.io/managed-by: \
         zookeeper.stackable.tech_zookeepercluster\n    jig.stackable.tech/case: zk-smoke",
    );

    match_fields(&expected, &actual).expect("the declared managed-by value must be compared");
}

/// jig's own bookkeeping stays invisible to an assertion that does not ask about it, which is what
/// lets `$jig/exact` on `metadata.labels` hold for an object jig applied and stamped.
#[test]
fn jigs_own_labels_stay_invisible_when_the_assertion_ignores_them() {
    let expected =
        yaml("metadata:\n  labels:\n    $jig/exact:\n      app.kubernetes.io/name: zookeeper");
    let actual = yaml(
        "metadata:\n  labels:\n    app.kubernetes.io/name: zookeeper\n    \
         app.kubernetes.io/managed-by: jig\n    jig.stackable.tech/case: zk-smoke",
    );

    match_fields(&expected, &actual).expect("jig's stamp must not break an exact match");
}

/// Stackable CRDs declare `status.conditions` without list-map keys, so without a selector the only
/// way to reach a condition is its index, which the operator does not keep stable.
const CONDITIONS: &str = "status:\n  conditions:\n    \
    - type: Progressing\n      status: \"False\"\n    \
    - type: Available\n      status: \"True\"\n      reason: Available\n    \
    - type: Degraded\n      status: \"False\"";

#[test]
fn a_selector_finds_a_list_element_by_a_field_wherever_it_is() {
    let expected = yaml("status:\n  conditions[type=Available]:\n    status: \"True\"");
    match_fields(&expected, &yaml(CONDITIONS)).expect("the Available condition must be found");
}

#[test]
fn a_selector_compares_only_the_element_it_selects() {
    // `False` is right for every other condition, so this fails only if the selected one is read.
    let expected = yaml("status:\n  conditions[type=Available]:\n    status: \"False\"");
    let diff = match_fields(&expected, &yaml(CONDITIONS)).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1, "{diff}");
    assert_eq!(
        diff.mismatches[0].path(),
        "status.conditions[type=Available].status"
    );
    assert_eq!(diff.mismatches[0].actual, "True");
}

/// `kubectl wait --for=condition=available` ignores case and a selector does not, so a port that
/// copies the lowercase name has to be told what the conditions are called.
#[test]
fn a_selector_matching_nothing_names_itself_and_what_is_there() {
    let expected = yaml("status:\n  conditions[type=available]:\n    status: \"True\"");
    let diff = match_fields(&expected, &yaml(CONDITIONS)).unwrap_err();
    assert_eq!(
        diff.mismatches[0].path(),
        "status.conditions[type=available]"
    );
    assert_eq!(
        diff.mismatches[0].actual,
        "<missing> among Progressing, Available, Degraded"
    );
}

#[test]
fn a_selector_on_a_list_that_is_not_there_reads_as_the_element_missing() {
    let expected = yaml("status:\n  conditions[type=Available]: {}");
    let diff = match_fields(&expected, &yaml("status: {}")).unwrap_err();
    assert_eq!(
        diff.mismatches[0].path(),
        "status.conditions[type=Available]"
    );
    assert_eq!(diff.mismatches[0].actual, "<missing>");
}

/// Comparing with the first of two would make the verdict depend on an order nobody asserted.
#[test]
fn a_selector_matching_several_elements_fails_rather_than_picking_one() {
    let expected = yaml("spec:\n  tolerations[key=dedicated]:\n    effect: NoSchedule");
    let actual = yaml(
        "spec:\n  tolerations:\n    - key: dedicated\n      effect: NoSchedule\n    \
         - key: dedicated\n      effect: NoExecute",
    );
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches[0].path(), "spec.tolerations[key=dedicated]");
    assert_eq!(
        diff.mismatches[0].actual,
        "2 elements: {key: dedicated, effect: NoSchedule}, {key: dedicated, effect: NoExecute}"
    );
}

#[test]
fn a_selector_finds_a_number_by_its_text() {
    let expected = yaml("ports[containerPort=8080]:\n  name: http");
    let actual = yaml(
        "ports:\n  - containerPort: 9090\n    name: metrics\n  - containerPort: 8080\n    name: http",
    );
    match_fields(&expected, &actual).expect("the selector value is text, the port a number");
}

/// The form a diff prints for a list keyed on two fields, so it can be pasted back as a key.
#[test]
fn a_selector_on_two_fields_needs_both_and_prints_as_written() {
    let actual = yaml(
        "ports:\n  - containerPort: 8080\n    protocol: TCP\n    name: http\n  \
         - containerPort: 8080\n    protocol: UDP\n    name: dns",
    );
    let expected = yaml("ports[containerPort=8080,protocol=UDP]:\n  name: http");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1, "{diff}");
    assert_eq!(
        diff.mismatches[0].path(),
        "ports[containerPort=8080,protocol=UDP].name"
    );
    assert_eq!(diff.mismatches[0].actual, "dns");
}

/// A comma separates pairs only when every part is one, so a value may hold a comma.
#[test]
fn a_selector_value_may_hold_a_comma() {
    let expected = yaml("args[value=a,b]:\n  name: list");
    let actual = yaml("args:\n  - value: a,b\n    name: list\n  - value: a\n    name: one");
    match_fields(&expected, &actual).expect("'a,b' is one value");
}

/// A free-form map such as a config override may hold a key spelled like a selector.
#[test]
fn a_live_key_spelled_like_the_selector_is_compared_as_that_key() {
    let expected = yaml("overrides:\n  a[b=c]:\n    d: e");
    let actual = yaml("overrides:\n  a[b=c]:\n    d: e\n  a:\n    - b: c\n      d: wrong");
    match_fields(&expected, &actual).expect("the literal key must win");
}

#[test]
fn exact_on_the_parent_counts_a_selected_list_as_declared() {
    let expected = yaml("status:\n  $jig/exact: true\n  conditions[type=Available]: {}");
    match_fields(&expected, &yaml(CONDITIONS)).expect("conditions is declared by the selector");
}

#[test]
fn exact_inside_a_selected_element_applies_to_that_element() {
    let expected =
        yaml("status:\n  conditions[type=Available]:\n    $jig/exact: true\n    status: \"True\"");
    let diff = match_fields(&expected, &yaml(CONDITIONS)).unwrap_err();
    assert_eq!(
        diff.mismatches[0].path(),
        "status.conditions[type=Available].reason"
    );
}

#[test]
fn a_selector_on_something_that_is_not_a_list_says_so() {
    let expected = yaml("status:\n  conditions[type=Available]: {}");
    let diff = match_fields(&expected, &yaml("status:\n  conditions: none")).unwrap_err();
    assert_eq!(diff.mismatches[0].path(), "status.conditions");
    assert_eq!(
        diff.mismatches[0].expected,
        "a list to select [type=Available] from"
    );
}

/// The selector names the field for its own list only: below the selected container, `env` keeps
/// the schema's key.
#[test]
fn a_selector_by_another_field_than_the_schema_key_leaves_nested_keys_alone() {
    let expected =
        yaml("containers[image=kafka:3.9]:\n  env:\n    - name: WANTED\n      value: yes-please");
    let actual = yaml(
        "containers:\n  - name: vector\n    image: vector:0.49\n  - name: kafka\n    \
         image: kafka:3.9\n    env:\n      - name: OTHER\n        value: x\n      \
         - name: WANTED\n        value: yes-please",
    );
    let k = keys(&[("containers", &["name"]), ("containers.env", &["name"])]);
    match_fields_with_keys(&expected, &actual, &k).expect("selected by image, env by name");
}

/// A Hadoop configuration takes the last of two properties with one name, so a selector that read
/// the first would assert a value the product never uses.
#[test]
fn an_xml_selector_matching_two_elements_fails() {
    let expected = yaml("$jig/xml:\n  configuration:\n    property[name=a]:\n      value: '1'");
    let actual = Value::String(
        "<configuration><property><name>a</name><value>1</value></property>\
         <property><name>a</name><value>2</value></property></configuration>"
            .to_string(),
    );
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(
        diff.mismatches[0].actual,
        "2 elements: {name: a, value: \"1\"}, {name: a, value: \"2\"}"
    );
}

#[test]
fn a_bracketed_key_with_a_scalar_is_compared_as_a_key() {
    let expected = yaml("overrides:\n  a[b=c]: \"1\"");
    match_fields(&expected, &yaml("overrides:\n  a[b=c]: \"1\""))
        .expect("a scalar on the right is never a selector");

    let diff = match_fields(&expected, &yaml("overrides:\n  a:\n    - b: c")).unwrap_err();
    assert_eq!(diff.mismatches[0].path(), "overrides.a[b=c]");
    assert_eq!(diff.mismatches[0].actual, "<missing>");
}

/// What a diff prints for a keyed element has to select that element again, both as an assertion
/// key and as a `vars:` path, whatever its key value holds.
#[rstest]
#[case::comma("ou=users,dc=example")]
#[case::bracket("a]b")]
#[case::quote("say \"hi\"")]
#[case::backslash_before_a_quote(r#"C:\dir\"x"#)]
#[case::plain("http")]
fn a_printed_selector_reads_back_as_the_element_it_named(#[case] name: &str) {
    use jig_core::assertion::read_field;

    let element = |port: u64| {
        let mut element = yaml_serde::Mapping::new();
        element.insert("name".into(), name.into());
        element.insert("protocol".into(), "TCP".into());
        element.insert("port".into(), port.into());
        Value::Sequence(vec![Value::Mapping(element)])
    };
    let mut actual = yaml_serde::Mapping::new();
    actual.insert("ports".into(), element(2));
    let actual = Value::Mapping(actual);
    let mut expected = yaml_serde::Mapping::new();
    expected.insert("ports".into(), element(1));

    let diff = match_fields_with_keys(
        &Value::Mapping(expected),
        &actual,
        &keys(&[("ports", &["name", "protocol"])]),
    )
    .unwrap_err();
    let printed = diff.mismatches[0].path();
    assert!(printed.ends_with("].port"), "{printed}");

    assert_eq!(read_field(&actual, &printed).unwrap().as_u64(), Some(2));

    let key = printed.strip_suffix(".port").unwrap();
    let with = |port: u64| {
        let mut fields = yaml_serde::Mapping::new();
        fields.insert("port".into(), port.into());
        let mut expected = yaml_serde::Mapping::new();
        expected.insert(key.into(), Value::Mapping(fields));
        Value::Mapping(expected)
    };
    match_fields(&with(2), &actual).expect("the printed key must select the element");
    let diff = match_fields(&with(3), &actual).unwrap_err();
    assert_eq!(diff.mismatches[0].path(), printed);
}

/// An unquoted comma splits pairs, so a value holding `=` and `,` needs quotes.
#[test]
fn a_quoted_selector_value_is_taken_whole() {
    let expected = yaml("args[value=\"ou=users,dc=example\"]:\n  name: dn");
    let actual = yaml("args:\n  - value: ou=users,dc=example\n    name: dn");
    match_fields(&expected, &actual).expect("the quoted value is one value");
}

/// `$jig/sameAs` compares with another field of the same object, read from the object's root.
#[rstest]
#[case::equal("numberReady: 3\n  desiredNumberScheduled: 3", true)]
#[case::different("numberReady: 2\n  desiredNumberScheduled: 3", false)]
#[case::other_side_missing("numberReady: 3", false)]
#[case::own_side_missing("desiredNumberScheduled: 3", false)]
#[case::both_missing("other: 1", false)]
#[case::types_differ("numberReady: \"3\"\n  desiredNumberScheduled: 3", false)]
fn same_as_compares_two_fields_of_one_object(#[case] status: &str, #[case] matches: bool) {
    let expected = yaml("status:\n  numberReady: {$jig/sameAs: status.desiredNumberScheduled}");
    let actual = yaml(&format!("status:\n  {status}"));

    assert_eq!(
        match_fields(&expected, &actual).is_ok(),
        matches,
        "{status}"
    );
}

/// The path reaches across the object, through a list selector, from anywhere in the assertion.
#[test]
fn same_as_reads_from_the_root_through_a_selector() {
    let expected = yaml(
        "metadata:\n  annotations:\n    ready: {$jig/sameAs: 'status.conditions[type=Ready].status'}",
    );
    let actual = yaml(
        "metadata:\n  annotations:\n    ready: \"True\"\nstatus:\n  conditions:\n    - type: Ready\n      status: \"True\"",
    );

    assert!(match_fields(&expected, &actual).is_ok());
}

/// Inside an embedded document the path still starts at the object, not at the document.
#[test]
fn same_as_inside_an_embedded_document_reads_from_the_object() {
    let expected =
        yaml("data:\n  config.json:\n    $jig/json:\n      name: {$jig/sameAs: metadata.name}");
    let matching = yaml("metadata:\n  name: zk\ndata:\n  config.json: '{\"name\": \"zk\"}'");
    let other = yaml("metadata:\n  name: zk\ndata:\n  config.json: '{\"name\": \"kafka\"}'");

    assert!(match_fields(&expected, &matching).is_ok());
    assert!(match_fields(&expected, &other).is_err());
}

/// `$jig/absent` holds for a missing key and fails for one that is there, `null` included.
#[rstest]
#[case::missing("other: 1", true)]
#[case::present("finalizers: [a]", false)]
#[case::null("finalizers: null", false)]
#[case::empty_list("finalizers: []", false)]
fn absent_holds_only_for_a_missing_key(#[case] metadata: &str, #[case] matches: bool) {
    let expected = yaml("metadata:\n  finalizers: {$jig/absent: true}");
    let actual = yaml(&format!("metadata:\n  {metadata}"));

    assert_eq!(
        match_fields(&expected, &actual).is_ok(),
        matches,
        "{metadata}"
    );
}

/// A map that is not there has none of its keys, which is what kafka-operator's topic test means by
/// `!has(status.config) || !('segment.ms' in status.config)`.
#[test]
fn absent_holds_when_the_parent_is_missing() {
    let expected = yaml("status:\n  config:\n    segment.ms: {$jig/absent: true}");

    assert!(match_fields(&expected, &yaml("status:\n  topicId: x")).is_ok());
    assert!(match_fields(&expected, &yaml("spec: {}")).is_ok());
    assert!(match_fields(&expected, &yaml("status:\n  config:\n    retention.ms: 1")).is_ok());
    assert!(match_fields(&expected, &yaml("status:\n  config:\n    segment.ms: 1")).is_err());
}

/// A missing parent satisfies only absences: a sibling claiming a value still fails.
#[test]
fn a_missing_parent_does_not_satisfy_a_sibling_value() {
    let expected =
        yaml("status:\n  config:\n    segment.ms: {$jig/absent: true}\n    retention.ms: 1");

    assert!(match_fields(&expected, &yaml("spec: {}")).is_err());
}

/// Under `$jig/exact` the absent key is declared, so it is not reported as an extra key.
#[test]
fn absent_under_exact_is_a_declared_key() {
    let expected = yaml("data:\n  $jig/exact: true\n  a: \"1\"\n  b: {$jig/absent: true}");

    assert!(match_fields(&expected, &yaml("data:\n  a: \"1\"")).is_ok());
    assert!(match_fields(&expected, &yaml("data:\n  a: \"1\"\n  b: \"2\"")).is_err());
}
