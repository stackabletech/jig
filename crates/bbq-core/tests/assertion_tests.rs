use bbq_core::assertion::match_fields;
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

#[test]
fn ignores_metadata_labels_assertion_label() {
    let expected = yaml(
        "metadata:\n  name: foo\n  labels:\n    bbq.stackable.tech/assertion: \"true\"\nstatus:\n  replicas: 1",
    );
    let actual = yaml("metadata:\n  name: foo\nstatus:\n  replicas: 1");
    assert!(match_fields(&expected, &actual).is_ok());
}
