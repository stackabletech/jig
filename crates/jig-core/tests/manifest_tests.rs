use jig_core::manifest::{Claim, ManifestDocument, parse_manifest_documents};

#[test]
fn parse_multi_doc_yaml_splits_apply_and_assert() {
    let content =
        std::fs::read_to_string("tests/fixtures/simple/tests/smoke/zookeeper.yaml").unwrap();
    let docs = parse_manifest_documents(&content).unwrap();
    assert_eq!(docs.len(), 2);
    assert!(matches!(&docs[0], ManifestDocument::Apply(_)));
    assert!(matches!(&docs[1], ManifestDocument::Assert(_)));
}

#[test]
fn assertion_spec_extracts_metadata() {
    let content =
        std::fs::read_to_string("tests/fixtures/simple/tests/smoke/zookeeper.yaml").unwrap();
    let docs = parse_manifest_documents(&content).unwrap();
    if let ManifestDocument::Assert(spec) = &docs[1] {
        assert_eq!(spec.api_version, "apps/v1");
        assert_eq!(spec.kind, "StatefulSet");
        assert_eq!(
            spec.claim,
            Claim::Match {
                name: "zookeeper-server-default".to_string()
            }
        );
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
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
data:
  key: value
";
    let docs = parse_manifest_documents(yaml).unwrap();
    assert_eq!(docs.len(), 1);
    assert!(matches!(&docs[0], ManifestDocument::Apply(_)));
}

#[test]
fn absent_assertion_is_parsed() {
    let yaml = r"
apiVersion: apps/v1
kind: StatefulSet
metadata:
  name: test-zk-server-secondary
  labels:
    jig.stackable.tech/assertion: absent
";
    let docs = parse_manifest_documents(yaml).unwrap();
    match &docs[0] {
        ManifestDocument::Assert(spec) => {
            assert_eq!(
                spec.claim,
                Claim::Absent {
                    name: "test-zk-server-secondary".to_string()
                }
            );
        }
        other @ ManifestDocument::Apply(_) => {
            panic!("expected an Assert document, got {other:?}")
        }
    }
}

#[test]
fn match_is_the_other_assertion_mode() {
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key: value
";
    let docs = parse_manifest_documents(yaml).unwrap();
    match &docs[0] {
        ManifestDocument::Assert(spec) => {
            assert!(matches!(spec.claim, Claim::Match { .. }));
        }
        other @ ManifestDocument::Apply(_) => {
            panic!("expected an Assert document, got {other:?}")
        }
    }
}

#[test]
fn absent_assertion_rejects_field_matching() {
    // An absent assertion only checks that the named resource is gone. Silently ignoring fields
    // here would be a false pass: the author clearly expected them to be checked.
    let yaml = r"
apiVersion: apps/v1
kind: StatefulSet
metadata:
  name: test-zk-server-secondary
  labels:
    jig.stackable.tech/assertion: absent
status:
  readyReplicas: 3
";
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
    jig.stackable.tech/assertion: "true"
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("match"),
        "error should point at the replacement vocabulary: {msg}"
    );
}

#[test]
fn unquoted_true_assertion_label_is_an_error() {
    // `true` without quotes parses as a YAML bool, not the string "true". Silently treating this
    // as an apply would send it to the cluster as a server-side apply against a live resource.
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: true
data:
  key: value
";
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("jig.stackable.tech/assertion"),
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
    jig.stackable.tech/assertions: "true"
data:
  key: value
"#;
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("jig.stackable.tech/assertions"),
        "error should name the offending label: {msg}"
    );
}

#[test]
fn non_jig_labels_are_left_alone() {
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    app.kubernetes.io/name: zookeeper
    stackable.tech/vendor: Stackable
data:
  key: value
";
    let docs = parse_manifest_documents(yaml).unwrap();
    assert_eq!(docs.len(), 1);
    assert!(matches!(&docs[0], ManifestDocument::Apply(_)));
}

// `$jig/exact` is a directive written in the document body rather than in the labels. It gets the
// same near-miss guard as the reserved label prefix, in both directions.

#[test]
fn exact_directive_is_accepted_in_an_assertion() {
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  $jig/exact: true
  key: value
";
    let docs = parse_manifest_documents(yaml).unwrap();
    assert_eq!(docs.len(), 1);
    assert!(matches!(&docs[0], ManifestDocument::Assert(_)));
}

#[test]
fn directive_in_an_apply_document_is_rejected() {
    // The destructive case: unlabelled, so without the guard this whole map is server-side applied
    // to a live resource with a `$jig/exact` key in it.
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
data:
  $jig/exact: true
  key: value
";
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("not labelled as an assertion"),
        "error should say the document would be applied: {msg}"
    );
}

