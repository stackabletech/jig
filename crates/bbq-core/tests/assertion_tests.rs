use bbq_core::assertion::match_fields;
use rstest::rstest;
use serde_yaml::Value;

fn yaml(s: &str) -> Value {
    serde_yaml::from_str(s).unwrap()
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

// `$bbq/exact: true` inside a mapping makes that mapping an exact match. This is what upstream ZK
// smoke/14-assert.yaml.j2 hand-rolls in 647 lines of shell, because kuttl cannot say "this map,
// exactly".

#[test]
fn exact_reports_undeclared_keys() {
    let expected = yaml("data:\n  $bbq/exact: true\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"1\"\n  b: \"2\"");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "data.b");
    assert_eq!(diff.mismatches[0].expected, "<absent>");
    assert_eq!(diff.mismatches[0].actual, "2");
}

#[test]
fn exact_passes_when_the_map_matches_completely() {
    let expected = yaml("data:\n  $bbq/exact: true\n  a: \"1\"\n  b: \"2\"");
    let actual = yaml("data:\n  b: \"2\"\n  a: \"1\"");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn exact_sentinel_is_not_itself_asserted() {
    // The live object never carries `$bbq/exact`, so treating it as a declared key would make
    // every exact assertion fail with a missing-key diff.
    let expected = yaml("data:\n  $bbq/exact: true\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"1\"");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn exact_still_reports_value_mismatches() {
    let expected = yaml("data:\n  $bbq/exact: true\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"999\"");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "data.a");
    assert_eq!(diff.mismatches[0].actual, "999");
}

#[test]
fn exact_still_reports_missing_keys() {
    let expected = yaml("data:\n  $bbq/exact: true\n  a: \"1\"\n  b: \"2\"");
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
    let expected = yaml("data:\n  $bbq/exact: true\n  a: \"1\"\nmetadata:\n  name: foo");
    let actual = yaml("data:\n  a: \"1\"\nmetadata:\n  name: foo\n  uid: abc-123");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn exact_does_not_inherit_into_nested_maps() {
    let expected = yaml("spec:\n  $bbq/exact: true\n  config:\n    a: \"1\"");
    let actual = yaml("spec:\n  config:\n    a: \"1\"\n    undeclared: \"x\"");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn nested_map_can_opt_into_exact_independently() {
    let expected = yaml("spec:\n  config:\n    $bbq/exact: true\n    a: \"1\"");
    let actual = yaml("spec:\n  config:\n    a: \"1\"\n    undeclared: \"x\"");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "spec.config.undeclared");
}

#[test]
fn exact_false_is_the_default_subset_behaviour() {
    let expected = yaml("data:\n  $bbq/exact: false\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"1\"\n  b: \"2\"");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn exact_reports_every_undeclared_key_not_just_the_first() {
    let expected = yaml("data:\n  $bbq/exact: true\n  a: \"1\"");
    let actual = yaml("data:\n  a: \"1\"\n  b: \"2\"\n  c: \"3\"");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let mut paths: Vec<String> = diff.mismatches.iter().map(|m| m.path()).collect();
    paths.sort();
    assert_eq!(paths, vec!["data.b", "data.c"]);
}

// `$bbq/regex` replaces a value rather than flagging a mapping, so it is written as the value's
// only key: `ZOOKEEPER_CHROOT: {$bbq/regex: '...'}`. It exists because under `$bbq/exact` you
// cannot simply omit a key whose value is only knowable at run time.

#[test]
fn regex_matches_a_value_only_knowable_at_run_time() {
    // The 14-assert case: the discovery ConfigMap carries the ZookeeperZnode's uid.
    let expected = yaml("data:\n  ZOOKEEPER_CHROOT: {$bbq/regex: '^/znode-[0-9a-f-]+$'}");
    let actual = yaml("data:\n  ZOOKEEPER_CHROOT: /znode-8f3c1e2a-4b7d-11ef-9c2a-0242ac110002");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn regex_mismatch_reports_the_pattern_as_a_pattern() {
    // The diff has to distinguish "you declared this pattern" from "you declared this literal",
    // or a failing regex reads as a plain string mismatch against nonsense.
    let expected = yaml("data:\n  ZOOKEEPER_CHROOT: {$bbq/regex: '^/znode-[0-9a-f-]+$'}");
    let actual = yaml("data:\n  ZOOKEEPER_CHROOT: /wrong");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "data.ZOOKEEPER_CHROOT");
    assert_eq!(diff.mismatches[0].actual, "/wrong");
    assert_eq!(
        diff.mismatches[0].expected,
        "=~ ^/znode-[0-9a-f-]+$",
        "the pattern should be marked as one, not printed as an expected literal"
    );
}

#[test]
fn regex_must_match_the_whole_value_not_a_substring() {
    // Deliberate: a searching regex is how an assertion under-constrains by accident. Upstream's ZK
    // health check asserts the string `quorum_size` is *present* in the metrics and never reads the
    // value, which is the same bug one layer up.
    let expected = yaml("data:\n  mode: {$bbq/regex: 'leader'}");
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
        "data:\n  $bbq/exact: true\n  ZOOKEEPER: test-zk-server\n  ZOOKEEPER_CHROOT: {$bbq/regex: '^/znode-[0-9a-f-]+$'}",
    );
    let actual =
        yaml("data:\n  ZOOKEEPER: test-zk-server\n  ZOOKEEPER_CHROOT: /znode-8f3c1e2a-4b7d");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn regex_against_a_non_scalar_does_not_pass() {
    // A pattern cannot say anything about a mapping. Passing would be a false pass, which is the
    // one direction that must never happen.
    let expected = yaml("data:\n  key: {$bbq/regex: '.*'}");
    let actual = yaml("data:\n  key:\n    nested: value");
    assert!(match_fields(&expected, &actual).is_err());
}

#[test]
fn regex_matches_a_number_by_its_text() {
    let expected = yaml("status:\n  replicas: {$bbq/regex: '^[0-9]+$'}");
    let actual = yaml("status:\n  replicas: 3");
    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn regex_on_a_missing_key_still_reports_missing() {
    let expected = yaml("data:\n  absent_key: {$bbq/regex: '.*'}");
    let actual = yaml("data:\n  other: value");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches.len(), 1);
    assert_eq!(diff.mismatches[0].path(), "data.absent_key");
    assert_eq!(diff.mismatches[0].actual, "<missing>");
}

#[test]
fn ignores_metadata_labels_assertion_label() {
    let expected = yaml(
        "metadata:\n  name: foo\n  labels:\n    bbq.stackable.tech/assertion: \"true\"\nstatus:\n  replicas: 1",
    );
    let actual = yaml("metadata:\n  name: foo\nstatus:\n  replicas: 1");
    assert!(match_fields(&expected, &actual).is_ok());
}

// Matching lists by key rather than position. Which field identifies an element is read from the
// Kubernetes schema by the caller and passed in — `env` by name, `ports` by containerPort+protocol,
// `volumeMounts` by mountPath — so there is no per-kind table here and no guessing.

use bbq_core::assertion::{match_fields_with_keys, ListKeys};

fn keys(pairs: &[(&str, &[&str])]) -> ListKeys {
    pairs
        .iter()
        .map(|(path, ks)| (path.to_string(), ks.iter().map(|k| k.to_string()).collect()))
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
fn a_list_with_no_declared_keys_is_still_positional() {
    // command and args are atomic in the schema: order is the meaning. Nothing declared, so nothing
    // changes from today's behaviour.
    let expected = yaml("command:\n  - sh\n  - -c");
    let actual = yaml("command:\n  - sh\n  - -c\n  - echo hi");
    assert!(match_fields_with_keys(&expected, &actual, &ListKeys::new()).is_ok());

    let swapped = yaml("command:\n  - -c\n  - sh");
    assert!(match_fields_with_keys(&expected, &swapped, &ListKeys::new()).is_err());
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

// --- `$bbq/lines` -------------------------------------------------------------------------------
//
// The claim it exists for: a handful of lines in a generated config file are the assertion and the
// rest moves with the product. Every use of it before it existed was a regex, and two of those went
// wrong on the first attempt — the escaping and the newline handling are fiddly in exactly the way
// a list of strings is not.

fn jvm_config() -> serde_yaml::Value {
    serde_yaml::from_str(
        "data:\n  jvm.config: |\n    -server\n    # Heap settings\n    -Xms3276m\n    -Xmx3276m\n    -XX:+UseG1GC\n",
    )
    .unwrap()
}

#[test]
fn declared_lines_are_found_wherever_they_are_in_the_file() {
    // Declared in the opposite order to the file, and not adjacent to each other. Neither is part
    // of the claim, and the regex spelling of this accidentally required both.
    let expected: serde_yaml::Value = serde_yaml::from_str(
        "data:\n  jvm.config:\n    $bbq/lines: [\"-XX:+UseG1GC\", \"-Xms3276m\"]\n",
    )
    .unwrap();

    assert!(match_fields(&expected, &jvm_config()).is_ok());
}

#[test]
fn a_line_that_is_not_there_is_reported_with_the_one_the_file_has_instead() {
    // The overwhelmingly common failure is the right key with the wrong value, so naming the near
    // miss is the difference between "something is missing" and a diagnosis.
    let expected: serde_yaml::Value =
        serde_yaml::from_str("data:\n  jvm.config:\n    $bbq/lines: [\"-Xmx4096m\"]\n").unwrap();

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
    // The trap `$bbq/regex` was anchored to avoid, in the other spelling: `-Xmx3276` appears inside
    // the file and asserting it must not pass, or the matcher under-constrains exactly the way
    // upstream's `grep quorum_size` does.
    let expected: serde_yaml::Value =
        serde_yaml::from_str("data:\n  jvm.config:\n    $bbq/lines: [\"-Xmx3276\"]\n").unwrap();

    assert!(match_fields(&expected, &jvm_config()).is_err());
}

#[test]
fn trailing_whitespace_in_the_file_does_not_hide_a_line() {
    // Invisible in a generated config and would otherwise produce a failure nobody can read.
    let actual: serde_yaml::Value =
        serde_yaml::from_str("data:\n  conf: \"alpha   \\nbeta\\n\"\n").unwrap();
    let expected: serde_yaml::Value =
        serde_yaml::from_str("data:\n  conf:\n    $bbq/lines: [\"alpha\"]\n").unwrap();

    assert!(match_fields(&expected, &actual).is_ok());
}

#[test]
fn leading_whitespace_is_part_of_the_line() {
    // Indentation is meaningful in a YAML or XML file embedded in a ConfigMap, so it is not trimmed.
    let actual: serde_yaml::Value =
        serde_yaml::from_str("data:\n  conf: \"  indented\\n\"\n").unwrap();
    let expected: serde_yaml::Value =
        serde_yaml::from_str("data:\n  conf:\n    $bbq/lines: [\"indented\"]\n").unwrap();

    assert!(match_fields(&expected, &actual).is_err());
}

#[test]
fn a_one_character_difference_in_the_middle_is_still_found() {
    // The case a prefix heuristic misses, and the one where seeing the near miss matters most.
    let actual: serde_yaml::Value =
        serde_yaml::from_str("data:\n  conf: \"-Xmx3276m\\n\"\n").unwrap();
    let expected: serde_yaml::Value =
        serde_yaml::from_str("data:\n  conf:\n    $bbq/lines: [\"-Xms3276m\"]\n").unwrap();

    let rendered = match_fields(&expected, &actual).unwrap_err().to_string();
    assert!(rendered.contains("-Xmx3276m"), "{rendered}");
}

#[test]
fn an_unrelated_file_is_not_offered_as_a_near_miss() {
    // A wrong guess is worse than none: it sends the reader after a line that has nothing to do
    // with the one they declared.
    let actual: serde_yaml::Value =
        serde_yaml::from_str("data:\n  conf: \"-server\\nlog.format=json\\n\"\n").unwrap();
    let expected: serde_yaml::Value =
        serde_yaml::from_str("data:\n  conf:\n    $bbq/lines: [\"-Xmx3276m\"]\n").unwrap();

    let rendered = match_fields(&expected, &actual).unwrap_err().to_string();
    assert!(rendered.contains("<no similar line>"), "{rendered}");
}

// --- reading a field for `vars:` ----------------------------------------------------------------

fn resource() -> serde_yaml::Value {
    serde_yaml::from_str(
        "data:\n  ZOOKEEPER_HOSTS: zk:2181\n  zoo.cfg: |\n    tickTime=2000\nstatus:\n  ingressAddresses:\n    - address: 10.0.0.1\n      ports:\n        https: 30629\n",
    )
    .unwrap()
}

#[test]
fn a_field_path_is_the_one_the_diffs_print() {
    use bbq_core::assertion::read_field;
    // Quoting a segment with a dot, and indexing an array — so a path copied out of a failure can
    // be pasted into a binding.
    assert_eq!(
        read_field(&resource(), r#"data."zoo.cfg""#).unwrap().as_str(),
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
    use bbq_core::assertion::read_field;
    // `data.zoo.cfg` means data -> zoo -> cfg, and there is no `zoo`. Failing is right; the quoted
    // form above is how you say the other thing.
    assert!(read_field(&resource(), "data.zoo.cfg").is_err());
}

#[test]
fn a_missing_field_names_the_keys_that_are_there() {
    use bbq_core::assertion::read_field;
    // ZOOKEEPER_HOST against ZOOKEEPER_HOSTS should be an answer, not a hunt.
    let err = read_field(&resource(), "data.ZOOKEEPER_HOST").unwrap_err();
    assert!(err.contains("ZOOKEEPER_HOSTS"), "{err}");
}

#[test]
fn walking_off_the_end_of_a_list_says_how_long_it_is() {
    use bbq_core::assertion::read_field;
    let err = read_field(&resource(), "status.ingressAddresses[3].address").unwrap_err();
    assert!(err.contains("1 element"), "{err}");
}

/// What `$bbq/notEmpty` accepts and what it rejects.
///
/// The whitespace case is the deliberate difference from the `{$bbq/regex: '(?s).+'}` it replaces,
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
    let expected: serde_yaml::Value =
        serde_yaml::from_str("field: {$bbq/notEmpty: true}").unwrap();
    let actual: serde_yaml::Value =
        serde_yaml::from_str(&format!("field: {actual_yaml}")).unwrap();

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
    let expected: serde_yaml::Value =
        serde_yaml::from_str("port: {$bbq/notEmpty: true}").unwrap();
    let actual: serde_yaml::Value = serde_yaml::from_str("port: 0").unwrap();

    assert!(
        match_fields(&expected, &actual).is_ok(),
        "0 is a value; wanting a non-zero port is a different matcher"
    );
}

/// A missing key is still a missing key — the matcher asserts content, not optionality.
#[test]
fn not_empty_fails_when_the_field_is_absent() {
    let expected: serde_yaml::Value =
        serde_yaml::from_str("data:\n  vector.yaml: {$bbq/notEmpty: true}").unwrap();
    let actual: serde_yaml::Value = serde_yaml::from_str("data:\n  other.yaml: x").unwrap();

    assert!(match_fields(&expected, &actual).is_err());
}
