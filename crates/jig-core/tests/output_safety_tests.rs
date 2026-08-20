use jig_core::events::Event;
use jig_core::output::EventFormatter;
use jig_core::style::Style;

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
        .expect("stderr rendered");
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
        .expect("detail rendered");
    assert!(
        detail.starts_with("      "),
        "detail should sit under its event line, not at column 0: {detail:?}"
    );
}
