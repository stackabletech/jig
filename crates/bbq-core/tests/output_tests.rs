use bbq_core::events::Event;
use bbq_core::output::format_event;
use std::time::Duration;

#[test]
fn format_scenario_started() {
    let event = Event::ScenarioStarted {
        name: "smoke".to_string(),
        namespace: "bbq-smoke-abc".to_string(),
    };
    let output = format_event(&event);
    assert!(output.contains("smoke"));
    assert!(output.contains("bbq-smoke-abc"));
}

#[test]
fn format_assertion_failed_shows_diff() {
    let event = Event::AssertionFailed {
        task_id: "hdfs".to_string(),
        kind: "StatefulSet".to_string(),
        name: "hdfs-namenode-default".to_string(),
        diff: "  status:\n-   readyReplicas: 2\n+   readyReplicas: 1".to_string(),
    };
    let output = format_event(&event);
    assert!(output.contains("FAILED"));
    assert!(output.contains("readyReplicas"));
}

#[test]
fn format_task_completed() {
    let event = Event::TaskCompleted {
        task_id: "setup".to_string(),
    };
    let output = format_event(&event);
    assert!(output.contains("setup"));
    assert!(output.contains("Done"));
}

#[test]
fn format_scenario_completed_passed() {
    let event = Event::ScenarioCompleted {
        passed: true,
        elapsed: Duration::from_secs_f64(12.5),
    };
    let output = format_event(&event);
    assert!(output.contains("PASSED"));
    assert!(output.contains("12.5s"));
}
