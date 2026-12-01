use std::{path::Path, time::Duration};

use jig_core::{
    events::Event,
    reactor::{NamespaceCondition, Remaining, RemainingObject},
    report::{RunReport, RunSummary},
};
use rstest::rstest;

/// A run that fails in the shape a retry harness would otherwise have to reconstruct by regex.
fn failed_report() -> RunReport {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(
        0,
        vec![
            ("use_server_tls".to_string(), "true".to_string()),
            ("openshift".to_string(), "false".to_string()),
        ],
    );
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "zk-smoke".to_string(),
            namespace: "jig-zk-smoke-868b0000".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "setup".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskCompleted {
            task_id: "setup".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "verify".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "verify".to_string(),
            error: "assertion timeout for StatefulSet/test-zk".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskSkipped {
            task_id: "cleanup-check".to_string(),
            reason: "dependency 'verify' failed".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs_f64(69.7));
    report
}

#[test]
fn json_carries_everything_the_retry_wrapper_scrapes_today() {
    let summary = RunSummary::from_reports("4a4abc57", &[failed_report()], true, None, None);
    let json = serde_json::to_value(&summary).unwrap();

    assert_eq!(json["schema"], 1);
    assert_eq!(json["run_id"], "4a4abc57");
    assert_eq!(json["passed"], false);

    let case = &json["cases"][0];
    assert_eq!(case["case"], "zk-smoke");

    let combination = &case["combinations"][0];
    // r"Creating namespace: (kuttl-test-[^\s]+)"
    assert_eq!(combination["namespace"], "jig-zk-smoke-868b0000");
    // r"--- FAIL: kuttl/harness/([^\s]+)"
    assert_eq!(combination["outcome"], "failed");
    // r"failed in step ([\w\-]+)"
    assert_eq!(combination["failed_task"], "verify");
    assert_eq!(
        combination["error"],
        "assertion timeout for StatefulSet/test-zk"
    );
    assert_eq!(combination["namespace_kept"], true);
    assert_eq!(combination["dimensions"]["use_server_tls"], "true");
}

#[test]
fn json_includes_the_task_timeline_and_a_reproduce_command() {
    let summary = RunSummary::from_reports("4a4abc57", &[failed_report()], false, None, None);
    let json = serde_json::to_value(&summary).unwrap();
    let combination = &json["cases"][0]["combinations"][0];

    let tasks = combination["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0]["id"], "setup");
    assert_eq!(tasks[0]["outcome"], "passed");
    assert_eq!(tasks[1]["outcome"], "failed");
    assert_eq!(tasks[2]["outcome"], "skipped");
    assert_eq!(tasks[2]["reason"], "dependency 'verify' failed");

    assert_eq!(
        combination["reproduce"],
        "jig run --case zk-smoke --set use_server_tls=true,openshift=false"
    );
    assert_eq!(combination["namespace_kept"], false);
}

/// A command without the flag searches from where it is run, which finds the directory again only
/// when the run found it the same way.
#[rstest]
#[case::found(false, "jig run --case smoke")]
#[case::given(true, "jig run --case smoke --test-directory tests/zookeeper")]
fn the_reproduce_command_names_a_given_test_directory(#[case] given: bool, #[case] expected: &str) {
    let mut report = RunReport::new("smoke", Path::new("tests/zookeeper"), false)
        .with_test_directory_given(given);
    report.plan(0, Vec::new());
    report.finish(0, false, Duration::from_secs(1));

    let summary = RunSummary::from_reports("4a4abc57", &[report], false, None, None);
    let json = serde_json::to_value(&summary).unwrap();

    assert_eq!(json["cases"][0]["combinations"][0]["reproduce"], expected);
}

#[test]
fn a_passing_run_serialises_as_passed() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, vec![("openshift".to_string(), "false".to_string())]);
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "setup".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskCompleted {
            task_id: "setup".to_string(),
        },
    );
    report.finish(0, true, Duration::from_secs(3));

    let summary = RunSummary::from_reports("4a4abc57", &[report], false, None, None);
    let json = serde_json::to_value(&summary).unwrap();

    assert_eq!(json["passed"], true);
    assert_eq!(json["cases"][0]["combinations"][0]["outcome"], "passed");
    assert!(json["cases"][0]["combinations"][0]["failed_task"].is_null());
}