#[test]
fn misspelled_directive_is_rejected() {
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  $jig/exsact: true
  key: value
";
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("$jig/exsact") && msg.contains("$jig/exact"),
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
    jig.stackable.tech/assertion: match
data:
  $jig/exact: "true"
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
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  ZOOKEEPER_CHROOT:
    $jig/regex: '^/znode-[0-9a-f-]+$'
";
    let docs = parse_manifest_documents(yaml).unwrap();
    assert_eq!(docs.len(), 1);
    assert!(matches!(&docs[0], ManifestDocument::Assert(_)));
}

#[test]
fn an_invalid_regex_is_rejected_at_parse_time() {
    // Not at poll time. A bad pattern discovered mid-run polls to the task deadline (10m for
    // install-zookeeper) and then reports a mismatch, which points nowhere near the typo.
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key:
    $jig/regex: '^/znode-[0-9a-f-+$'
";
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("$jig/regex") && msg.contains("^/znode-[0-9a-f-+$"),
        "error should name the directive and quote the pattern: {msg}"
    );
}

#[test]
fn regex_directive_must_be_a_string() {
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key:
    $jig/regex: true
";
    let err = parse_manifest_documents(yaml).unwrap_err();
    assert!(
        format!("{err:#}").contains("must be a string"),
        "error should say the pattern has to be a string: {err:#}"
    );
}

#[test]
fn a_regex_matcher_cannot_have_siblings() {
    // `{$jig/regex: '...', other: value}` has no meaning, and silently ignoring the sibling is the
    // failure class this guard exists to close.
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key:
    $jig/regex: '^ok$'
    stray: value
";
    let err = parse_manifest_documents(yaml).unwrap_err();
    assert!(
        format!("{err:#}").contains("stray"),
        "error should name the sibling key: {err:#}"
    );
}

#[test]
fn misspelled_directive_names_every_known_directive() {
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key:
    $jig/regexp: '^ok$'
";
    let err = parse_manifest_documents(yaml).unwrap_err();
    let msg = format!("{err:#}");
    // Quoted, because the unquoted form is a substring of the typo and would assert nothing.
    assert!(
        msg.contains("'$jig/regexp'")
            && msg.contains("'$jig/exact'")
            && msg.contains("'$jig/regex'"),
        "a typo should list what jig does know: {msg}"
    );
}

#[test]
fn directive_nested_deep_in_an_apply_document_is_still_caught() {
    let yaml = r"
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
            $jig/exact: true
";
    let err = parse_manifest_documents(yaml).unwrap_err();
    assert!(format!("{err:#}").contains("not labelled as an assertion"));
}

// Every one of these is a mistake that would otherwise be a mismatch rediscovered on every poll,
// so the assertion runs to the task deadline and then reports something far from the typo.

#[test]
fn an_empty_lines_matcher_is_rejected() {
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: c
  labels:
    jig.stackable.tech/assertion: match
data:
  conf:
    $jig/lines: []
";
    let err = format!(
        "{:#}",
        parse_manifest_documents(yaml).expect_err("the manifest should be rejected")
    );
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
    jig.stackable.tech/assertion: match
data:
  conf:
    $jig/lines: ["alpha\nbeta"]
"#;
    let err = format!(
        "{:#}",
        parse_manifest_documents(yaml).expect_err("the manifest should be rejected")
    );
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
    jig.stackable.tech/assertion: match
data:
  conf:
    $jig/lines: ["alpha"]
    other: value
"#;
    let err = format!(
        "{:#}",
        parse_manifest_documents(yaml).expect_err("the manifest should be rejected")
    );
    assert!(err.contains("only key"), "{err}");
}

/// The contents become the value, whatever they contain.
///
/// Resolution happens after parsing precisely so a fixture full of quotes, braces, tabs and
/// newlines cannot change the document's shape — `awkward-fixture.txt` is what would break a
/// templating approach, including a `{{ ... }}` that must survive as literal text.
#[test]
fn from_file_takes_the_value_from_disk() {
    let fixtures = std::path::Path::new("tests/fixtures");
    let expected = std::fs::read_to_string(fixtures.join("awkward-fixture.txt")).unwrap();

    let mut docs = parse_manifest_documents(
        r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: fixture
data:
  awkward.txt:
    $jig/fromFile: awkward-fixture.txt
",
    )
    .unwrap();

    let ManifestDocument::Apply(value) = &mut docs[0] else {
        panic!("expected a document to apply");
    };
    jig_core::manifest::resolve_from_file(value, fixtures).unwrap();

    assert_eq!(
        value
            .get("data")
            .and_then(|d| d.get("awkward.txt"))
            .and_then(|v| v.as_str()),
        Some(expected.as_str()),
        "the file's bytes, unaltered"
    );
}

/// A missing file names the path and says where paths are resolved from, because getting that
/// wrong is the mistake this directive exists to remove.
#[test]
fn from_file_reports_a_missing_file() {
    let mut docs = parse_manifest_documents(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\ndata:\n  k:\n    $jig/fromFile: nope.txt\n",
    )
    .unwrap();

    let ManifestDocument::Apply(value) = &mut docs[0] else {
        panic!("expected a document to apply");
    };
    let err = format!(
        "{:#}",
        jig_core::manifest::resolve_from_file(value, std::path::Path::new("tests/fixtures"))
            .unwrap_err()
    );
    assert!(err.contains("nope.txt"), "should name the path: {err}");
    assert!(
        err.contains("case directory"),
        "should say what the path is relative to: {err}"
    );
}

