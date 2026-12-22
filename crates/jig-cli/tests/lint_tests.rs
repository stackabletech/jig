//! `jig lint` finds everything at once, which is the whole difference from `render`: render is
//! right to stop at the first problem, because you are about to read its output.

use std::process::Command;

fn lint(dir: &str, extra: &[&str]) -> (String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .arg("lint")
        .args(["--test-directory", dir, "--color", "never"])
        .args(extra)
        .output()
        .expect("jig must be runnable");
    (
        String::from_utf8_lossy(&output.stdout).to_string(),
        output.status.success(),
    )
}

const BROKEN: &str = "tests/fixtures/lintable";

#[test]
fn a_needs_naming_no_task_is_an_error() {
    let (out, ok) = lint(BROKEN, &[]);
    assert!(!ok, "a broken suite must exit non-zero");
    assert!(
        out.contains("task 'second' depends on 'first' which does not exist"),
        "{out}"
    );
}

/// A file whose documents were all commented out would pass its step having done nothing.
#[test]
fn a_manifest_with_no_documents_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "task 'install', nothing.yaml has no documents, so the step would apply and assert \
             nothing"
        ),
        "{out}"
    );
}

/// The namespace is `jig-<case>-` and 12 more characters, so the create would fail on every run.
#[test]
fn a_case_name_too_long_for_its_namespace_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "the case name is 49 characters, which makes its namespace longer than the 63 \
             Kubernetes allows. A case name can have at most 46"
        ),
        "{out}"
    );
}

#[test]
fn a_dependency_cycle_is_an_error() {
    assert!(
        lint(BROKEN, &[]).0.contains("cycle"),
        "cycles are reportable"
    );
}

#[test]
fn a_missing_manifest_or_program_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains("applies 'not-here.yaml', which does not exist"),
        "{out}"
    );
    assert!(
        out.contains("runs program 'also-not-here.py', which does not exist"),
        "a program is copied into a pod at run time, so a stat call knows sooner: {out}"
    );
}

/// The run renders a `program:` path before joining it to the case directory, so lint has to as
/// well, or `{{ test_dir }}` is reported as a directory literally named that.
#[test]
fn a_templated_program_path_is_rendered_before_it_is_checked() {
    let (out, ok) = lint("tests/fixtures/clean", &[]);
    assert!(
        ok,
        "{{ test_dir }}, a fact, a task's vars: and an unset env are resolvable at run time: {out}"
    );

    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains("runs program '{{ test_dir }}/not-shared.py' (")
            && out.contains("lintable/not-shared.py), which does not exist"),
        "a rendered path that is missing is still missing, shown as rendered: {out}"
    );
}

/// The run reads a `$jig/fromFile` only when the task applies the document, after whatever it
/// depended on.
#[test]
fn a_missing_from_file_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "task 'reads-nothing', from-file.yaml: '$jig/fromFile' names 'missing.txt', which does \
             not exist"
        ),
        "{out}"
    );

    let (out, ok) = lint("tests/fixtures/clean", &[]);
    assert!(
        ok,
        "a present file, and paths that depend on the namespace or a fact, are not findings: {out}"
    );
}

/// A task's `vars:` are read from the cluster, so lint renders them as placeholders, as `jig render`
/// does, rather than failing the manifest on them.
#[test]
fn a_manifest_reading_vars_is_rendered_and_checked() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "task 'reads-nothing-with-vars', from-file-with-vars.yaml: '$jig/fromFile' names \
             'missing-beside-vars.txt', which does not exist"
        ),
        "{out}"
    );
    assert!(!out.contains("`vars` is not defined"), "{out}");
}

/// A `vars:` binding renders as a placeholder under lint, and a numeric matcher takes it where it
/// takes a number, since the run compares the value the binding reads. A text bound is still
/// refused.
#[test]
fn a_numeric_matcher_takes_a_bound_value_and_refuses_text() {
    let (out, ok) = lint("tests/fixtures/clean", &[]);
    assert!(
        ok,
        "'$jig/gt' and '$jig/between' with vars: bounds lint clean: {out}"
    );

    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "task 'compare-with-text', text-bound.yaml: in YAML document 1: '$jig/gt' takes the \
             number to compare with"
        ),
        "{out}"
    );
}

