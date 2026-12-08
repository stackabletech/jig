use std::time::Duration;

use jig_core::{events::Event, output::EventFormatter, style::Style};

fn scenario_completed(passed: bool) -> Event {
    Event::ScenarioCompleted {
        passed,
        cancelled: false,
        elapsed: Duration::from_secs(3),
        known_defect: None,
    }
}

#[test]
fn disabled_style_emits_no_escape_codes() {
    let formatter = EventFormatter::with_style(Style::plain());
    let line = formatter.format(&scenario_completed(false));

    assert!(
        !line.contains('\x1b'),
        "piped output must stay plain: {line:?}"
    );
    assert!(line.contains("FAILED"));
}

#[test]
fn failure_is_red_and_success_is_green() {
    let formatter = EventFormatter::with_style(Style::enabled());

    let failed = formatter.format(&scenario_completed(false));
    assert!(failed.contains("\x1b[31m"), "expected red: {failed:?}");

    let passed = formatter.format(&scenario_completed(true));
    assert!(passed.contains("\x1b[32m"), "expected green: {passed:?}");
}

#[test]
fn a_diff_colours_expected_and_actual_differently() {
    let formatter = EventFormatter::with_style(Style::enabled());
    let line = formatter.format(&Event::AssertionFailed {
        task_id: "zk".to_string(),
        kind: "StatefulSet".to_string(),
        name: "test-zk".to_string(),
        diff: "  status.readyReplicas:\n-   2\n+   3\n".to_string(),
    });

    // The whole point of a diff is telling the two sides apart at a glance.
    assert!(
        line.contains("\x1b[31m-   2"),
        "actual should be red: {line:?}"
    );
    assert!(
        line.contains("\x1b[32m+   3"),
        "expected should be green: {line:?}"
    );
}