/// Each directive belongs in one kind of document, and the wrong one is a parse error rather than
/// something discovered against a live cluster.
#[test]
fn a_directive_in_the_wrong_kind_of_document_is_rejected() {
    // `$jig/fromFile` builds a value to apply, so it means nothing in an assertion.
    let err = parse_manifest_documents(
        r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: x
  labels:
    jig.stackable.tech/assertion: match
data:
  k:
    $jig/fromFile: some.txt
",
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("$jig/fromFile") && msg.contains("assertion"),
        "should say it does not belong in an assertion: {msg}"
    );

    // And the reverse, which is the destructive direction: this would reach the API server.
    let err = parse_manifest_documents(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\ndata:\n  k:\n    $jig/regex: '.*'\n",
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("$jig/regex") && msg.contains("applied to the cluster"),
        "should say it would be applied: {msg}"
    );
}

/// A path that escapes the case directory is rejected at parse time.
#[test]
fn from_file_rejects_paths_outside_the_case() {
    for path in ["/etc/passwd", "../../secrets.txt"] {
        let err = parse_manifest_documents(&format!(
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\ndata:\n  k:\n    $jig/fromFile: {path}\n"
        ))
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("relative to the case directory"),
            "{path} should be rejected: {msg}"
        );
    }
}

/// `$jig/fromFile` replaces the value, so a sibling key has nothing to mean.
#[test]
fn from_file_rejects_sibling_keys() {
    let err = parse_manifest_documents(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\ndata:\n  k:\n    $jig/fromFile: a.txt\n    other: 1\n",
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("only key"), "should say so: {msg}");
}

/// The hint has to name a label value that is accepted, or following it leads to the next error.
#[test]
fn an_assertion_directive_without_the_label_names_the_label_to_add() {
    let err = parse_manifest_documents(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\ndata:\n  k: {$jig/notEmpty: true}\n",
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("jig.stackable.tech/assertion: match"), "{msg}");
}

/// `$jig/notEmpty: false` would be a matcher whose payload flips its meaning, and "must be empty"
/// is already spelled exactly as `key: ""`.
#[test]
fn not_empty_false_is_rejected() {
    let err = parse_manifest_documents(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\n  labels:\n    jig.stackable.tech/assertion: match\ndata:\n  k: {$jig/notEmpty: false}\n",
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("asserts nothing"), "{msg}");
}

/// The quoted-string trap `$jig/exact` already guards against.
#[test]
fn not_empty_must_be_a_bool() {
    let err = parse_manifest_documents(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\n  labels:\n    jig.stackable.tech/assertion: match\ndata:\n  k: {$jig/notEmpty: \"true\"}\n",
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("must be true"), "{msg}");
}

/// Everything a parse directive can get wrong is caught at load time. A selector naming an element
/// no document contains is indistinguishable from a real absence at match time, so it would poll to
/// the task deadline before saying anything.
fn assertion_with(data: &str) -> String {
    format!(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\n  labels:\n    \
         jig.stackable.tech/assertion: match\ndata:\n{data}"
    )
}

#[test]
fn a_selector_missing_its_bracket_is_rejected_at_parse_time() {
    let err = parse_manifest_documents(&assertion_with(
        "  f.xml:\n    $jig/xml:\n      configuration:\n        property[name=a: v\n",
    ))
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("closing ']'"), "{msg}");
}

#[test]
fn a_selector_without_a_field_is_rejected() {
    let err = parse_manifest_documents(&assertion_with(
        "  f.xml:\n    $jig/xml:\n      configuration:\n        property[name]: v\n",
    ))
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("[field=value]"), "{msg}");
}

#[test]
fn selectors_on_one_element_must_agree_on_the_fields() {
    let err = parse_manifest_documents(&assertion_with(
        "  f.xml:\n    $jig/xml:\n      c:\n        property[@name=a]: 1\n        property[@id=b]: 2\n",
    ))
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("identified by the same fields"), "{msg}");
}

#[test]
fn an_element_cannot_be_declared_both_plainly_and_with_a_selector() {
    let err = parse_manifest_documents(&assertion_with(
        "  f.xml:\n    $jig/xml:\n      c:\n        property: x\n        property[@name=a]: 1\n",
    ))
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("both plainly and with a selector"), "{msg}");
}

/// A YAML key may contain `[`, so jig cannot tell a selector from a key spelled that way. Rejected
/// rather than read as a key, which would wait out the deadline on a field that is not there.
#[test]
fn a_selector_in_a_yaml_document_is_rejected_with_the_reason() {
    let err = parse_manifest_documents(&assertion_with(
        "  f.yaml:\n    $jig/yaml:\n      sinks[name=out]: x\n",
    ))
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("only available for XML"), "{msg}");
}