/// Parsing the scenario checks its inline templates, and only lint opens the files they name. A
/// bound value renders as a placeholder, as a `vars:` binding does.
#[test]
fn a_file_reading_a_secret_binding_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "task 'use', leaks-token.yaml: 'token' is a secret binding, and no template renders a \
             secret"
        ),
        "{out}"
    );
    assert!(!out.contains("uses-user.yaml"), "{out}");
    assert!(!out.contains("Field `token` is not defined"), "{out}");
}

/// A step's strings are rendered when the step runs, so a typo in one fails the run after a cluster,
/// a namespace and every task before it.
#[test]
fn a_step_string_that_does_not_render_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    for step in [
        "run echo {{ vars.servr }}",
        "check check.sh {{ vars.servr }} (in somewhere)",
    ] {
        assert!(
            out.contains(&format!("task 'check', {step}: ")),
            "{step}: {out}"
        );
    }
    assert_eq!(
        out.matches("Field `servr` is not defined").count(),
        2,
        "{out}"
    );
}

/// A binding's fields are rendered before the run reads the binding, so one that does not render
/// would fail the task after a cluster, a namespace and every task before it.
#[test]
fn a_var_binding_that_does_not_render_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(out.contains("task 'bind', var 'port': name: "), "{out}");
    assert!(out.contains("no_such_const"), "{out}");
}

#[test]
fn a_preset_naming_a_missing_case_or_dimension_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(out.contains("selects case 'does-not-exist'"), "{out}");
    assert!(out.contains("pins dimension 'not_a_dimension'"), "{out}");
}

/// The one thing lint can say about whether an assertion means anything.
#[test]
fn a_pattern_that_matches_anything_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains("pattern '.*' matches any value"),
        "an anchored `.*` claims only that the field exists: {out}"
    );
    assert!(
        out.contains("only claims the value is not empty"),
        "`.+` has a better spelling and the message should say which: {out}"
    );
}

/// An empty list matches only an empty one, which a Pod and any object's metadata never carry.
#[test]
fn an_empty_list_the_api_server_drops_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    for path in ["metadata.finalizers", "spec.containers[0].env"] {
        assert!(
            out.contains(&format!("Pod/demo: '{path}: []' cannot match")),
            "{path}: {out}"
        );
    }
    assert!(!out.contains("objectOverrides"), "{out}");
    assert!(
        out.contains("Ingress/demo: 'spec.rules: []' cannot match"),
        "{out}"
    );
    assert!(
        !out.contains("Gateway/demo"),
        "a custom resource in a .k8s.io group keeps an empty list: {out}"
    );
}

/// A count of 0 under a selector nothing matched passes whether or not the objects are left. Only
/// an assertion that found objects under those labels, before it in the same task or in a task it
/// needs, clears it. A count of 0 with no selector cannot be mistyped into matching nothing.
#[test]
fn a_count_of_zero_no_earlier_assertion_matched_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains("task 'removed', gone.yaml, ConfigMap/*[app=kpet]: a count of 0"),
        "{out}"
    );
    assert!(
        out.contains("task 'unordered', unordered.yaml, ConfigMap/*[app=kept]: a count of 0"),
        "a task that does not need the one finding the objects proves nothing: {out}"
    );
    assert!(
        !out.contains("gone.yaml, ConfigMap/*[app=kept]"),
        "the selector `create` found objects under is not a finding: {out}"
    );
    assert!(!out.contains("gone.yaml, Secret/"), "{out}");
}

/// Stripping the lazy patterns must not become "complain about every pattern".
#[test]
fn a_real_pattern_is_not_reported() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        !out.contains("[0-9]+"),
        "a pattern that constrains the value is not a finding: {out}"
    );
}

