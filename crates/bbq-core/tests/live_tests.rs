use bbq_core::live::{compose_block, UnitState, UnitStatus};
use bbq_core::style::Style;
use std::time::Duration;

fn unit(label: &str, status: UnitStatus, detail: &str) -> UnitState {
    UnitState {
        tag: "[1/4]".to_string(),
        label: label.to_string(),
        status,
        detail: detail.to_string(),
        elapsed: Duration::from_secs_f64(12.3),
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
fn each_status_is_visually_distinct() {
    let units = vec![
        unit("a", UnitStatus::Running, "task"),
        unit("b", UnitStatus::Passed, ""),
        unit("c", UnitStatus::Failed, "task"),
        unit("d", UnitStatus::Pending, ""),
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
