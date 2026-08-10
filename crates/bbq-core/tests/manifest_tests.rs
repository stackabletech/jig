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