/// A combination planned and then abandoned or broken, with no task ever failing.
fn report_with_unfinished_combination() -> RunReport {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, vec![("openshift".to_string(), "false".to_string())]);
    report.plan(1, vec![("openshift".to_string(), "true".to_string())]);
    report
}

/// The exact contradiction: the run exits 1 and the file a retry harness reads says it passed.
#[rstest]
#[case::errored("errored")]
#[case::skipped("skipped")]
#[case::still_running("running")]
fn a_combination_without_a_verdict_is_not_a_pass(#[case] outcome: &str) {
    let mut report = report_with_unfinished_combination();
    match outcome {
        "errored" => report.error(1, "namespace jig-zk-smoke-1 already exists"),
        "skipped" => report.skip(1, "fail-fast".to_string()),
        // `running` is the untouched entry `plan` left behind.
        _ => {}
    }

    let summary = RunSummary::from_reports("4a4abc57", &[report], false, None, None);
    let json = serde_json::to_value(&summary).unwrap();

    assert_eq!(
        json["passed"], false,
        "a run with a {outcome} combination has not passed"
    );
    assert_eq!(json["cases"][0]["combinations"][1]["outcome"], outcome);
}

/// An errored combination has no failed task to name, so the error has to travel on the
/// combination or it is lost entirely.
#[test]
fn an_errored_combination_carries_its_error() {
    let mut report = report_with_unfinished_combination();
    report.error(1, "namespace jig-zk-smoke-1 already exists");

    let summary = RunSummary::from_reports("4a4abc57", &[report], true, None, None);
    let json = serde_json::to_value(&summary).unwrap();
    let combination = &json["cases"][0]["combinations"][1];

    assert_eq!(
        combination["error"], "namespace jig-zk-smoke-1 already exists",
        "an error outside every task must still reach the report"
    );
    assert_eq!(combination["failed_task"], serde_json::Value::Null);
    assert_eq!(
        combination["namespace_kept"], true,
        "teardown may not have run, so the reader is pointed at the namespace"
    );
}

/// A skipped combination is not a failure and must not be reported as one — but it is also not a
/// pass, which is what the case above covers.
#[test]
fn a_skipped_combination_says_why() {
    let mut report = report_with_unfinished_combination();
    report.skip(1, "fail-fast".to_string());

    let summary = RunSummary::from_reports("4a4abc57", &[report], true, None, None);
    let json = serde_json::to_value(&summary).unwrap();
    let combination = &json["cases"][0]["combinations"][1];

    assert_eq!(combination["outcome"], "skipped");
    assert_eq!(combination["error"], "fail-fast");
}

#[test]
fn a_namespace_deleted_for_being_empty_is_not_kept() {
    let mut report = failed_report();
    report.observe(0, &Event::NamespaceEmpty);
    report.observe(0, &Event::CleanupStarted);
    report.observe(
        0,
        &Event::CleanupCompleted {
            elapsed: Duration::from_secs(1),
        },
    );

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();

    assert_eq!(json["cases"][0]["combinations"][0]["namespace_kept"], false);
}

#[rstest]
#[case::kept(false, true)]
#[case::torn_down(true, false)]
fn a_passed_combination_is_kept_when_its_teardown_did_not_finish(
    #[case] torn_down: bool,
    #[case] kept: bool,
) {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, Vec::new());
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "znode".to_string(),
            namespace: "jig-znode-1".to_string(),
        },
    );
    report.observe(0, &Event::CleanupStarted);
    if torn_down {
        report.observe(
            0,
            &Event::CleanupCompleted {
                elapsed: Duration::from_secs(1),
            },
        );
    } else {
        report.observe(
            0,
            &Event::CleanupFailed {
                error: "pods still present: wedged-0".to_string(),
                terminating: None,
                remaining: None,
                namespace_gone: false,
            },
        );
    }
    report.finish(0, true, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();

    assert_eq!(json["cases"][0]["combinations"][0]["namespace_kept"], kept);
}

