use bbq_core::events::{Event, MatrixEvent};
use bbq_core::output::MatrixFormatter;

#[test]
fn every_line_of_a_multi_line_event_carries_its_combination_tag() {
    let mut formatter = MatrixFormatter::new();
    formatter.format(&MatrixEvent::Planned {
        total: 4,
        combinations: vec![
            vec![("tls".to_string(), "true".to_string())],
            vec![("tls".to_string(), "false".to_string())],
            vec![("x".to_string(), "1".to_string())],
            vec![("x".to_string(), "2".to_string())],
        ],
        parallel: 4,
    });

    let rendered = formatter.format(&MatrixEvent::Scenario {
        index: 0,
        event: Event::RunCompleted {
            task_id: "check".to_string(),
            exit_code: 0,
            stdout: "first line\nsecond line".to_string(),
            stderr: "a warning".to_string(),
        },
    });

    // Tagging only the first line leaves continuation lines unattributed, which is unreadable
    // once combinations interleave.
    for line in rendered.lines() {
        assert!(
            line.starts_with("[1/4] "),
            "every line needs its tag, got: {line:?}"
        );
    }
    assert!(rendered.contains("second line"));
    assert!(rendered.contains("a warning"));
}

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

#[test]
fn cleanup_reports_how_long_it_took() {
    // On zk-smoke this is 15.3s of a 37.6s wall clock, and the scenario line deliberately does not
    // include it. Without a number here that time is simply missing from the output.
    let event = Event::CleanupCompleted {
        elapsed: Duration::from_secs_f64(15.3),
    };
    let output = format_event(&event);
    assert!(output.contains("15.3s"), "{output}");
}
