use bbq_core::manifest::{parse_manifest_documents, AssertionMode, ManifestDocument};

#[test]
fn parse_multi_doc_yaml_splits_apply_and_assert() {
    let content = std::fs::read_to_string(
        "tests/fixtures/simple/tests/smoke/zookeeper.yaml",
    )
    .unwrap();
    let docs = parse_manifest_documents(&content).unwrap();
    assert_eq!(docs.len(), 2);
    assert!(matches!(&docs[0], ManifestDocument::Apply(_)));
    assert!(matches!(&docs[1], ManifestDocument::Assert(_)));
}

#[test]
fn assertion_spec_extracts_metadata() {
    let content = std::fs::read_to_string(
        "tests/fixtures/simple/tests/smoke/zookeeper.yaml",
    )
    .unwrap();
    let docs = parse_manifest_documents(&content).unwrap();
    if let ManifestDocument::Assert(spec) = &docs[1] {
        assert_eq!(spec.api_version, "apps/v1");
        assert_eq!(spec.kind, "StatefulSet");
        assert_eq!(spec.name, "zookeeper-server-default");
    } else {
        panic!("expected Assert document");
    }
}

#[test]
fn empty_yaml_produces_no_documents() {
    let docs = parse_manifest_documents("").unwrap();
    assert!(docs.is_empty());
}

#[test]
fn yaml_without_assertion_label_is_apply() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
data:
  key: value
"#;
    let docs = parse_manifest_documents(yaml).unwrap();
    assert_eq!(docs.len(), 1);
    assert!(matches!(&docs[0], ManifestDocument::Apply(_)));
}

#[test]
fn absent_assertion_is_parsed() {
    let yaml = r#"
apiVersion: apps/v1
kind: StatefulSet
metadata:
  name: test-zk-server-secondary
  labels:
    bbq.stackable.tech/assertion: absent
"#;
    let docs = parse_manifest_documents(yaml).unwrap();
    match &docs[0] {
        ManifestDocument::Assert(spec) => {
            assert_eq!(spec.mode, AssertionMode::Absent);
            assert_eq!(spec.name, "test-zk-server-secondary");
        }
        other => panic!("expected an Assert document, got {other:?}"),
    }
}

#[test]
fn exists_is_the_other_assertion_mode() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: exists
data:
  key: value
"#;
    let docs = parse_manifest_documents(yaml).unwrap();
    match &docs[0] {
        ManifestDocument::Assert(spec) => assert_eq!(spec.mode, AssertionMode::Exists),
        other => panic!("expected an Assert document, got {other:?}"),
    }
}

#[test]
fn absent_assertion_rejects_field_matching() {
    // An absent assertion only checks that the named resource is gone. Silently ignoring fields
    // here would be a false pass: the author clearly expected them to be checked.
    let yaml = r#"
apiVersion: apps/v1
kind: StatefulSet
metadata:
  name: test-zk-server-secondary
  labels:
    bbq.stackable.tech/assertion: absent
status:
  readyReplicas: 3
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("status"),
        "error should name the offending field: {msg}"
    );
}

#[test]
fn the_old_boolean_assertion_label_is_rejected() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: "true"
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("exists"),
        "error should point at the replacement vocabulary: {msg}"
    );
}

#[test]
fn unquoted_true_assertion_label_is_an_error() {
    // `true` without quotes parses as a YAML bool, not the string "true". Silently treating this
    // as an apply would send it to the cluster as a server-side apply against a live resource.
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: true
data:
  key: value
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("bbq.stackable.tech/assertion"),
        "error should name the label: {msg}"
    );
}

#[test]
fn misspelled_assertion_label_key_is_an_error() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertions: "true"
data:
  key: value
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("bbq.stackable.tech/assertions"),
        "error should name the offending label: {msg}"
    );
}

#[test]
fn non_bbq_labels_are_left_alone() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    app.kubernetes.io/name: zookeeper
    stackable.tech/vendor: Stackable
data:
  key: value
"#;
    let docs = parse_manifest_documents(yaml).unwrap();
    assert_eq!(docs.len(), 1);
    assert!(matches!(&docs[0], ManifestDocument::Apply(_)));
}

// `$bbq/exact` is a directive written in the document body rather than in the labels. It gets the
// same near-miss guard as the reserved label prefix, in both directions.

#[test]
fn exact_directive_is_accepted_in_an_assertion() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: exists
data:
  $bbq/exact: true
  key: value
"#;
    let docs = parse_manifest_documents(yaml).unwrap();
    assert_eq!(docs.len(), 1);
    assert!(matches!(&docs[0], ManifestDocument::Assert(_)));
}