/// `--cleanup always` deletes a failed namespace, unless teardown stopped before the delete.
#[test]
fn a_failed_namespace_teardown_never_deleted_is_kept_under_cleanup_always() {
    let mut report = failed_report();
    report.observe(0, &Event::CleanupStarted);
    report.observe(
        0,
        &Event::CleanupFailed {
            error: "pods still present: wedged-0".to_string(),
            terminating: None,
            remaining: None,
            namespace_gone: false,
        },
    );

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        false,
        None,
        None,
    ))
    .unwrap();
    let combination = &json["cases"][0]["combinations"][0];

    assert_eq!(combination["namespace_kept"], true);
    assert_eq!(combination["namespace_terminating"], false);
}

/// Teardown that deleted the namespace and then failed to remove the case's operators left no
/// namespace to look at or delete.
#[test]
fn a_namespace_deleted_before_teardown_failed_is_not_kept() {
    let mut report = RunReport::new("upgrade", Path::new("tests"), false);
    report.plan(0, Vec::new());
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "upgrade".to_string(),
            namespace: "jig-upgrade-1".to_string(),
        },
    );
    report.observe(0, &Event::CleanupStarted);
    report.observe(
        0,
        &Event::CleanupFailed {
            error: "the namespace is gone, but the operators zookeeper were not removed"
                .to_string(),
            terminating: None,
            remaining: None,
            namespace_gone: true,
        },
    );
    report.skip(0, "interrupted".to_string());

    let interrupted = report.render_interrupted(jig_core::style::Style::plain());
    assert!(
        interrupted.contains("jig-upgrade-1  (deleted)"),
        "{interrupted}"
    );
    assert!(
        interrupted.contains("operators zookeeper were not removed"),
        "{interrupted}"
    );
    assert!(!interrupted.contains("kubectl delete ns"), "{interrupted}");

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();
    assert_eq!(json["cases"][0]["combinations"][0]["namespace_kept"], false);
}

/// A namespace teardown deleted is going away by itself, so a harness that deletes kept namespaces
/// has nothing to do for it.
#[rstest]
#[case::passed(true)]
#[case::failed(false)]
fn a_namespace_still_terminating_is_not_kept(#[case] passed: bool) {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, Vec::new());
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "znode".to_string(),
            namespace: "jig-znode-1".to_string(),
        },
    );
    report.observe(0, &Event::CleanupStarted);
    report.observe(
        0,
        &Event::CleanupFailed {
            error: "namespace jig-znode-1 cannot finish terminating".to_string(),
            terminating: Some(vec![NamespaceCondition {
                condition: "NamespaceDeletionDiscoveryFailure".to_string(),
                message: "1 failing: broken.example.com/v1alpha1".to_string(),
            }]),
            remaining: Some(Remaining {
                objects: vec![RemainingObject {
                    kind: "KafkaTopic".to_string(),
                    name: "orders".to_string(),
                    finalizers: vec!["kafka.stackable.tech/topic".to_string()],
                    deletion_timestamp: Some("2026-11-24T10:00:00Z".to_string()),
                }],
                total: 3,
                problems: vec![],
            }),
            namespace_gone: false,
        },
    );
    report.finish(0, passed, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();
    let combination = &json["cases"][0]["combinations"][0];

    assert_eq!(combination["namespace_kept"], false);
    assert_eq!(combination["namespace_terminating"], true);
    assert_eq!(
        combination["namespace_conditions"],
        serde_json::json!([{
            "condition": "NamespaceDeletionDiscoveryFailure",
            "message": "1 failing: broken.example.com/v1alpha1",
        }])
    );
    assert_eq!(
        combination["namespace_remaining"],
        serde_json::json!({
            "objects": [{
                "kind": "KafkaTopic",
                "name": "orders",
                "finalizers": ["kafka.stackable.tech/topic"],
                "deletion_timestamp": "2026-11-24T10:00:00Z",
            }],
            "total": 3,
        })
    );
}

