use bbq_core::manifest::{parse_manifest_documents, ManifestDocument};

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
