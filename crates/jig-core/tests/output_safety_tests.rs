use jig_core::{
    events::{Event, MatrixEvent},
    output::{EventFormatter, MatrixFormatter},
    style::Style,
};
use rstest::rstest;

fn run_completed(stdout: &str, stderr: &str) -> Event {
    Event::RunCompleted {
        task_id: "check".to_string(),
        exit_code: 0,
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
    }
}

#[test]
fn captured_output_cannot_switch_the_terminal_to_the_alternate_screen() {
    // A command run inside a container can emit anything. Passing it through verbatim lets it
    // reshape the terminal jig is printing to — the alt-screen sequence leaves the shell looking
    // wiped after jig exits.
    let formatter = EventFormatter::with_style(Style::plain());
    let line = formatter.format(&run_completed("\x1b[?1049hhello\x1b[2J", ""));

    assert!(
        !line.contains('\x1b'),
        "captured output must not carry escape sequences: {line:?}"
    );
    assert!(line.contains("hello"), "the actual text survives: {line:?}");
}

#[test]
fn captured_output_keeps_its_own_lines_but_drops_control_characters() {
    let formatter = EventFormatter::with_style(Style::plain());
    let line = formatter.format(&run_completed("first\nsecond\x07\ttabbed", ""));

    assert!(line.contains("first"));
    assert!(line.contains("second"));
    assert!(line.contains("tabbed"));
    assert!(!line.contains('\x07'), "bell should be dropped: {line:?}");
}

#[test]
fn stderr_lines_are_highlighted_so_they_stand_out_in_bulk() {
    let formatter = EventFormatter::with_style(Style::enabled());
    let line = formatter.format(&run_completed("ordinary\n", "something went wrong\n"));

    let err_line = line
        .lines()
        .find(|l| l.contains("something went wrong"))
        .expect("stderr must have rendered");
    assert!(
        err_line.contains("\x1b[33m") || err_line.contains("\x1b[31m"),
        "stderr should be highlighted among hundreds of stdout lines: {err_line:?}"
    );
}

#[test]
fn a_long_assertion_error_is_bounded_inline() {
    let formatter = EventFormatter::with_style(Style::plain());
    let long_diff = (0..200)
        .map(|i| format!("-   line {i}"))
        .collect::<Vec<_>>()
        .join("\n");

    let rendered = formatter.format(&Event::AssertionFailed {
        task_id: "zk".to_string(),
        kind: "StatefulSet".to_string(),
        name: "test-zk".to_string(),
        diff: long_diff,
    });

    let lines: Vec<&str> = rendered.lines().collect();
    assert!(
        lines.len() < 30,
        "a 200-line diff should not flood the stream; the failure report has the whole thing. \
         Got {} lines",
        lines.len()
    );
    assert!(
        rendered.contains("more lines"),
        "truncation must be stated: {rendered}"
    );
}

#[test]
fn assertion_detail_is_indented_under_its_line() {
    let formatter = EventFormatter::with_style(Style::plain());
    let rendered = formatter.format(&Event::AssertionFailed {
        task_id: "zk".to_string(),
        kind: "StatefulSet".to_string(),
        name: "never-created".to_string(),
        diff: "StatefulSet/never-created not found".to_string(),
    });

    let detail = rendered
        .lines()
        .find(|l| l.contains("not found"))
        .expect("the detail must have rendered");
    assert!(
        detail.starts_with("      "),
        "detail should sit under its event line, not at column 0: {detail:?}"
    );
}

/// The alt-screen sequence, which is the one that outlives the process: the shell looks wiped
/// after jig exits and only a fresh terminal recovers it.
const HOSTILE: &str = "\x1b[?1049hgone\x1b[2J";

#[rstest]
#[case::task_failed(Event::TaskFailed {
    task_id: "check".to_string(),
    // A failed `run:` step builds its error out of its own stdout and stderr.
    error: format!("command failed\nstdout: {HOSTILE}\nstderr: "),
})]
#[case::assert_failed(Event::AssertFailed {
    task_id: "check".to_string(),
    command: "kubectl get pods".to_string(),
    // Carries the cluster's own event messages.
    error: format!("no pod became ready: {HOSTILE}"),
    elapsed: std::time::Duration::from_secs(1),
    stdout: String::new(),
    stderr: String::new(),
})]
#[case::run_failed(Event::RunFailed {
    task_id: "check".to_string(),
    // `cluster_complaints` quotes container status and event text.
    error: format!("command exited with code 1\n{HOSTILE}"),
    stdout: String::new(),
    stderr: String::new(),
})]
#[case::assertion_retrying(Event::AssertionRetrying {
    task_id: "check".to_string(),
    // On the `manifests:` path this is `summarise_diff` over live field values.
    detail: format!("ConfigMap/generated: data.greeting is {HOSTILE}"),
})]
#[case::var_bound(Event::VarBound {
    task_id: "check".to_string(),
    name: "leader".to_string(),
    // Read out of command output or off a cluster object.
    value: HOSTILE.to_string(),
})]
fn no_event_carrying_foreign_text_can_reshape_the_terminal(#[case] event: Event) {
    let formatter = EventFormatter::with_style(Style::plain());
    let line = formatter.format(&event);

    assert!(
        !line.contains('\x1b'),
        "text jig did not produce must not reach the terminal verbatim: {line:?}"
    );
    assert!(
        line.contains("gone"),
        "the text itself still has to survive: {line:?}"
    );
}

/// The matrix summary keeps its own copy of a task's error and prints it at the end of the run,
/// long after the event that carried it went past.
#[test]
fn the_failure_summary_cannot_reshape_the_terminal_either() {
    let mut formatter = MatrixFormatter::with_style(Style::plain());
    formatter.format(&MatrixEvent::Planned {
        total: 1,
        combinations: vec![vec![("openshift".to_string(), "false".to_string())]],
        parallel: 1,
    });
    formatter.format(&MatrixEvent::Scenario {
        index: 0,
        event: Event::TaskFailed {
            task_id: "check".to_string(),
            error: format!("command failed: {HOSTILE}"),
        },
    });
    formatter.format(&MatrixEvent::CombinationFinished {
        index: 0,
        passed: false,
        elapsed: std::time::Duration::from_secs(1),
    });

    let summary = formatter.failure_summary();
    assert!(
        !summary.contains('\x1b'),
        "the summary replays a stored error and must sanitize it too: {summary:?}"
    );
}