fn status_assertion(status: &str) -> String {
    format!(
        "apiVersion: v1\nkind: Pod\nmetadata:\n  name: x\n  labels:\n    \
         jig.stackable.tech/assertion: match\nstatus:\n{status}"
    )
}

#[test]
fn a_list_selector_loads() {
    parse_manifest_documents(&status_assertion(
        "  conditions[type=Ready]:\n    status: \"True\"\n  containerStatuses[name=x]: {}\n",
    ))
    .expect("a well-formed selector with a mapping of fields must load");
}

#[test]
fn a_mistyped_list_selector_is_rejected_at_parse_time() {
    let err = parse_manifest_documents(&status_assertion(
        "  conditions[type=Ready:\n    status: \"True\"\n",
    ))
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("closing ']'"), "{msg}");
}

/// A free-form map such as a config override may hold a key containing `[`, and with a scalar or a
/// matcher on the right it can only be that key, since a list element is a mapping.
#[test]
fn a_bracketed_key_with_a_scalar_is_a_literal_key() {
    for entry in [
        "a[b=c]: \"1\"",
        "list[0]: x",
        "conditions[type=Ready: \"True\"",
        "a[b=c]: {$jig/notEmpty: true}",
    ] {
        parse_manifest_documents(&status_assertion(&format!("  {entry}\n")))
            .unwrap_or_else(|err| panic!("{entry}: {err:#}"));
    }
}

#[test]
fn a_bracketed_key_with_a_mapping_must_be_a_well_formed_selector() {
    let err = parse_manifest_documents(&status_assertion("  conditions[type]:\n    status: x\n"))
        .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("[field=value]"), "{msg}");
}

#[test]
fn a_list_selector_cannot_redeclare_its_own_field() {
    let err = parse_manifest_documents(&status_assertion(
        "  conditions[type=Ready]:\n    type: Initialized\n",
    ))
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("already says what 'type' is"), "{msg}");
}

#[test]
fn a_two_field_selector_cannot_redeclare_its_second_field() {
    let err = parse_manifest_documents(&status_assertion(
        "  ports[port=8080,protocol=TCP]:\n    protocol: UDP\n",
    ))
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("already says what 'protocol' is"), "{msg}");
}

/// An applied document is sent to the API server as written, so a key there is never a selector.
#[test]
fn a_selector_shaped_key_in_an_applied_document_is_left_alone() {
    parse_manifest_documents(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\ndata:\n  a[b: c\n",
    )
    .expect("an applied document carries no selectors");
}

#[test]
fn a_parse_directive_needs_a_structure_to_match() {
    let err = parse_manifest_documents(&assertion_with("  f.xml:\n    $jig/xml: some text\n"))
        .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("must be a mapping"), "{msg}");
}

#[test]
fn json_and_yaml_take_a_list_or_a_scalar() {
    for body in [
        "  f:\n    $jig/json:\n      - n: 6\n",
        "  f:\n    $jig/json: true\n",
        "  f:\n    $jig/yaml: [a, b]\n",
    ] {
        parse_manifest_documents(&assertion_with(body)).unwrap_or_else(|e| panic!("{body}: {e:#}"));
    }
}

#[test]
fn a_selector_inside_a_json_list_is_still_rejected() {
    let err = parse_manifest_documents(&assertion_with(
        "  f:\n    $jig/json:\n      - item[id=a]: {}\n",
    ))
    .unwrap_err();
    assert!(format!("{err:#}").contains("selector"), "{err:#}");
}

#[test]
fn a_parse_directive_replaces_the_value_so_it_takes_no_siblings() {
    let err = parse_manifest_documents(&assertion_with(
        "  f.xml:\n    $jig/xml:\n      c: {}\n    other: 1\n",
    ))
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("only key"), "{msg}");
}

#[test]
fn a_well_formed_parse_directive_loads() {
    parse_manifest_documents(&assertion_with(
        "  f.xml:\n    $jig/xml:\n      configuration:\n        property[name=a]:\n          value: v\n",
    ))
    .expect("this must be the shape the ports use");
}

// A directive is only ever a mapping key, so a string spelling one is a mistake that would
// otherwise apply literal text or compare against it.

fn parse_error(yaml: &str) -> String {
    format!(
        "{:#}",
        parse_manifest_documents(yaml).expect_err("the manifest should be rejected")
    )
}

#[test]
fn a_matcher_written_as_a_string_is_rejected_with_the_mapping_form() {
    let msg = parse_error(
        r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key: "$jig/regex: ^abc"
"#,
    );
    assert!(
        msg.contains("'key'") && msg.contains("key: {$jig/regex: '^abc'}"),
        "should name the key and show the mapping form: {msg}"
    );
}

#[test]
fn a_bare_directive_string_shows_the_value_it_takes() {
    let msg = parse_error(
        r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key: "$jig/notEmpty"
"#,
    );
    assert!(
        msg.contains("key: {$jig/notEmpty: true}"),
        "should show the mapping form: {msg}"
    );
}