/// A counter the cluster advances holds or fails by timing. Only where the cluster writes it, and
/// only a pinned value: a ConfigMap key of the same name is data, an `absent` assertion reads no
/// fields, a matcher holds whatever the counter reaches, and a value read by `vars:` is the counter
/// as it was.
#[test]
fn a_pinned_cluster_counter_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    for path in [
        "metadata.generation",
        "metadata.resourceVersion",
        "status.observedGeneration",
        "status.conditions[type=Available].observedGeneration",
    ] {
        assert!(
            out.contains(&format!(
                "assert.yaml, StatefulSet/pinned: '{path}' is advanced by the cluster"
            )),
            "{path}: {out}"
        );
    }
    assert!(
        out.contains(
            "assert.yaml, StatefulSet/*[app=pinned]: 'status.observedGeneration' is advanced by \
             the cluster"
        ),
        "{out}"
    );
    assert!(!out.contains("data-named-like-counters"), "{out}");
    assert!(!out.contains("StatefulSet/gone"), "{out}");
    assert!(!out.contains("StatefulSet/matched"), "{out}");
    assert!(
        !out.contains("StatefulSet/read"),
        "a value read by `vars:` is not pinned: {out}"
    );
}

/// The API server discards `status` on apply, so an applied document that declares one was meant as
/// an assertion. A labelled one is an assertion, and a `status` key below the top level is data.
#[test]
fn an_applied_document_declaring_status_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "task 'deploy', deploy.yaml: StatefulSet/forgot-the-label declares status: and has no \
             'jig.stackable.tech/assertion' label"
        ),
        "{out}"
    );
    assert!(
        out.contains("deploy.yaml: Pod (document 2) declares status:"),
        "a document without a name is named by its place in the file: {out}"
    );
    assert!(!out.contains("StatefulSet/asserted"), "{out}");
    assert!(!out.contains("ConfigMap/applied"), "{out}");
}

#[test]
fn a_dimension_no_case_uses_is_a_warning() {
    assert!(
        lint(BROKEN, &[])
            .0
            .contains("dimension 'never_used' is declared and used by no case"),
        "the only way to notice one that has gone stale"
    );
}

/// A suite that works is not broken because one pattern is lazy, so warnings do not fail by default.
/// CI usually disagrees, which is what the flag is for.
#[test]
fn warnings_alone_do_not_fail_unless_asked() {
    let (out, ok) = lint("tests/fixtures/warnings-only", &[]);
    assert!(ok, "warnings alone should exit zero: {out}");
    assert!(out.contains("warning"), "{out}");

    let (_, ok) = lint("tests/fixtures/warnings-only", &["--deny-warnings"]);
    assert!(!ok, "--deny-warnings should fail on a warning");
}

#[test]
fn a_sound_suite_says_so_and_exits_zero() {
    let (out, ok) = lint("tests/fixtures/clean", &[]);
    assert!(ok, "{out}");
    assert!(out.contains("nothing to report"), "{out}");
}

/// Errors before warnings: what has to be fixed is what you read first.
#[test]
fn errors_are_reported_before_warnings() {
    let (out, _) = lint(BROKEN, &[]);
    let first_warning = out
        .find("warning")
        .expect("a warning must have been reported");
    let last_error = out
        .rfind("error  ")
        .expect("an error must have been reported");
    assert!(last_error < first_warning, "{out}");
}

/// Assertions are read from the run's namespace, so another one could only fail at the deadline.
#[test]
fn an_assertion_in_another_namespace_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "assertion Deployment/zookeeper-operator declares namespace 'stackable-operators'"
        ),
        "{out}"
    );
}

/// A case's other namespace is the run's with `-<name>` appended, so a case name that fits on its
/// own can leave no room for it.
#[test]
fn an_extra_namespace_too_long_for_its_case_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "namespace 'tenant' makes its generated namespace 66 characters, longer than the 63 \
             Kubernetes allows. With this case name a name in 'namespaces' can have at most 3"
        ),
        "{out}"
    );
}

#[test]
fn a_namespace_the_case_does_not_declare_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains("Field `other` is not defined. Available fields: tenant"),
        "{out}"
    );
}

/// A read the account may not make would let an `absent` assertion pass.
#[test]
fn a_file_with_an_assertion_applied_as_an_account_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "task 'intrude', absent.yaml: 'as: tenant/intruder' does not go on a file with an \
             assertion"
        ),
        "{out}"
    );
}

#[test]
fn an_account_no_manifest_applies_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains("no manifest of this case applies the ServiceAccount 'tenant/stranger'"),
        "{out}"
    );
    assert!(
        !out.contains("applies the ServiceAccount 'tenant/intruder'"),
        "account.yaml applies it in the tenant namespace: {out}"
    );
}

