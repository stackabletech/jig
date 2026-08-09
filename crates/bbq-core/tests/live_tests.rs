use bbq_core::live::{compose_block, UnitState, UnitStatus};
use bbq_core::style::Style;
use std::time::Duration;

fn unit(label: &str, status: UnitStatus, detail: &str) -> UnitState {
    UnitState {
        tag: "[1/4]".to_string(),
        label: label.to_string(),
        status,
        detail: detail.to_string(),
        tail: Vec::new(),
        elapsed: Duration::from_secs_f64(12.3),
        started: None,
    }
}

#[test]
fn every_line_fits_the_terminal_width() {
    // A line longer than the terminal wraps, which makes the cursor-up count wrong and corrupts
    // the redraw. Truncation is what keeps the block a fixed number of rows.
    let units = vec![unit(
        "use_server_tls=true, use_client_auth_tls=true, openshift=false, zookeeper_version=3.9.4",
        UnitStatus::Running,
        "install-zookeeper waiting for StatefulSet/test-zk-server-primary",
    )];

    for width in [40usize, 80, 120] {
        for line in compose_block(&units, width, &Style::plain()) {
            assert!(
                line.chars().count() <= width,
                "width {width} exceeded by {} chars: {line:?}",
                line.chars().count()
            );
        }
    }
}

#[test]
fn a_truncated_line_is_marked_so_it_does_not_read_as_complete() {
    let units = vec![unit(
        "a-very-long-dimension-label-that-will-not-fit-in-a-narrow-terminal=true",
        UnitStatus::Running,
        "some task",
    )];

    let lines = compose_block(&units, 40, &Style::plain());
    assert!(lines[0].contains('…'), "expected an ellipsis: {:?}", lines[0]);
}

#[test]
fn a_running_unit_shows_a_short_output_tail() {
    let mut u = unit("a", UnitStatus::Running, "task");
    for i in 0..10 {
        u.push_tail(&format!("line {i}"));
    }
    let lines = compose_block(&[u], 200, &Style::plain());

    // The block has to stay a predictable height, so only the last few lines survive.
    assert_eq!(lines.len(), 1 + UnitState::TAIL_LINES);
    assert!(lines.last().unwrap().contains("line 9"));
    assert!(!lines.iter().any(|l| l.contains("line 0")));
}

#[test]
fn a_finished_unit_shows_no_tail() {
    let mut u = unit("a", UnitStatus::Passed, "task");
    u.push_tail("noise");
    let lines = compose_block(&[u], 200, &Style::plain());

    assert_eq!(lines.len(), 1, "finished units collapse to one row");
}

#[test]
fn a_task_row_without_a_tag_has_no_double_space() {
    let mut u = unit("", UnitStatus::Running, "install-zookeeper");
    u.tag = "install-zookeeper".to_string();
    u.label = String::new();
    let lines = compose_block(&[u], 200, &Style::plain());

    assert!(!lines[0].contains("  "), "unexpected double space: {:?}", lines[0]);
}

#[test]
fn each_status_is_visually_distinct() {
    let units = vec![
        unit("a", UnitStatus::Running, "task"),
        unit("b", UnitStatus::Passed, ""),
        unit("c", UnitStatus::Failed, "task"),
        unit("d", UnitStatus::Pending, ""),
        unit("e", UnitStatus::Skipped, ""),
    ];

    let lines = compose_block(&units, 200, &Style::plain());
    let glyphs: Vec<char> = lines
        .iter()
        .map(|l| l.trim_start().chars().next().unwrap())
        .collect();

    let mut unique = glyphs.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), glyphs.len(), "statuses share a glyph: {glyphs:?}");
}

#[test]
fn a_finished_unit_collapses_to_one_line_without_detail() {
    let units = vec![unit("a", UnitStatus::Passed, "this detail is stale")];
    let lines = compose_block(&units, 200, &Style::plain());

    assert_eq!(lines.len(), 1);
    assert!(
        !lines[0].contains("stale"),
        "a finished unit should not keep showing what it was doing: {:?}",
        lines[0]
    );
}

#[test]
fn a_running_unit_shows_what_it_is_waiting_for() {
    let units = vec![unit(
        "a",
        UnitStatus::Running,
        "install-zookeeper waiting for StatefulSet",
    )];
    let lines = compose_block(&units, 200, &Style::plain());

    assert!(lines[0].contains("install-zookeeper"), "{:?}", lines[0]);
    assert!(lines[0].contains("12.3s"), "elapsed should tick: {:?}", lines[0]);
}

#[test]
fn only_dimensions_that_differ_are_shown_per_row() {
    // Pinning openshift and the version leaves them identical on every row, so repeating them
    // pushes the part you are actually comparing off the right-hand edge.
    let combos = vec![
        vec![
            ("openshift".to_string(), "false".to_string()),
            ("tls".to_string(), "true".to_string()),
            ("version".to_string(), "3.9.4".to_string()),
        ],
        vec![
            ("openshift".to_string(), "false".to_string()),
            ("tls".to_string(), "false".to_string()),
            ("version".to_string(), "3.9.4".to_string()),
        ],
    ];

    let varying = bbq_core::live::varying_dimensions(&combos);
    assert_eq!(varying, vec!["tls".to_string()]);
    assert_eq!(bbq_core::live::short_label(&combos[0], &varying), "tls=true");
}

#[test]
fn a_single_combination_still_shows_its_dimensions() {
    let combos = vec![vec![("tls".to_string(), "true".to_string())]];
    let varying = bbq_core::live::varying_dimensions(&combos);
    assert!(varying.is_empty(), "nothing varies with one combination");
    assert_eq!(bbq_core::live::short_label(&combos[0], &varying), "tls=true");
}

#[test]
fn only_failures_interrupt_the_live_view() {
    use bbq_core::events::Event;

    assert!(!bbq_core::live::is_notable(&Event::TaskStarted {
        task_id: "setup".to_string()
    }));
    assert!(!bbq_core::live::is_notable(&Event::CleanupCompleted));
    assert!(bbq_core::live::is_notable(&Event::TaskFailed {
        task_id: "verify".to_string(),
        error: "boom".to_string(),
    }));
}