#[test]
fn from_file_written_as_a_string_is_rejected_in_an_applied_document() {
    let msg = parse_error(
        r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
data:
  licence: "$jig/fromFile: licence.txt"
"#,
    );
    assert!(
        msg.contains("licence: {$jig/fromFile: 'licence.txt'}"),
        "should show the mapping form: {msg}"
    );
}

#[test]
fn a_directive_string_in_a_list_is_rejected() {
    let msg = parse_error(
        r#"
apiVersion: v1
kind: Pod
metadata:
  name: my-pod
  labels:
    jig.stackable.tech/assertion: match
spec:
  containers:
    - name: main
      args:
        - "$jig/regex: --port=[0-9]+"
"#,
    );
    assert!(msg.contains("- {$jig/regex: '--port=[0-9]+'}"), "{msg}");
}

#[test]
fn an_unknown_directive_string_lists_the_known_ones() {
    let msg = parse_error(
        r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key: "$jig/glob: abc*"
"#,
    );
    assert!(
        msg.contains("'$jig/glob'") && msg.contains("'$jig/regex'"),
        "{msg}"
    );
}

#[test]
fn a_string_mentioning_a_directive_after_its_start_is_left_alone() {
    let yaml = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: scripts
data:
  run.sh: |
    #!/bin/sh
    $jig/bin/start --config "$jig/conf"
  note: "see $jig/regex in the reference"
"#;
    let docs = parse_manifest_documents(yaml).unwrap();
    assert!(matches!(&docs[0], ManifestDocument::Apply(_)));
}

#[test]
fn a_directive_name_in_the_wrong_case_suggests_the_right_one() {
    let msg = parse_error(
        r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key:
    $jig/notempty: true
",
    );
    assert!(msg.contains("did you mean '$jig/notEmpty'"), "{msg}");
}

#[test]
fn a_misspelled_directive_prefix_is_rejected() {
    for key in ["$JIG/regex", "$jig.regex", "$jig:regex", "$Jig/regex"] {
        let yaml = format!(
            r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key:
    '{key}': '^ok$'
"
        );
        let msg = parse_error(&yaml);
        assert!(
            msg.contains(&format!("'{key}'")) && msg.contains("did you mean '$jig/regex'"),
            "{key}: {msg}"
        );
    }
}

#[test]
fn the_assertion_label_outside_metadata_labels_is_rejected() {
    for placement in [
        "metadata:\n  name: my-config\n  annotations:\n    jig.stackable.tech/assertion: match\n",
        "metadata:\n  name: my-config\nlabels:\n  jig.stackable.tech/assertion: match\n",
        "metadata:\n  name: my-config\njig.stackable.tech/assertion: match\n",
    ] {
        let yaml = format!("apiVersion: v1\nkind: ConfigMap\n{placement}data:\n  key: value\n");
        let msg = parse_error(&yaml);
        assert!(
            msg.contains("metadata.labels"),
            "should say where the label goes: {msg}"
        );
    }
}

#[test]
fn keys_that_only_start_like_a_directive_are_left_alone() {
    let yaml = r#"
apiVersion: example.com/v1
kind: Thing
metadata:
  name: thing
spec:
  vars:
    $jig_home: /opt
  $jigsaw: "1"
"#;
    let docs = parse_manifest_documents(yaml).unwrap();
    assert!(matches!(&docs[0], ManifestDocument::Apply(_)));
}

#[test]
fn a_directive_name_with_a_separator_suggests_the_right_one() {
    for (key, meant) in [
        ("$jig/not_empty", "$jig/notEmpty"),
        ("$jig/from-file", "$jig/fromFile"),
        ("$jig_not_empty", "$jig/notEmpty"),
    ] {
        let yaml = format!(
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\ndata:\n  key:\n    {key}: x\n"
        );
        let msg = parse_error(&yaml);
        assert!(
            msg.contains(&format!("did you mean '{meant}'")),
            "{key}: {msg}"
        );
    }
}

#[test]
fn an_embedded_document_directive_as_a_string_shows_a_valid_mapping_form() {
    let msg = parse_error(
        r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  config.yaml: "$jig/yaml: a: b"
"#,
    );
    assert!(msg.contains("config.yaml: {$jig/yaml: ...}"), "{msg}");
}

#[test]
fn exact_as_a_string_says_it_is_a_sibling_key() {
    let msg = parse_error(
        r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data: "$jig/exact"
"#,
    );
    assert!(
        msg.contains("add '$jig/exact: true' to that mapping"),
        "{msg}"
    );
}

#[test]
fn a_line_that_really_starts_with_the_prefix_points_at_regex() {
    let msg = parse_error(
        r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  run.sh:
    $jig/lines:
      - "$jig/foo is the path"
"#,
    );
    assert!(msg.contains(r"{$jig/regex: '\$jig/...'}"), "{msg}");
}