/// A token the API server does not accept is refused everything, so the refusal alone does not
/// show the Role refused it.
#[test]
fn a_refusal_as_an_account_never_shown_to_work_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "no earlier step in this task or a task it needs succeeds as 'tenant/intruder'"
        ),
        "{out}"
    );
}

/// An undefined name is false in an `if:`, so a misspelt one would skip its task. A dimension
/// jig.yaml declares and the case does not list is a deliberate read, so it is no finding.
#[test]
fn an_if_reading_an_undeclared_name_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    for expected in [
        "error  task 'wrong-dimension', 'if: dimensions.verison == \"1.0\"': failed to render \
         template: 'dimensions.verison' is not a declared dimension. Did you mean 'version'?",
        "error  task 'wrong-fact', 'if: facts.cluster.opneshift': failed to render template: \
         'facts.cluster.opneshift' is not a cluster fact jig knows. Did you mean 'openshift'?",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    assert!(!out.contains("task 'suite-dimension'"), "{out}");
}

/// A marker without a reference cannot be told fixed, a misspelt name in its `if:` would silently
/// cover no combination, and a misspelt `task:` would expect a failure no task can have.
#[test]
fn a_known_defect_without_a_ref_or_with_a_misspelt_condition_or_task_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    for expected in [
        "known-defect-without-ref.yaml: known_defect: missing field `ref`",
        "'known_defect.task' names 'check-schemas', which is not a task of the case",
        "error  known_defect, 'if: dimensions.verison == \"2.0\"': failed to render template: \
         'dimensions.verison' is not a declared dimension. Did you mean 'version'?",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
}

/// `{{ consts.coordinator-heap }}` is a subtraction to Tera.
#[test]
fn a_hyphenated_name_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains("const 'coordinator-heap' cannot be read by a template")
            && out.contains("Rename it to 'coordinator_heap'"),
        "a case's own const is reported with the rest: {out}"
    );

    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(["lint", "--test-directory", "tests/fixtures/hyphenated"])
        .output()
        .expect("jig must be runnable");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("dimension 'trino-version' cannot be read by a template")
            && stdout.contains("Rename it to 'trino_version'"),
        "a jig.yaml that does not load is a finding, as a scenario is: {stdout}"
    );
}

/// Findings are lint's answer, so they exit 1, including a jig.yaml or scenario that does not load.
#[test]
fn findings_exit_1() {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(["lint", "--test-directory", BROKEN])
        .output()
        .expect("jig must be runnable");
    assert_eq!(output.status.code(), Some(1));
}

/// Every suite in the repository: the ported operators' under `tests/`, and the examples. Nothing
/// else runs them in CI, so a parser or directive change that breaks a suite would otherwise go
/// unnoticed until someone runs it against a cluster. Warnings are allowed, as they are by default.
#[test]
fn every_suite_in_the_repository_lints_without_errors() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut suites = Vec::new();
    for parent in ["tests", "examples"] {
        for entry in std::fs::read_dir(root.join(parent)).expect("the directory must be readable") {
            let dir = entry.expect("the entry must be readable").path();
            // An example keeps its suite one level down, as an operator repository does.
            for candidate in [dir.clone(), dir.join("tests")] {
                if candidate.join("jig.yaml").is_file() {
                    suites.push(candidate);
                }
            }
        }
    }
    suites.sort();
    assert!(
        suites.iter().any(|s| s.ends_with("tests/zookeeper"))
            && suites.iter().any(|s| s.ends_with("examples/failing/tests")),
        "the walk must find the suites, or this test passes having checked nothing: {suites:?}"
    );

    let failed: Vec<String> = suites
        .iter()
        .filter_map(|suite| {
            // Not `lint`: a suite that fails to load says why on stderr, and prints nothing else.
            let output = Command::new(env!("CARGO_BIN_EXE_jig"))
                .arg("lint")
                .arg("--test-directory")
                .arg(suite)
                .args(["--color", "never"])
                .output()
                .expect("jig must be runnable");
            (!output.status.success()).then(|| {
                format!(
                    "{}:\n{}{}",
                    suite.display(),
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
            })
        })
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A refusal names one object, and a refused object is not there to assert on.
#[test]
fn a_rejected_file_of_other_than_one_document_to_apply_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "task 'refuse', two-topics.yaml has 2 documents, and 'rejected' takes exactly one"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "task 'refuse', with-assertion.yaml has an assertion, and with 'rejected' there is no \
             object to assert on"
        ),
        "{out}"
    );
}