/// Present on every run, so a harness can read it without first checking that it exists.
#[test]
fn a_run_that_was_not_stopped_says_so() {
    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[failed_report()],
        true,
        None,
        None,
    ))
    .unwrap();
    assert!(json["stopped"].is_null());
    assert!(json.as_object().unwrap().contains_key("stopped"));
}

/// A run stopped before its first combination has none to fail, and a retry harness reading
/// `passed` must still not see a pass.
#[test]
fn a_run_stopped_before_any_combination_has_not_passed() {
    let summary = RunSummary::from_reports(
        "4a4abc57",
        &[],
        true,
        Some(jig_core::report::StopSummary {
            reason: "the Kubernetes API server at k3d-jig does not answer".to_string(),
            cases_not_started: vec!["smoke".to_string()],
        }),
        None,
    );
    assert!(!summary.passed);
}

#[test]
fn a_stopped_run_names_the_cases_it_never_reached() {
    let summary = RunSummary::from_reports(
        "4a4abc57",
        &[failed_report()],
        true,
        Some(jig_core::report::StopSummary {
            reason: "the Kubernetes API server at k3d-jig does not answer".to_string(),
            cases_not_started: vec!["logging".to_string(), "tls".to_string()],
        }),
        None,
    );

    let json = serde_json::to_value(&summary).unwrap();

    assert_eq!(
        json["stopped"]["reason"],
        "the Kubernetes API server at k3d-jig does not answer"
    );
    assert_eq!(
        json["stopped"]["cases_not_started"],
        serde_json::json!(["logging", "tls"])
    );
}

#[test]
fn json_names_the_state_dump_and_null_without_one() {
    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[failed_report()],
        true,
        None,
        None,
    ))
    .unwrap();
    assert!(json["cases"][0]["combinations"][0]["state_dump"].is_null());

    let mut report = failed_report();
    report.observe(
        0,
        &Event::StateDumped {
            path: Some("dump/jig-zk-smoke-868b0000".into()),
            elapsed: Duration::from_secs(2),
            problems: vec![],
        },
    );
    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();
    assert_eq!(
        json["cases"][0]["combinations"][0]["state_dump"],
        "dump/jig-zk-smoke-868b0000"
    );
}

fn interrupted_in(namespace: &str) -> RunReport {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    report.plan(0, Vec::new());
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "smoke".to_string(),
            namespace: namespace.to_string(),
        },
    );
    report
}

/// An interrupted combination is `skipped`, which is neither a pass nor a failure, so whether its
/// namespace is there has to come from its teardown.
#[rstest]
#[case::not_torn_down(false, true)]
#[case::torn_down(true, false)]
fn an_interrupted_combination_is_kept_unless_torn_down(
    #[case] torn_down: bool,
    #[case] kept: bool,
) {
    let mut report = interrupted_in("jig-smoke-1");
    if torn_down {
        report.observe(
            0,
            &Event::CleanupCompleted {
                elapsed: Duration::from_secs(1),
            },
        );
    }
    report.skip(0, "interrupted".to_string());

    let summary = RunSummary::from_reports("4a4abc57", &[report], false, None, None);
    let json = serde_json::to_value(&summary).unwrap();

    assert_eq!(json["cases"][0]["combinations"][0]["namespace_kept"], kept);
}

