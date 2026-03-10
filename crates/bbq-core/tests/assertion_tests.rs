use bbq_core::assertion::match_fields;
use serde_yaml::Value;

fn yaml(s: &str) -> Value {
    serde_yaml::from_str(s).unwrap()
}

#[test]
fn exact_match_passes() {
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
    assert_eq!(diff.mismatches[0].path, "status.readyReplicas");
}

#[test]
fn missing_field_returns_diff() {
    let expected = yaml("status:\n  readyReplicas: 2");
    let actual = yaml("status:\n  replicas: 2");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches[0].path, "status.readyReplicas");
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

#[test]
fn ignores_metadata_labels_assertion_label() {
    let expected = yaml(
        "metadata:\n  name: foo\n  labels:\n    bbq.stackable.tech/assertion: \"true\"\nstatus:\n  replicas: 1",
    );
    let actual = yaml("metadata:\n  name: foo\nstatus:\n  replicas: 1");
    assert!(match_fields(&expected, &actual).is_ok());
}
