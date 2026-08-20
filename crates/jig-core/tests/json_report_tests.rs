use jig_core::events::Event;
use jig_core::report::{RunReport, RunSummary};
use std::path::Path;
use std::time::Duration;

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
    let summary = RunSummary::from_reports(vec![failed_report()], true);
    let json = serde_json::to_value(&summary).unwrap();

    assert_eq!(json["schema"], 1);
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
    let summary = RunSummary::from_reports(vec![failed_report()], false);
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
        "jig run --case zk-smoke --set use_server_tls=true --set openshift=false"
    );
    assert_eq!(combination["namespace_kept"], false);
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

    let summary = RunSummary::from_reports(vec![report], false);
    let json = serde_json::to_value(&summary).unwrap();

    assert_eq!(json["passed"], true);
    assert_eq!(json["cases"][0]["combinations"][0]["outcome"], "passed");
    assert!(json["cases"][0]["combinations"][0]["failed_task"].is_null());
}