/// Another config, or a fact the cluster would not report, runs something other than what failed.
#[test]
fn the_reproduce_command_keeps_the_config_and_an_overridden_fact() {
    let mut facts = jig_core::facts::ClusterFacts::detect(&[]);
    facts
        .apply_overrides(&std::collections::HashMap::from([(
            "openshift".to_string(),
            "true".to_string(),
        )]))
        .unwrap();
    let mut report = RunReport::new("smoke", Path::new("tests"), false)
        .with_config(Some(Path::new("ci/jig.yaml")))
        .with_facts(&facts);
    report.plan(0, vec![("openshift".to_string(), "false".to_string())]);
    report.finish(0, false, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();

    assert_eq!(
        json["cases"][0]["combinations"][0]["reproduce"],
        "jig run --case smoke --config ci/jig.yaml --set openshift=false --fact openshift=true"
    );
}

/// A detected fact is detected again by a run on the same cluster, so it is no flag.
#[test]
fn the_reproduce_command_leaves_a_detected_fact_out() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false).with_facts(
        &jig_core::facts::ClusterFacts::detect(&["route.openshift.io/v1".to_string()]),
    );
    report.plan(0, Vec::new());
    report.finish(0, false, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();

    assert_eq!(
        json["cases"][0]["combinations"][0]["reproduce"],
        "jig run --case smoke"
    );
}

/// A rerun of a deliberately broken run would otherwise wait out every deadline the case declares.
#[rstest]
#[case::given(
    Some(Duration::from_secs(45)),
    "jig run --case smoke --set openshift=false --max-timeout 45s"
)]
#[case::not_given(None, "jig run --case smoke --set openshift=false")]
fn the_reproduce_command_keeps_max_timeout_exactly_when_it_was_given(
    #[case] max_timeout: Option<Duration>,
    #[case] expected: &str,
) {
    let mut report =
        RunReport::new("smoke", Path::new("tests"), false).with_max_timeout(max_timeout);
    report.plan(0, vec![("openshift".to_string(), "false".to_string())]);
    report.finish(0, false, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();

    assert_eq!(json["cases"][0]["combinations"][0]["reproduce"], expected);
}

/// Whatever teardown could not delete may still be on the cluster, and a retry harness reading
/// the report is the one that has to know.
#[test]
fn a_delete_teardown_could_not_do_is_in_the_json_report() {
    let mut report = interrupted_in("jig-smoke-1");
    report.observe(
        0,
        &Event::CleanupWarning {
            message: "failed to delete ConfigMap/held: denied by policy".to_string(),
        },
    );
    report.finish(0, true, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();

    assert_eq!(
        json["cases"][0]["combinations"][0]["cleanup_warnings"],
        serde_json::json!(["failed to delete ConfigMap/held: denied by policy"])
    );
}

/// A failed command's `error` carries one line of its stderr, so a CI job reading only the JSON
/// needs the rest from `output`.
#[test]
fn a_failed_commands_output_is_in_the_json_report() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    report.plan(0, Vec::new());
    for event in [
        Event::TaskStarted {
            task_id: "check".to_string(),
        },
        Event::RunStarted {
            task_id: "check".to_string(),
            command: "./check.sh\n--verbose".to_string(),
        },
        Event::RunFailed {
            task_id: "check".to_string(),
            error: "exited with code 1: AssertionError".to_string(),
            stdout: "connecting\n".to_string(),
            stderr: "Traceback\n\x1b[2JAssertionError\n".to_string(),
        },
        Event::TaskFailed {
            task_id: "check".to_string(),
            error: "exited with code 1: AssertionError".to_string(),
        },
    ] {
        report.observe(0, &event);
    }
    report.finish(0, false, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        false,
        None,
        None,
    ))
    .unwrap();
    let task = &json["cases"][0]["combinations"][0]["tasks"][0];

    assert_eq!(task["error"], "exited with code 1: AssertionError");
    let output = task["output"].as_str().unwrap();
    assert!(output.starts_with("$ ./check.sh\n"), "{output}");
    assert!(output.contains("out | connecting"), "{output}");
    assert!(output.contains("err | Traceback"), "{output}");
    assert!(output.contains("AssertionError"), "{output}");
    assert!(!output.contains('\x1b'), "escape sequence kept: {output:?}");
}

#[test]
fn a_task_without_output_has_no_output_field() {
    let summary = RunSummary::from_reports("4a4abc57", &[failed_report()], false, None, None);
    let json = serde_json::to_value(&summary).unwrap();

    for task in json["cases"][0]["combinations"][0]["tasks"]
        .as_array()
        .unwrap()
    {
        assert!(task.get("output").is_none(), "{task}");
    }
}