#[test]
fn the_assertion_label_below_the_top_level_metadata_is_content() {
    for yaml in [
        // A pod template's labels belong to the pods.
        r"
apiVersion: apps/v1
kind: Deployment
metadata:
  name: d
spec:
  template:
    metadata:
      labels:
        jig.stackable.tech/assertion: match
",
        // Each item of a List has metadata of its own.
        r"
apiVersion: v1
kind: List
items:
  - apiVersion: v1
    kind: ConfigMap
    metadata:
      name: c
      labels:
        jig.stackable.tech/assertion: match
",
        // An embedded manifest asserted as parsed content.
        r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: c
  labels:
    jig.stackable.tech/assertion: match
data:
  manifest.yaml:
    $jig/yaml:
      metadata:
        labels:
          jig.stackable.tech/assertion: match
",
    ] {
        parse_manifest_documents(yaml).unwrap();
    }
}

fn only_assertion(yaml: &str) -> jig_core::manifest::AssertionSpec {
    parse_manifest_documents(yaml)
        .expect("the document must parse")
        .into_iter()
        .find_map(|document| match document {
            ManifestDocument::Assert(spec) => Some(spec),
            ManifestDocument::Apply(_) => None,
        })
        .expect("the document must be an assertion")
}

#[test]
fn all_assertion_selects_by_its_other_labels() {
    let spec = only_assertion(
        r"
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: all
    app.kubernetes.io/name: airflow
    app.kubernetes.io/instance: airflow
status:
  succeeded: 1
",
    );
    assert_eq!(
        spec.claim,
        Claim::All {
            labels: vec![
                ("app.kubernetes.io/name".to_string(), "airflow".to_string()),
                (
                    "app.kubernetes.io/instance".to_string(),
                    "airflow".to_string()
                ),
            ],
            count: None,
        }
    );
    assert_eq!(
        spec.label_selector().as_deref(),
        Some("app.kubernetes.io/name=airflow,app.kubernetes.io/instance=airflow")
    );
    assert_eq!(
        spec.subject(),
        "*[app.kubernetes.io/name=airflow,app.kubernetes.io/instance=airflow]"
    );
}

#[test]
fn all_assertion_without_other_labels_selects_the_whole_kind() {
    let spec = only_assertion(
        r"
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: all
",
    );
    assert_eq!(
        spec.claim,
        Claim::All {
            labels: vec![],
            count: None
        }
    );
    assert_eq!(spec.label_selector(), None);
    assert_eq!(spec.subject(), "*");
}

#[test]
fn all_assertion_cannot_name_an_object() {
    let error = parse_manifest_documents(
        r"
apiVersion: batch/v1
kind: Job
metadata:
  name: setup
  labels:
    jig.stackable.tech/assertion: all
",
    )
    .expect_err("a name and 'all' contradict each other");
    let message = format!("{error:#}");
    assert!(message.contains("cannot also name one"), "{message}");
    assert!(message.contains("'match'"), "{message}");
}

fn all_assertion_selector_label_error(label: &str) -> String {
    let error = parse_manifest_documents(&format!(
        "apiVersion: batch/v1\nkind: Job\nmetadata:\n  labels:\n    \
         jig.stackable.tech/assertion: all\n    {label}\n"
    ))
    .expect_err("a selector label must be a string");
    format!("{error:#}")
}

#[test]
fn all_assertion_refuses_a_matcher_in_its_selector() {
    let message = all_assertion_selector_label_error("tier: {$jig/regex: 'a.*'}");
    assert!(message.contains("not matchers"), "{message}");
    assert!(message.contains("'match'"), "{message}");
    assert!(!message.contains("Quote it"), "{message}");
    assert!(!message.contains("Mapping"), "{message}");
}

#[test]
fn all_assertion_asks_for_a_bare_scalar_label_to_be_quoted() {
    for (label, shown) in [("replicated: true", "true"), ("port: 8080", "8080")] {
        let message = all_assertion_selector_label_error(label);
        assert!(
            message.contains(&format!("{shown} is not one. Quote it")),
            "{label}: {message}"
        );
        assert!(!message.contains("Bool"), "{label}: {message}");
        assert!(!message.contains("Number"), "{label}: {message}");
    }
}

#[test]
fn all_assertion_reads_its_count_and_leaves_it_out_of_the_selector() {
    let spec = only_assertion(
        r#"
apiVersion: v1
kind: Pod
metadata:
  labels:
    jig.stackable.tech/assertion: all
    jig.stackable.tech/count: "3"
    app: zookeeper
"#,
    );
    assert_eq!(
        spec.claim,
        Claim::All {
            labels: vec![("app".to_string(), "zookeeper".to_string())],
            count: Some(3),
        }
    );
    assert_eq!(spec.label_selector().as_deref(), Some("app=zookeeper"));
}