#[test]
fn directive_in_an_apply_document_is_rejected() {
    // The destructive case: unlabelled, so without the guard this whole map is server-side applied
    // to a live resource with a `$bbq/exact` key in it.
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
data:
  $bbq/exact: true
  key: value
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("not labelled as an assertion"),
        "error should say the document would be applied: {msg}"
    );
}

#[test]
fn misspelled_directive_is_rejected() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: exists
data:
  $bbq/exsact: true
  key: value
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("$bbq/exsact") && msg.contains("$bbq/exact"),
        "error should name the typo and the suggestion: {msg}"
    );
}

#[test]
fn quoted_true_is_rejected_because_it_is_a_string() {
    // Same trap as the assertion label: a quoted "true" is a string, so as_bool() is None and the
    // directive would silently not apply.
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: exists
data:
  $bbq/exact: "true"
  key: value
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("must be true or false"),
        "error should explain the bool requirement: {msg}"
    );
}

#[test]
fn regex_directive_is_accepted_in_an_assertion() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: exists
data:
  ZOOKEEPER_CHROOT:
    $bbq/regex: '^/znode-[0-9a-f-]+$'
"#;
    let docs = parse_manifest_documents(yaml).unwrap();
    assert_eq!(docs.len(), 1);
    assert!(matches!(&docs[0], ManifestDocument::Assert(_)));
}

#[test]
fn an_invalid_regex_is_rejected_at_parse_time() {
    // Not at poll time. A bad pattern discovered mid-run polls to the task deadline (10m for
    // install-zookeeper) and then reports a mismatch, which points nowhere near the typo.
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: exists
data:
  key:
    $bbq/regex: '^/znode-[0-9a-f-+$'
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("$bbq/regex") && msg.contains("^/znode-[0-9a-f-+$"),
        "error should name the directive and quote the pattern: {msg}"
    );
}

#[test]
fn regex_directive_must_be_a_string() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: exists
data:
  key:
    $bbq/regex: true
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    assert!(
        format!("{err:#}").contains("must be a string"),
        "error should say the pattern has to be a string: {err:#}"
    );
}

#[test]
fn a_regex_matcher_cannot_have_siblings() {
    // `{$bbq/regex: '...', other: value}` has no meaning, and silently ignoring the sibling is the
    // failure class this guard exists to close.
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: exists
data:
  key:
    $bbq/regex: '^ok$'
    stray: value
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    assert!(
        format!("{err:#}").contains("stray"),
        "error should name the sibling key: {err:#}"
    );
}

#[test]
fn misspelled_directive_names_every_known_directive() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    bbq.stackable.tech/assertion: exists
data:
  key:
    $bbq/regexp: '^ok$'
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    // Quoted, because the unquoted form is a substring of the typo and would assert nothing.
    assert!(
        msg.contains("'$bbq/regexp'") && msg.contains("'$bbq/exact'") && msg.contains("'$bbq/regex'"),
        "a typo should list what bbq does know: {msg}"
    );
}

#[test]
fn directive_nested_deep_in_an_apply_document_is_still_caught() {
    let yaml = r#"
apiVersion: apps/v1
kind: StatefulSet
metadata:
  name: my-sts
spec:
  template:
    spec:
      containers:
        - name: main
          env:
            $bbq/exact: true
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    assert!(format!("{err:#}").contains("not labelled as an assertion"));
}

// Every one of these is a mistake that would otherwise be a mismatch rediscovered on every poll,
// so the assertion runs to the task deadline and then reports something far from the typo.

#[test]
fn an_empty_lines_matcher_is_rejected() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: c
  labels:
    bbq.stackable.tech/assertion: exists
data:
  conf:
    $bbq/lines: []
"#;
    let err = format!("{:#}", parse_manifest_documents(yaml).unwrap_err());
    assert!(err.contains("asserts nothing"), "{err}");
}

#[test]
fn a_lines_entry_containing_a_newline_is_rejected() {
    // It can never equal a single line, so it would fail forever with a diff that reads as though
    // the text is simply absent.
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: c
  labels:
    bbq.stackable.tech/assertion: exists
data:
  conf:
    $bbq/lines: ["alpha\nbeta"]
"#;
    let err = format!("{:#}", parse_manifest_documents(yaml).unwrap_err());
    assert!(err.contains("newline"), "{err}");
}

#[test]
fn a_lines_matcher_with_a_sibling_key_is_rejected() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: c
  labels:
    bbq.stackable.tech/assertion: exists
data:
  conf:
    $bbq/lines: ["alpha"]
    other: value
"#;
    let err = format!("{:#}", parse_manifest_documents(yaml).unwrap_err());
    assert!(err.contains("only key"), "{err}");
}