/// Each refusal a task expected, with how it went, beside the output the report already has.
#[test]
fn a_rejected_step_gives_its_expected_text_and_outcome() {
    let mut report = RunReport::new("topic", Path::new("tests"), false);
    report.plan(0, vec![]);
    let observe = |report: &mut RunReport, event: Event| report.observe(0, &event);
    observe(
        &mut report,
        Event::TaskStarted {
            task_id: "refuse".to_string(),
        },
    );
    observe(
        &mut report,
        Event::RejectionExpected {
            task_id: "refuse".to_string(),
            request: "patch KafkaTopic/orders".to_string(),
            expected: jig_core::config::Refusal::Text("topicName is immutable".to_string()),
        },
    );
    observe(
        &mut report,
        Event::RejectionAnswered {
            task_id: "refuse".to_string(),
            object: Some("KafkaTopic/orders".to_string()),
            outcome: jig_core::events::RejectionOutcome::RejectedOtherwise,
            message: Some("connection refused".to_string()),
        },
    );
    observe(
        &mut report,
        Event::TaskFailed {
            task_id: "refuse".to_string(),
            error: "KafkaTopic/orders was rejected, but not with \"topicName is immutable\""
                .to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(1));

    let summary = RunSummary::from_reports("4a4abc57", &[report], false, None, None);
    let json = serde_json::to_value(&summary).unwrap();

    assert_eq!(
        json["cases"][0]["combinations"][0]["tasks"][0]["rejections"],
        serde_json::json!([{
            "request": "patch KafkaTopic/orders",
            "expected": "topicName is immutable",
            "outcome": "rejected-otherwise",
            "message": "connection refused",
        }])
    );
}

#[test]
fn json_names_each_of_the_case_s_namespaces_by_its_name() {
    let mut report = failed_report();
    report.observe(
        0,
        &Event::NamespaceCreated {
            name: "tenant".to_string(),
            namespace: "jig-zk-smoke-868b0000-tenant".to_string(),
        },
    );

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report, failed_report()],
        true,
        None,
        None,
    ))
    .unwrap();

    assert_eq!(
        json["cases"][0]["combinations"][0]["namespaces"],
        serde_json::json!({"tenant": "jig-zk-smoke-868b0000-tenant"})
    );
    assert!(
        json["cases"][1]["combinations"][0]
            .get("namespaces")
            .is_none(),
        "a case without namespaces: has no key"
    );
}

/// A refusal is evidence only together with whom it refused.
#[test]
fn json_names_the_service_account_of_each_step_and_refusal() {
    let mut report = RunReport::new("intrude", Path::new("tests"), false);
    report.plan(0, Vec::new());
    for event in [
        Event::TaskStarted {
            task_id: "intrude".to_string(),
        },
        Event::StepStarted {
            task_id: "intrude".to_string(),
            index: 0,
            label: "run kubectl create configmap own".to_string(),
        },
        Event::ActingAs {
            task_id: "intrude".to_string(),
            index: 0,
            account: "tenant/intruder".to_string(),
            namespace: "jig-intrude-1-tenant".to_string(),
        },
        Event::StepStarted {
            task_id: "intrude".to_string(),
            index: 1,
            label: "patch ConfigMap/settings".to_string(),
        },
        Event::RejectionExpected {
            task_id: "intrude".to_string(),
            request: "patch ConfigMap/settings".to_string(),
            expected: jig_core::config::Refusal::Text("immutable".to_string()),
        },
        Event::StepStarted {
            task_id: "intrude".to_string(),
            index: 2,
            label: "patch ConfigMap/settings".to_string(),
        },
        Event::ActingAs {
            task_id: "intrude".to_string(),
            index: 2,
            account: "tenant/intruder".to_string(),
            namespace: "jig-intrude-1-tenant".to_string(),
        },
        Event::RejectionExpected {
            task_id: "intrude".to_string(),
            request: "patch ConfigMap/settings".to_string(),
            expected: jig_core::config::Refusal::Text("forbidden".to_string()),
        },
        Event::TaskCompleted {
            task_id: "intrude".to_string(),
        },
    ] {
        report.observe(0, &event);
    }
    report.finish(0, true, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        false,
        None,
        None,
    ))
    .unwrap();

    let task = &json["cases"][0]["combinations"][0]["tasks"][0];
    assert_eq!(
        task["as"],
        serde_json::json!([
            {"step": 0, "service_account": "tenant/intruder"},
            {"step": 2, "service_account": "tenant/intruder"},
        ])
    );
    assert!(task["rejections"][0].get("as").is_none(), "{task}");
    assert_eq!(task["rejections"][1]["as"], "tenant/intruder");
}