#[test]
fn rejected_on_a_step_without_an_answer_to_read_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains("'rejected' goes on a 'manifests', 'patch', 'run' or 'check' step"),
        "{out}"
    );
}

/// A dead port prints these too, so a refusal claimed with one passes for the wrong reason. The API
/// server's answer cannot come from a dead port, so `manifests:` is left alone.
#[test]
fn a_refusal_text_any_failure_prints_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    for (step, text) in [
        ("run ./client.sh alice", "Connection refused"),
        ("check ./client.sh bob", "denied"),
        ("run ./client.sh carol", "403"),
    ] {
        assert!(
            out.contains(&format!(
                "task 'refuse', {step}: 'rejected' text {text:?} is short or generic enough"
            )),
            "{step}: {out}"
        );
    }
    for step in [
        "./client.sh dave",
        "./client.sh erin",
        "topic.yaml: 'rejected'",
    ] {
        assert!(
            !out.lines()
                .any(|line| line.contains(step) && line.contains("short or generic")),
            "{step}: {out}"
        );
    }
}

/// A pattern matching every line passes on any refusal, on `patch:` and `manifests:` as on a
/// command.
#[test]
fn a_rejected_pattern_matching_any_refusal_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "task 'refuse', patch ConfigMap/settings: 'rejected' pattern '.+' matches any refusal"
        ),
        "{out}"
    );
}

#[test]
fn an_exclusive_case_lints_clean() {
    let (out, ok) = lint("tests/fixtures/exclusive", &["--deny-warnings"]);
    assert!(ok, "{out}");
}

/// Installing operators replaces them for every other run on the cluster, so the case does not
/// parse without `exclusive: true`.
#[test]
fn a_case_that_installs_operators_and_is_not_exclusive_is_an_error() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "'operators:' installs SDP operators cluster-wide, so the case needs 'exclusive: \
             true'"
        ),
        "{out}"
    );
}

/// An `http:` request is checked as rendered: its matchers, and whether an `https` URL says how to
/// verify the server. A refusal without a control is a warning, since a closed port passes it.
#[test]
fn an_http_request_is_checked_once_rendered() {
    let (out, _) = lint(BROKEN, &[]);
    for expected in [
        "error  task 'probe', check GET broker:8282/status: 'response': ",
        "error  task 'probe', check GET broker:8282/unverified: an 'https' request needs 'ca:'",
        "warning  task 'probe', run GET broker:8282/closed: 'rejected' without 'control:'",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    assert!(
        !out.contains("run GET broker:8282/status/health"),
        "a refusal with a control is not reported: {out}"
    );
}

/// A `log:` entry matching any line says nothing, and a `log:` naming what holds no pods fails
/// once rendered.
#[test]
fn a_log_step_is_checked_once_rendered() {
    let (out, _) = lint(BROKEN, &[]);
    for expected in [
        "warning  task 'logs', check log opa-0: 'contains' pattern '.*' matches any line",
        "warning  task 'logs', check log opa-0: 'lacks' pattern '.+' matches any line",
        "error  task 'logs', run log {{ consts.kind }}/opa: 'log: service/opa' names a service",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
}

/// A command's refusal without a control passes against a dead port, except `forbidden` under
/// `as:`, which only the authorizer prints and whose account the `as:` lint asks to see working. A
/// control running as the step's account shows the account works.
#[test]
fn a_command_s_refusal_wants_a_control() {
    let (out, _) = lint(BROKEN, &[]);
    for expected in [
        "warning  task 'controls', run ./query.sh plain: 'rejected' without 'control:' passes \
         against anything that fails this way",
        "warning  task 'controls', run kubectl get configmaps --as=system:serviceac…: 'rejected' \
         without 'control:'",
        "error  task 'controls', run ./query.sh unrendered: 'control': failed to render",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    for absent in [
        "run ./query.sh tls:",
        "run kubectl get configmaps as mallory: 'rejected' without",
        "no earlier step in this task or a task it needs succeeds as 'mallory'",
    ] {
        assert!(!out.contains(absent), "{absent}: {out}");
    }
}

/// An ordinary patch to a kind with a status subresource loses its `status`, and passes.
#[test]
fn a_patch_declaring_status_without_the_subresource_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "warning  task 'status', patch Service/dropped: the patch declares status:, which the \
             API server drops"
        ),
        "{out}"
    );
    assert!(
        !out.contains("patch Service/written/status: the patch"),
        "{out}"
    );
    assert!(!out.contains("patch ConfigMap/plain: the patch"), "{out}");
}