fn count_label_error(labels: &str) -> String {
    let error = parse_manifest_documents(&format!(
        "apiVersion: v1\nkind: Pod\nmetadata:\n  labels:\n{labels}"
    ))
    .expect_err("the count label must be refused");
    format!("{error:#}")
}

#[test]
fn a_count_needs_an_all_assertion() {
    for labels in [
        "    jig.stackable.tech/count: \"3\"\n",
        "    jig.stackable.tech/assertion: match\n    jig.stackable.tech/count: \"3\"\n",
    ] {
        let message = count_label_error(labels);
        assert!(
            message.contains("counts the objects an 'all' assertion selects"),
            "{labels}: {message}"
        );
    }
}

#[test]
fn a_count_has_to_be_a_whole_number() {
    for value in ["\"-1\"", "\"+3\"", "\"three\"", "\"\""] {
        let message = count_label_error(&format!(
            "    jig.stackable.tech/assertion: all\n    jig.stackable.tech/count: {value}\n"
        ));
        assert!(
            message.contains("must be a whole number"),
            "{value}: {message}"
        );
    }
}

#[test]
fn a_count_of_zero_selects_by_labels_alone() {
    let spec = only_assertion(
        r#"
apiVersion: v1
kind: Pod
metadata:
  namespace: "{{ namespace }}"
  labels:
    jig.stackable.tech/assertion: all
    jig.stackable.tech/count: "0"
    spark-role: driver
"#,
    );
    assert_eq!(
        spec.claim,
        Claim::All {
            labels: vec![("spark-role".to_string(), "driver".to_string())],
            count: Some(0),
        }
    );
}

/// No object is left to check a field against, so a declared one would look like a claim.
#[test]
fn a_count_of_zero_refuses_fields_to_check() {
    for (extra, field) in [
        ("status:\n  phase: Running\n", "'status'"),
        ("  annotations:\n    a: b\n", "'metadata.annotations'"),
    ] {
        let error = parse_manifest_documents(&format!(
            "apiVersion: v1\nkind: Pod\nmetadata:\n  labels:\n    \
             jig.stackable.tech/assertion: all\n    jig.stackable.tech/count: \"0\"\n{extra}"
        ))
        .expect_err("a field under a count of 0 must be refused");
        let message = format!("{error:#}");
        assert!(
            message.contains(&format!("nothing to check {field} against")),
            "{message}"
        );
    }
}

#[test]
fn an_unquoted_count_is_asked_to_be_quoted() {
    let error = parse_manifest_documents(
        "apiVersion: v1\nkind: Pod\nmetadata:\n  labels:\n    \
         jig.stackable.tech/assertion: all\n    jig.stackable.tech/count: 3\n",
    )
    .expect_err("an unquoted count is a YAML number");
    let message = format!("{error:#}");
    assert!(message.contains("3 is not one. Quote it"), "{message}");
}

#[test]
fn match_assertion_without_a_name_points_at_all() {
    let error = parse_manifest_documents(
        r"
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: match
    app: airflow
",
    )
    .expect_err("a named assertion needs its name");
    let message = format!("{error:#}");
    assert!(message.contains("missing metadata.name"), "{message}");
    assert!(
        message.contains("jig.stackable.tech/assertion: all"),
        "{message}"
    );
}

#[test]
fn all_assertion_on_a_cluster_scoped_kind_is_refused() {
    let spec = only_assertion(
        r"
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  labels:
    jig.stackable.tech/assertion: all
",
    );
    let error = spec
        .check_namespace(
            &["test-ns"],
            Some(jig_core::reactor::ResourceScope::Cluster),
        )
        .expect_err("a cluster-wide list is not the run's");
    assert!(format!("{error:#}").contains("cluster-scoped"), "{error:#}");
    spec.check_namespace(
        &["test-ns"],
        Some(jig_core::reactor::ResourceScope::Namespaced),
    )
    .expect("a namespaced kind is read from the run's namespace");
}

/// The value is quoted as YAML, and the note about bools is there only for a bool.
#[test]
fn a_wrong_assertion_label_is_quoted_as_written() {
    let label = |value: &str| {
        let yaml = format!(
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: c\n  labels:\n    jig.stackable.tech/assertion: {value}\n"
        );
        format!("{:#}", parse_manifest_documents(&yaml).unwrap_err())
    };

    let misspelt = label("exist");
    assert!(misspelt.contains("got 'exist'"), "{misspelt}");
    assert!(!misspelt.contains("bool"), "{misspelt}");

    let unquoted = label("true");
    assert!(
        unquoted.contains("got true, which unquoted is a YAML bool, not a string"),
        "{unquoted}"
    );
}

#[test]
fn the_exists_assertion_label_names_its_new_value() {
    let yaml = r"
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: exists
";
    let msg = format!("{:#}", parse_manifest_documents(yaml).unwrap_err());
    assert!(
        msg.contains(
            "'jig.stackable.tech/assertion: exists' was renamed to \
             'jig.stackable.tech/assertion: match'"
        ),
        "{msg}"
    );
}