/// Each step's start and duration, which a script reads without an OpenTelemetry collector. A step
/// the run left without an end has no duration rather than one measured to the moment of writing.
#[test]
fn json_has_each_step_s_start_and_duration() {
    // The wall clock steps back an hour once the first step has started, which must change the
    // start times and none of the durations.
    let wall = |seconds: f64| {
        let stepped_back = if seconds > 0.0 {
            seconds - 3600.0
        } else {
            seconds
        };
        "2026-12-01T10:00:00Z"
            .parse::<k8s_openapi::jiff::Timestamp>()
            .unwrap()
            .checked_add(k8s_openapi::jiff::SignedDuration::from_secs_f64(
                stepped_back,
            ))
            .unwrap()
    };
    let start = std::time::Instant::now();
    let monotonic = |seconds: f64| start + std::time::Duration::from_secs_f64(seconds);
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, Vec::new());
    let task_id = || "verify".to_string();
    let events = [
        (0.0, Event::TaskStarted { task_id: task_id() }),
        (
            0.0,
            Event::StepStarted {
                task_id: task_id(),
                index: 0,
                label: "apply 00-install.yaml".to_string(),
            },
        ),
        (
            2.5,
            Event::StepFinished {
                task_id: task_id(),
                index: 0,
                outcome: jig_core::events::StepOutcome::Passed,
            },
        ),
        (
            2.5,
            Event::StepStarted {
                task_id: task_id(),
                index: 1,
                label: "assert 01-assert.yaml".to_string(),
            },
        ),
        (
            62.75,
            Event::StepFinished {
                task_id: task_id(),
                index: 1,
                outcome: jig_core::events::StepOutcome::Failed,
            },
        ),
        (
            63.0,
            Event::StepStarted {
                task_id: task_id(),
                index: 2,
                label: "run".to_string(),
            },
        ),
    ];
    for (seconds, event) in &events {
        report.observe_at(0, event, wall(*seconds), monotonic(*seconds));
    }

    let summary = RunSummary::from_reports("4a4abc57", &[report], true, None, None);
    let json = serde_json::to_value(&summary).unwrap();
    let steps = &json["cases"][0]["combinations"][0]["tasks"][0]["steps"];
    assert_eq!(
        *steps,
        serde_json::json!([
            {"index": 0, "label": "apply 00-install.yaml", "outcome": "passed", "started": "2026-12-01T10:00:00Z", "elapsed_seconds": 2.5},
            {"index": 1, "label": "assert 01-assert.yaml", "outcome": "failed", "started": "2026-12-01T09:00:02.5Z", "elapsed_seconds": 60.25},
            {"index": 2, "label": "run", "outcome": "running", "started": "2026-12-01T09:01:03Z", "elapsed_seconds": null},
        ])
    );
}

#[test]
fn json_names_the_release_only_when_the_run_was_given_one() {
    let mut summary = RunSummary::from_reports("4a4abc57", &[failed_report()], true, None, None);
    let without = serde_json::to_value(&summary).unwrap();
    summary.release = Some("26.11".to_string());
    let with = serde_json::to_value(&summary).unwrap();

    assert!(without.get("release").is_none(), "{without}");
    assert_eq!(with["release"], "26.11");
}