/// "No such Event" about a mistyped object passes, so it wants the object asserted first.
#[test]
fn no_such_event_about_an_object_nothing_asserted_is_a_warning() {
    let (out, _) = lint(BROKEN, &[]);
    assert!(
        out.contains(
            "warning  task 'unseen', no-warning-about-trnio.yaml, Event/*[about \
             TrinoCluster/trnio]: no such Event also passes when TrinoCluster/trnio is mistyped"
        ),
        "{out}"
    );
    assert!(
        !out.contains("about TrinoCluster/trino]: no such Event"),
        "{out}"
    );
}

/// The warnings about a declared dimension value that neither `--all` nor a preset runs.
fn unreached(out: &str) -> Vec<&str> {
    out.lines()
        .filter(|line| line.contains("neither `--all` nor any preset runs value"))
        .collect()
}

#[test]
fn an_unreached_value_fails_lint_under_deny_warnings() {
    let (out, ok) = lint("tests/fixtures/unreached-report", &["--deny-warnings"]);
    assert!(!ok, "an unreached value is a warning: {out}");
    let warnings = unreached(&out);
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("'backend_version'")
                && line.contains("\"1.0\"")
                && line.contains("narrows it with `last`")
                && line.contains("no preset selects")),
        "{out}"
    );
    assert!(
        !warnings.iter().any(|line| line.contains("\"2.0\"")),
        "the cases' `last` reaches 2.0: {out}"
    );
}

#[test]
fn an_unreached_value_alone_does_not_fail_lint() {
    let (out, ok) = lint("tests/fixtures/unreached-report", &[]);
    assert!(ok, "warnings alone exit zero: {out}");
    assert!(
        unreached(&out)
            .iter()
            .any(|line| line.contains("'backend_version'") && line.contains("\"1.0\"")),
        "{out}"
    );
}

#[test]
fn an_unreached_bool_value_is_warned_about() {
    let (out, _) = lint("tests/fixtures/unreached-bool", &[]);
    let warnings = unreached(&out);
    let warning = warnings
        .iter()
        .find(|line| line.contains("'use_tls'") && line.contains("value false"))
        .unwrap_or_else(|| panic!("no warning about use_tls=false: {out}"));
    assert!(warning.contains("narrows it with `last`"), "{warning}");
}

#[test]
fn a_value_a_bare_case_expands_is_not_warned() {
    let (out, _) = lint("tests/fixtures/unreached-bare", &[]);
    assert!(
        unreached(&out).is_empty(),
        "`--all` runs every value of a dimension a case lists bare: {out}"
    );
}

#[test]
fn a_value_a_preset_pins_is_not_warned() {
    let (out, _) = lint("tests/fixtures/unreached-pinned", &[]);
    assert!(
        !unreached(&out).iter().any(|line| line.contains("\"1.0\"")),
        "preset old runs 1.0: {out}"
    );
}

#[test]
fn a_value_a_preset_pins_for_a_case_listing_the_dimension_is_not_warned() {
    let (out, _) = lint("tests/fixtures/unreached-pinned-for-case", &[]);
    assert!(
        !unreached(&out).iter().any(|line| line.contains("\"1.0\"")),
        "preset old runs case x with 1.0: {out}"
    );
}

#[test]
fn a_preset_with_others_last_reaches_only_the_last_value() {
    let (out, _) = lint("tests/fixtures/unreached-others-last", &[]);
    let warnings = unreached(&out);
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("'backend_version'") && line.contains("\"1.0\"")),
        "{out}"
    );
    assert!(
        !warnings.iter().any(|line| line.contains("\"2.0\"")),
        "{out}"
    );
}