#[rstest::rstest]
#[case::same_as_not_a_string("readyReplicas: {$jig/sameAs: 3}", "takes the path")]
#[case::same_as_bad_path("readyReplicas: {$jig/sameAs: 'spec.containers[0'}", "never closed")]
#[case::same_as_sibling(
    "readyReplicas:\n    $jig/sameAs: spec.replicas\n    other: 1",
    "only key"
)]
#[case::same_as_itself("readyReplicas: {$jig/sameAs: status.readyReplicas}", "with itself")]
#[case::absent_false("finalizers: {$jig/absent: false}", "asserts nothing")]
#[case::absent_quoted("finalizers: {$jig/absent: \"true\"}", "must be true")]
#[case::absent_under_selector(
    "conditions[type=Degraded]: {$jig/absent: true}",
    "would always pass"
)]
fn a_malformed_field_matcher_is_rejected_at_parse_time(#[case] entry: &str, #[case] says: &str) {
    let err = parse_manifest_documents(&status_assertion(&format!("  {entry}\n"))).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains(says), "{entry}: {msg}");
}

/// The quoting and selector spelling of the path do not hide that it names the field itself.
#[test]
fn a_same_as_naming_itself_is_found_through_a_selector() {
    let err = parse_manifest_documents(&status_assertion(
        "  conditions[type=Ready]:\n    status: {$jig/sameAs: 'status.conditions[type=Ready].status'}\n",
    ))
    .unwrap_err();
    assert!(format!("{err:#}").contains("with itself"), "{err:#}");
}

#[test]
fn well_formed_field_matchers_parse() {
    parse_manifest_documents(&status_assertion(
        "  readyReplicas: {$jig/sameAs: spec.replicas}\n  config:\n    segment.ms: {$jig/absent: true}\n",
    ))
    .unwrap();
}

#[test]
fn every_directive_with_a_sibling_key_is_rejected_with_the_same_message() {
    let matchers = [
        "$jig/regex: \"a.*\"",
        "$jig/contains: \"a\"",
        "$jig/lines: [a]",
        "$jig/notEmpty: true",
        "$jig/sameAs: data.other",
        "$jig/absent: true",
        "$jig/yaml: {a: b}",
    ];
    for matcher in matchers {
        let err = parse_manifest_documents(&assertion_with(&format!(
            "  f:\n    {matcher}\n    extra: x\n"
        )))
        .expect_err("a matcher with a sibling key should be rejected");
        let directive = matcher.split(':').next().unwrap_or_default();
        assert!(
            format!("{err:#}").ends_with(&format!(
                "'{directive}' replaces the value it stands in for, so it must be the only key, \
                 but this mapping also declares 'extra'. Move them up a level, or drop \
                 '{directive}'"
            )),
            "{matcher}: {err:#}"
        );
    }

    let err = parse_manifest_documents(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: x\ndata:\n  f:\n    \
         $jig/fromFile: f.txt\n    extra: x\n",
    )
    .expect_err("fromFile with a sibling key should be rejected");
    assert!(
        format!("{err:#}")
            .ends_with("also declares 'extra'. Move them up a level, or drop '$jig/fromFile'"),
        "{err:#}"
    );
}

/// Every value contains the empty string, so `{$jig/contains: ""}` would pass whatever the field
/// holds.
#[test]
fn an_empty_contains_is_rejected() {
    let err = parse_manifest_documents(&assertion_with("  f: {$jig/contains: \"\"}\n"))
        .expect_err("an empty text should be rejected");
    assert!(
        format!("{err:#}").contains("'$jig/contains' is empty"),
        "{err:#}"
    );
}

/// An unquoted `8080` is a YAML number. Read as its digits it would work, but so would every other
/// payload type nobody meant, so the parser asks for a string.
#[rstest::rstest]
#[case::number("{$jig/contains: 8080}")]
#[case::list("{$jig/contains: [a, b]}")]
#[case::null("{$jig/contains: null}")]
fn contains_takes_a_string(#[case] matcher: &str) {
    let err = parse_manifest_documents(&assertion_with(&format!("  f: {matcher}\n")))
        .expect_err("a non-string text should be rejected");
    assert!(format!("{err:#}").contains("as a string"), "{err:#}");
}

#[test]
fn contains_inside_an_embedded_document_is_checked_too() {
    let err = parse_manifest_documents(&assertion_with(
        "  f:\n    $jig/json:\n      message: {$jig/contains: \"\"}\n",
    ))
    .expect_err("an empty text inside $jig/json should be rejected");
    assert!(
        format!("{err:#}").contains("'$jig/contains' is empty"),
        "{err:#}"
    );
}

#[test]
fn a_contains_written_as_a_string_names_the_mapping_form() {
    let err = parse_manifest_documents(&assertion_with("  f: \"$jig/contains: abc\"\n"))
        .expect_err("a directive in a string should be rejected");
    assert!(
        format!("{err:#}").contains("{$jig/contains: 'abc'}"),
        "{err:#}"
    );
}
