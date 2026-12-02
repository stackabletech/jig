use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use jig_core::config::{CommandLineValues, Scenario, TestCase};

/// A case directory holding `files`, with the scenario in `case.yaml`.
fn case_with(name: &str, files: &[(&str, &str)]) -> TestCase {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("render-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the target directory must be writable");
    for (file, content) in files {
        std::fs::write(dir.join(file), content).expect("the case directory must be writable");
    }
    TestCase {
        name: name.to_string(),
        scenario_file: dir.join("case.yaml"),
        dir,
    }
}

fn render(case: &TestCase) -> (String, anyhow::Result<()>) {
    let scenario = Scenario::from_file(&case.scenario_file).expect("the scenario must load");
    let mut out = String::new();
    let result = jig_core::render::render(
        case,
        &scenario,
        &HashMap::new(),
        &HashMap::new(),
        &HashMap::new(),
        &CommandLineValues::default(),
        &mut out,
    );
    (out, result)
}

fn missing(case: &TestCase, file: &str) -> PathBuf {
    case.dir.join(file)
}

/// A preview that skips a file it cannot read shows less than the run will apply, and exits 0 on
/// the case most likely to be wrong.
#[test]
fn a_manifest_that_cannot_be_read_fails_and_names_the_file() {
    let case = case_with(
        "unreadable-manifest",
        &[(
            "case.yaml",
            "tasks:\n  - id: apply\n    steps:\n      - manifests: not-there.yaml\n",
        )],
    );

    let (_, result) = render(&case);

    let error = format!("{:#}", result.expect_err("a missing manifest must fail"));
    assert!(
        error.contains(&missing(&case, "not-there.yaml").display().to_string()),
        "{error}"
    );
}

#[test]
fn helm_values_that_cannot_be_read_fail_and_name_the_file() {
    let case = case_with(
        "unreadable-values",
        &[(
            "case.yaml",
            "tasks:\n  - id: install\n    steps:\n      - helm:\n          release: r\n          \
             chart: ./chart\n          values: not-there.yaml\n",
        )],
    );

    let (_, result) = render(&case);

    let error = format!("{:#}", result.expect_err("missing values must fail"));
    assert!(
        error.contains(&missing(&case, "not-there.yaml").display().to_string()),
        "{error}"
    );
}

/// The document is what explains the parse error, so it is there for the caller to print first.
#[test]
fn a_document_that_does_not_parse_is_written_before_the_error() {
    let case = case_with(
        "unparseable",
        &[
            (
                "case.yaml",
                "tasks:\n  - id: apply\n    steps:\n      - manifests: cm.yaml\n",
            ),
            (
                "cm.yaml",
                "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: cm\n  labels:\n    \
                 jig.stackable.tech/assertion: sometimes\n",
            ),
        ],
    );

    let (out, result) = render(&case);

    assert!(result.is_err(), "{out}");
    assert!(
        out.contains("jig.stackable.tech/assertion: sometimes"),
        "{out}"
    );
}

/// The preview names the object the run reads, not the template naming it.
#[test]
fn a_var_binding_is_shown_rendered() {
    let case = case_with(
        "templated-binding",
        &[(
            "case.yaml",
            r"tasks:
  - id: check
    vars:
      port:
        apiVersion: v1
        kind: Service
        name: '{{ namespace }}-zk'
        field: spec.ports[0].port
    steps: []
",
        )],
    );

    let (out, result) = render(&case);

    result.expect("the case must render");
    assert!(
        out.contains("# reads port: Service/jig-preview-ns-zk.spec.ports[0].port\n"),
        "{out}"
    );
}

/// No cluster to read a binding from, so the binding itself is what the preview shows.
#[test]
fn a_var_renders_as_the_binding_it_would_read() {
    let case = case_with(
        "vars",
        &[(
            "case.yaml",
            r"tasks:
  - id: check
    vars:
      port:
        apiVersion: v1
        kind: Service
        name: zk
        field: spec.ports[0].port
    steps:
      - run: echo {{ vars.port }} in {{ namespace }}
",
        )],
    );

    let (out, result) = render(&case);

    result.expect("the case must render");
    assert!(
        out.contains("# reads port: Service/zk.spec.ports[0].port\n"),
        "{out}"
    );
    assert!(
        out.contains("echo <Service/zk.spec.ports[0].port> in jig-preview-ns\n"),
        "{out}"
    );
}

#[test]
fn a_patch_is_headed_by_its_rendered_target() {
    let case = case_with(
        "patch-target",
        &[(
            "case.yaml",
            "tasks:\n  - id: patch\n    steps:\n      - patch:\n          apiVersion: v1\n          \
             kind: ConfigMap\n          metadata:\n            name: \"{{ namespace }}-cm\"\n          \
             data:\n            a: b\n",
        )],
    );

    let (out, result) = render(&case);

    result.expect("the case must render");
    assert!(
        out.contains("# patch: ConfigMap/jig-preview-ns-cm\n"),
        "{out}"
    );
}

#[test]
fn a_delete_is_headed_by_its_rendered_target() {
    let case = case_with(
        "delete-target",
        &[(
            "case.yaml",
            "tasks:\n  - id: delete\n    steps:\n      - delete:\n          apiVersion: v1\n          \
             kind: ConfigMap\n          metadata:\n            name: \"{{ namespace }}-cm\"\n      \
             - delete:\n          apiVersion: v1\n          kind: Pod\n          metadata:\n            \
             name: \"{{ namespace }}-pod\"\n        recreated: 30s\n",
        )],
    );

    let (out, result) = render(&case);

    result.expect("the case must render");
    assert!(
        out.contains("# delete: ConfigMap/jig-preview-ns-cm\n"),
        "{out}"
    );
    assert!(
        out.contains("# delete: Pod/jig-preview-ns-pod, recreated within 30s\n"),
        "{out}"
    );
}

/// jig passes the case's release file to the upgrade too, and a preview without it names a command
/// stackablectl refuses for a release only that file defines.
#[test]
fn an_operators_step_is_shown_with_the_cases_release_file() {
    let case = case_with(
        "operators-release-file",
        &[(
            "case.yaml",
            "exclusive: true
operators: {release: \"26.11\", install: [zookeeper], release_file: releases.yaml}
tasks:
  - id: upgrade
    steps:
      - operators: {release: dev}
",
        )],
    );

    let (out, result) = render(&case);

    result.expect("the case renders");
    let release_file = case.dir.join("releases.yaml").display().to_string();
    assert!(
        out.contains(&format!(
            "stackablectl release upgrade 'dev' --no-cache --release-file '{release_file}'"
        )),
        "{out}"
    );
}

#[test]
fn each_of_the_case_s_namespaces_is_named_and_rendered() {
    let case = case_with(
        "namespaces",
        &[(
            "case.yaml",
            "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - run: kubectl get cm -n {{ namespaces.tenant }}\n",
        )],
    );

    let (out, result) = render(&case);

    result.expect("the case must render");
    assert!(
        out.contains("# Namespace tenant: jig-preview-ns-tenant"),
        "{out}"
    );
    assert!(
        out.contains("kubectl get cm -n jig-preview-ns-tenant"),
        "{out}"
    );
}