#[test]
fn a_pin_for_cases_not_listing_the_dimension_reaches_nothing() {
    let (out, _) = lint("tests/fixtures/unreached-pinned-for-other-case", &[]);
    assert!(
        unreached(&out)
            .iter()
            .any(|line| line.contains("'backend_version'") && line.contains("\"1.0\"")),
        "case z does not list backend_version, so the pin selects nothing: {out}"
    );
}

#[test]
fn a_dimension_no_case_uses_is_warned_about_once() {
    let (out, _) = lint("tests/fixtures/unreached-unused-dimension", &[]);
    assert_eq!(
        out.matches("'never_used'").count(),
        1,
        "its values are unreached because nothing lists it, which is one fact: {out}"
    );
    assert!(
        out.contains("dimension 'never_used' is declared and used by no case"),
        "{out}"
    );
}

#[test]
fn a_suite_that_does_not_expand_is_not_checked_for_unreached_values() {
    for (fixture, error) in [
        ("unreached-broken-case", "unknown field `bogus`"),
        (
            "unreached-undeclared-dimension",
            "scenario references dimension 'undeclared'",
        ),
        (
            "unreached-broken-preset",
            "pins dimension 'undeclared', which is not declared",
        ),
        (
            "unreached-preset-unknown-case",
            "selects case 'missing', which does not exist",
        ),
    ] {
        let (out, ok) = lint(&format!("tests/fixtures/{fixture}"), &[]);
        assert!(!ok, "{fixture}: {out}");
        assert!(out.contains(error), "{fixture}: {out}");
        assert!(
            unreached(&out).is_empty(),
            "{fixture}: the broken part may be what reaches the value: {out}"
        );
    }
}

#[test]
fn an_undeclared_dimension_is_not_blamed_on_a_preset_with_others() {
    let (out, _) = lint("tests/fixtures/unreached-undeclared-dimension", &[]);
    assert!(
        !out.contains("preset 'nightly'") && out.contains("1 error, 0 warnings"),
        "only the case is wrong: {out}"
    );
}

#[test]
fn a_preset_others_is_an_error_once_for_each_dimension_refusing_it() {
    let (out, ok) = lint("tests/fixtures/preset-others-refused", &[]);
    assert!(!ok, "`jig run --preset old` fails on it: {out}");
    assert!(
        out.contains(
            "jig.yaml, preset 'old'\n  error  others: '1.0' is not a value for bool dimension \
             'use_ha', expected 'true' or 'false'\n  error  others: '1.0' is not a value for bool \
             dimension 'use_tls', expected 'true' or 'false'\n"
        ) && out.contains("2 errors, 0 warnings"),
        "both dimensions, by name, however many cases list them: {out}"
    );
}

#[test]
fn an_unreached_image_value_is_named_by_version_and_custom_image() {
    let (out, _) = lint("tests/fixtures/unreached-image", &[]);
    let warnings = unreached(&out);
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("'zookeeper_version'") && line.contains("value \"3.9.3\":")),
        "{out}"
    );
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("'zookeeper_version'")
                && line.contains("value \"3.9.4\" (custom_image oci.example/zk:3.9.4-dev)")),
        "{out}"
    );
    assert!(
        !warnings.iter().any(|line| line.contains("\"3.9.5\"")),
        "the cases' `last` reaches 3.9.5: {out}"
    );
}

/// Lint runs under a 1 GB address space limit, so building every combination aborts here instead
/// of exhausting the machine. One worker thread and one malloc arena keep the runtime's own
/// reservations well under it.
#[test]
fn a_matrix_too_large_to_build_is_checked_without_building_it() {
    let output = Command::new("sh")
        .args([
            "-c",
            "ulimit -c 0 && ulimit -v 1000000 && exec \"$0\" \"$@\"",
        ])
        .arg(env!("CARGO_BIN_EXE_jig"))
        .env("TOKIO_WORKER_THREADS", "1")
        .env("MALLOC_ARENA_MAX", "1")
        .arg("lint")
        .args([
            "--test-directory",
            "tests/fixtures/unreached-large",
            "--color",
            "never",
            "--deny-warnings",
        ])
        .output()
        .expect("jig must be runnable");
    let out = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{out}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
