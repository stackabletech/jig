use std::time::Duration;

use jig_core::{
    events::Event,
    live::{
        UnitState, UnitStatus, apply_step_event, compose_block, compose_record, format_duration,
        pane_rows,
    },
    style::Style,
};

fn unit(label: &str, status: UnitStatus, detail: &str) -> UnitState {
    UnitState {
        tag: "[1/4]".to_string(),
        label: label.to_string(),
        status,
        detail: detail.to_string(),
        steps: Vec::new(),
        elapsed: Duration::from_secs_f64(12.3),
        progress: None,
        started: None,
        namespace: None,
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
        for line in compose_block(&units, None, width, 100, &Style::plain()) {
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

    let lines = compose_block(&units, None, 40, 100, &Style::plain());
    assert!(
        lines[0].contains('…'),
        "expected an ellipsis: {:?}",
        lines[0]
    );
}

/// A running unit shows its steps, with the same glyphs as the rows above.
///
/// This replaces a test that pinned the old behaviour, a tail of the last few log lines. The point
/// of the change: a log can only show what already happened, so a task running a twenty-second
/// chart install sat under an empty pane.
#[test]
fn a_running_unit_shows_its_steps() {
    let mut u = unit("a", UnitStatus::Running, "install-minio");
    for (index, label) in ["helm minio", "manifests minio-assert.yaml"]
        .iter()
        .enumerate()
    {
        apply_step_event(
            &mut u,
            &Event::StepStarted {
                task_id: "install-minio".to_string(),
                index,
                label: label.to_string(),
            },
        );
    }
    apply_step_event(
        &mut u,
        &Event::StepFinished {
            task_id: "install-minio".to_string(),
            index: 0,
            outcome: jig_core::events::StepOutcome::Passed,
        },
    );

    let lines = compose_block(&[u], None, 200, 100, &Style::plain());

    assert_eq!(lines.len(), 3, "the task and both of its steps: {lines:?}");
    assert!(lines[1].contains("✔ helm minio"), "{}", lines[1]);
    assert!(
        lines[2].contains("▶ manifests minio-assert.yaml"),
        "{}",
        lines[2]
    );
}

/// The counter is what stops a step holding seventeen assertions reading "running" for minutes.
#[test]
fn a_manifests_step_counts_its_assertions() {
    let mut u = unit("a", UnitStatus::Running, "install-trino");
    let task = "install-trino".to_string();
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: task.clone(),
            index: 0,
            label: "manifests trino-assert.yaml".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::StepItems {
            task_id: task.clone(),
            index: 0,
            total: 17,
        },
    );
    apply_step_event(
        &mut u,
        &Event::AssertionPolling {
            task_id: task.clone(),
            kind: "Service".to_string(),
            name: "trino-coordinator".to_string(),
        },
    );

    let lines = compose_block(&[u.clone()], None, 200, 100, &Style::plain());
    assert!(lines[1].contains("0/17"), "{}", lines[1]);
    assert!(
        lines[1].contains("waiting for Service/trino-coordinator"),
        "{}",
        lines[1]
    );

    apply_step_event(
        &mut u,
        &Event::AssertionMatched {
            task_id: task,
            kind: "Service".to_string(),
            name: "trino-coordinator".to_string(),
            elapsed: std::time::Duration::from_secs(1),
        },
    );
    let lines = compose_block(&[u], None, 200, 100, &Style::plain());
    assert!(lines[1].contains("1/17"), "{}", lines[1]);
}

/// A delete waiting for what it took to come back counts them, as a manifests step counts its
/// assertions.
#[test]
fn a_delete_step_counts_what_has_come_back() {
    let mut u = unit("a", UnitStatus::Running, "sweep");
    let task = "sweep".to_string();
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: task.clone(),
            index: 0,
            label: "delete ConfigMap -l app=x".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::Deleted {
            task_id: task.clone(),
            kind: "ConfigMap".to_string(),
            names: vec!["a".to_string(), "b".to_string()],
            window: Some(Duration::from_secs(30)),
        },
    );
    apply_step_event(
        &mut u,
        &Event::StepItems {
            task_id: task.clone(),
            index: 0,
            total: 2,
        },
    );
    let lines = compose_block(&[u.clone()], None, 200, 100, &Style::plain());
    assert!(lines[1].contains("0/2"), "{}", lines[1]);
    assert!(
        lines[1].contains("waiting up to 30s for 2 object(s) to come back"),
        "{}",
        lines[1]
    );

    apply_step_event(
        &mut u,
        &Event::Recreated {
            task_id: task,
            kind: "ConfigMap".to_string(),
            name: "a".to_string(),
            elapsed: Duration::from_secs(1),
        },
    );
    let lines = compose_block(&[u], None, 200, 100, &Style::plain());
    assert!(lines[1].contains("1/2"), "{}", lines[1]);
}

#[test]
fn a_task_row_without_a_tag_has_no_double_space() {
    let mut u = unit("", UnitStatus::Running, "install-zookeeper");
    u.tag = "install-zookeeper".to_string();
    u.label = String::new();
    let lines = compose_block(&[u], None, 200, 100, &Style::plain());

    assert!(
        !lines[0].contains("  "),
        "unexpected double space: {:?}",
        lines[0]
    );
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

    let lines = compose_block(&units, None, 200, 100, &Style::plain());
    let glyphs: Vec<char> = lines
        .iter()
        .map(|l| l.trim_start().chars().next().unwrap())
        .collect();

    let mut unique = glyphs.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        glyphs.len(),
        "statuses share a glyph: {glyphs:?}"
    );
}

#[test]
fn a_finished_unit_collapses_to_one_line_without_detail() {
    let units = vec![unit("a", UnitStatus::Passed, "this detail is stale")];
    let lines = compose_block(&units, None, 200, 100, &Style::plain());

    assert_eq!(lines.len(), 1);
    assert!(
        !lines[0].contains("stale"),
        "a finished unit should not keep showing what it was doing: {:?}",
        lines[0]
    );
}

#[test]
fn a_skipped_unit_keeps_the_reason_it_was_skipped() {
    // The counter-case to the test above: a skipped unit's detail is not what it *was* doing, it is
    // the whole outcome. With the live block up nothing else prints it, so dropping it here means a
    // conditional task disappears from the run with no explanation anywhere.
    let units = vec![unit(
        "patch-namespace",
        UnitStatus::Skipped,
        "skipped: condition 'facts.cluster.openshift' is false",
    )];
    let lines = compose_block(&units, None, 200, 100, &Style::plain());

    assert!(
        lines[0].contains("facts.cluster.openshift"),
        "{:?}",
        lines[0]
    );
    assert!(
        !lines[0].contains("12s"),
        "a skipped unit never ran, so its elapsed time is not a measurement: {:?}",
        lines[0]
    );
}

#[test]
fn the_scrollback_record_keeps_the_reason_a_task_was_skipped() {
    // The block is erased when the run ends and this is what replaces it. On a passing run it is
    // the *only* thing left: no failure report, and with the block up the Skipped event was never
    // printed, so a reason dropped here is a reason nowhere.
    let units = vec![
        unit("install-zookeeper", UnitStatus::Passed, ""),
        unit(
            "patch-namespace",
            UnitStatus::Skipped,
            "skipped: condition 'facts.cluster.openshift' is false",
        ),
    ];
    let lines = compose_record(&units, None, 200, &Style::plain());

    assert!(!lines[0].contains("skipped"), "{:?}", lines[0]);
    assert!(
        lines[1].contains("facts.cluster.openshift"),
        "{:?}",
        lines[1]
    );
}

#[test]
fn a_running_unit_shows_what_it_is_waiting_for() {
    let units = vec![unit(
        "a",
        UnitStatus::Running,
        "install-zookeeper waiting for StatefulSet",
    )];
    let lines = compose_block(&units, None, 200, 100, &Style::plain());

    assert!(lines[0].contains("install-zookeeper"), "{:?}", lines[0]);
    assert!(
        lines[0].contains("12s"),
        "elapsed should tick: {:?}",
        lines[0]
    );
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

    let varying = jig_core::live::varying_dimensions(&combos);
    assert_eq!(varying, vec!["tls".to_string()]);
    assert_eq!(
        jig_core::live::short_label(&combos[0], &varying),
        "tls=true"
    );
}

#[test]
fn a_single_combination_still_shows_its_dimensions() {
    let combos = vec![vec![("tls".to_string(), "true".to_string())]];
    let varying = jig_core::live::varying_dimensions(&combos);
    assert!(varying.is_empty(), "nothing varies with one combination");
    assert_eq!(
        jig_core::live::short_label(&combos[0], &varying),
        "tls=true"
    );
}

#[test]
fn a_combination_without_dimensions_is_named_as_such() {
    // An empty label leaves the row as `[1/1] 1/1 drift`, the tag and the task count side by side.
    let combos: Vec<Vec<(String, String)>> = vec![Vec::new()];
    let varying = jig_core::live::varying_dimensions(&combos);
    assert_eq!(
        jig_core::live::short_label(&combos[0], &varying),
        "(no dimensions)"
    );
}

#[test]
fn only_failures_interrupt_the_live_view() {
    use jig_core::events::Event;

    assert!(!jig_core::live::is_notable(&Event::TaskStarted {
        task_id: "setup".to_string()
    }));
    assert!(!jig_core::live::is_notable(&Event::CleanupCompleted {
        elapsed: Duration::from_secs(15)
    }));
    assert!(jig_core::live::is_notable(&Event::TaskFailed {
        task_id: "verify".to_string(),
        error: "boom".to_string(),
    }));
    // Not a failure, but something may be left on the cluster, and nothing else would say so.
    assert!(jig_core::live::is_notable(&Event::CleanupWarning {
        message: "deleting Pod/stuck failed: forbidden".to_string(),
    }));
}

// The summary line is the only row that outlives every task row, so it is the only place a phase
// after the last task can be shown. A single-case run tears down *after* all task rows have
// finished, so without it the 10-30s of teardown reads as a display frozen at "7/7 done".

#[test]
fn a_run_that_is_still_cleaning_up_does_not_read_as_finished() {
    use jig_core::live::{Phase, summary_line};

    let line = summary_line(
        "zk-smoke",
        Some(Phase::CleaningUp),
        7,
        7,
        0,
        0,
        false,
        Duration::from_secs(48),
    );
    assert!(
        line.contains("cleaning up"),
        "7/7 done with teardown still running must say so: {line:?}"
    );
}

#[test]
fn the_phase_precedes_the_counts_so_truncation_cannot_eat_it() {
    use jig_core::live::{Phase, summary_line};

    let line = summary_line(
        "zk-smoke",
        Some(Phase::CleaningUp),
        7,
        7,
        0,
        0,
        false,
        Duration::from_secs(48),
    );
    let phase_at = line.find("cleaning up").expect("the phase must be set");
    let count_at = line.find("7/7").expect("the counts must be set");
    assert!(
        phase_at < count_at,
        "the phase has to sit left of the counts or a narrow terminal drops it: {line:?}"
    );
}

#[test]
fn each_phase_is_named_in_the_cli_s_own_vocabulary() {
    use jig_core::live::Phase;

    // "cleaning up" matches `--cleanup` and the plain formatter's "Cleaning up...". Teardown is the
    // internal name for the same thing and introducing it here would be a third word for one idea.
    assert_eq!(Phase::SettingUp.as_str(), "setting up");
    assert_eq!(Phase::Running.as_str(), "running");
    assert_eq!(Phase::CleaningUp.as_str(), "cleaning up");
}

#[test]
fn a_matrix_run_has_no_single_phase() {
    use jig_core::live::summary_line;

    // Combinations are genuinely at different phases at the same time, and each one's own row
    // already shows what it is doing. Inventing an aggregate would be inventing a fact.
    let line = summary_line("zk-smoke", None, 2, 4, 1, 0, false, Duration::from_secs(12));
    assert!(line.contains("2/4 done"), "{line:?}");
    assert!(line.contains("1 failed"), "{line:?}");
    // Two spaces is the line's existing separator; three would be the hole the phase left behind.
    assert!(
        !line.contains("   "),
        "omitting the phase must not leave a gap: {line:?}"
    );
}

#[test]
fn durations_are_whole_seconds() {
    // Sub-second precision ticking at 8Hz is motion pretending to be information.
    assert_eq!(format_duration(Duration::from_secs_f64(18.64)), "18s");
    assert_eq!(format_duration(Duration::from_secs(83)), "1m 23s");
}

#[test]
fn detail_gets_a_share_of_the_block_before_the_rows_do() {
    let mut units = vec![
        unit("a", UnitStatus::Running, "t"),
        unit("b", UnitStatus::Running, "t"),
        unit("c", UnitStatus::Running, "t"),
        unit("d", UnitStatus::Running, "t"),
    ];
    // 19 usable rows, a third for detail, split four ways.
    assert_eq!(pane_rows(&units, 20, 1), 1);

    units[0].status = UnitStatus::Passed;
    units[1].status = UnitStatus::Passed;
    // Two still running, so they get more each — but the *total* given to detail is unchanged, so
    // the block does not reflow every time a unit finishes.
    assert_eq!(pane_rows(&units, 20, 1), 3);
}

/// Detail is budgeted before the rows, not from what they leave over. Ten pending tasks each
/// reserving a line of intent would otherwise starve the one thing actually happening.
#[test]
fn a_long_task_list_does_not_starve_the_running_task() {
    let mut units: Vec<UnitState> = (0..10)
        .map(|i| unit(&format!("[{i}]"), UnitStatus::Pending, &format!("task-{i}")))
        .collect();
    units[3].status = UnitStatus::Running;

    // Ten tasks in a twelve-row terminal: under the old rule this was zero.
    assert!(
        pane_rows(&units, 12, 1) >= 1,
        "the running task must keep room to say what it is doing"
    );
}

#[test]
fn the_block_never_exceeds_its_height_budget() {
    let mut units: Vec<UnitState> = (0..6)
        .map(|_| unit("combination", UnitStatus::Running, "task"))
        .collect();
    // Twenty steps each, six units running: far more than any terminal, which is the point.
    for u in &mut units {
        u.steps = (0..20)
            .map(|i| jig_core::live::StepState::new(format!("step {i}")))
            .collect();
        u.steps[7].status = UnitStatus::Running;
    }

    for height in [3usize, 8, 12, 40] {
        let lines = compose_block(&units, Some("summary"), 100, height, &Style::plain());
        assert!(
            lines.len() <= height,
            "height {height} exceeded with {} rows - the cursor-up erase would walk off screen",
            lines.len()
        );
    }
}

/// In a matrix run the unit is a *combination*, so every task inside it restarts step numbering at
/// zero. The list belongs to whichever task is running now, or the second task's first step would
/// land on top of the first task's and the subtree would show a mix of both.
#[test]
fn a_new_task_replaces_the_step_list() {
    let mut u = unit("a", UnitStatus::Running, "trino_version=481");

    apply_step_event(
        &mut u,
        &Event::TaskStarted {
            task_id: "install-minio".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: "install-minio".to_string(),
            index: 0,
            label: "helm minio".to_string(),
        },
    );
    assert_eq!(u.steps.len(), 1);

    apply_step_event(
        &mut u,
        &Event::TaskStarted {
            task_id: "install-hive".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: "install-hive".to_string(),
            index: 0,
            label: "manifests hive.yaml".to_string(),
        },
    );

    assert_eq!(
        u.steps.len(),
        1,
        "the previous task's steps are gone, not merged"
    );
    assert_eq!(u.steps[0].label, "manifests hive.yaml");
}

/// A sub-second step keeps a decimal, because `0s` reads as unmeasured rather than fast.
/// Sub-second is where step durations actually live: applying a file, a chart already installed.
#[test]
fn a_sub_second_duration_keeps_a_decimal() {
    use std::time::Duration;
    assert_eq!(format_duration(Duration::from_millis(600)), "0.6s");
    assert_eq!(format_duration(Duration::from_millis(40)), "0.0s");
    // Whole seconds stay whole: a 17-second install does not need a decimal.
    assert_eq!(format_duration(Duration::from_millis(17_200)), "17s");
    assert_eq!(format_duration(Duration::from_secs(61)), "1m 01s");
}

/// A combination row stays Running through teardown, so its subtree would otherwise keep showing
/// the last task's steps under a row that says "cleaning up".
#[test]
fn cleanup_clears_the_step_list() {
    let mut u = unit("a", UnitStatus::Running, "trino_version=481");
    apply_step_event(
        &mut u,
        &Event::TaskStarted {
            task_id: "check".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: "check".to_string(),
            index: 0,
            label: "check check.py".to_string(),
        },
    );
    assert_eq!(u.steps.len(), 1);

    apply_step_event(&mut u, &Event::CleanupStarted);
    assert!(u.steps.is_empty(), "teardown is not the last task's steps");
}

/// A combination's children are its *tasks*, listed from the start and staying put.
///
/// Not a summary of the level below it. A row whose label and subtree are replaced each time the
/// task changes is a sliding window rather than a list, and a reader cannot tell what is left.
/// These are the same rows a plain run shows at the top level, one level in.
#[test]
fn a_combination_lists_its_tasks_and_they_stay_put() {
    use jig_core::live::{apply_task_event, task_rows};

    let tasks: Vec<String> = ["setup", "install-minio", "install-hive"]
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    let mut u = unit("[1/3]", UnitStatus::Running, "trino_version=481");
    u.steps = task_rows(&tasks);

    apply_task_event(
        &mut u,
        &Event::TaskStarted {
            task_id: "setup".to_string(),
        },
    );
    apply_task_event(
        &mut u,
        &Event::TaskCompleted {
            task_id: "setup".to_string(),
        },
    );
    apply_task_event(
        &mut u,
        &Event::TaskStarted {
            task_id: "install-minio".to_string(),
        },
    );
    apply_task_event(
        &mut u,
        &Event::HelmInstalling {
            task_id: "install-minio".to_string(),
            release: "minio".to_string(),
            chart: "minio".to_string(),
        },
    );

    let lines = compose_block(&[u], None, 200, 100, &Style::plain());

    assert_eq!(
        lines.len(),
        4,
        "the combination and all three tasks: {lines:?}"
    );
    assert!(lines[1].contains("✔ setup"), "{}", lines[1]);
    assert!(lines[2].contains("▶ install-minio"), "{}", lines[2]);
    assert!(lines[2].contains("installing minio"), "{}", lines[2]);
    // The one that has not run yet is present rather than appearing later.
    assert!(lines[3].contains("· install-hive"), "{}", lines[3]);
}

/// A skipped task's row reads the same in a combination's subtree as at a plain run's top level
/// and in the failure report's task list. Bare, `dependency 'broken' failed` reads as this task's
/// own failure.
#[test]
fn a_combination_s_skipped_task_says_it_was_skipped() {
    use jig_core::live::{apply_task_event, task_rows};

    let mut u = unit("[1/2]", UnitStatus::Running, "variant=a");
    u.steps = task_rows(&["broken".to_string(), "never-runs".to_string()]);
    apply_task_event(
        &mut u,
        &Event::TaskSkipped {
            task_id: "never-runs".to_string(),
            reason: "dependency 'broken' failed".to_string(),
        },
    );

    assert_eq!(u.steps[1].status, UnitStatus::Skipped);
    assert_eq!(u.steps[1].detail, "skipped: dependency 'broken' failed");
}

/// A window that hides things silently is worse than a short list: you cannot tell a five-task case
/// from the first five tasks of a twelve-task one. Elided items are counted and admitted.
#[test]
fn windowing_says_how_much_it_cut() {
    use jig_core::live::window;

    // Everything fits: no markers, no cuts.
    assert_eq!(window(3, 10, 0), (0..3, false, false));

    // Focus at the top: nothing above, so no row is wasted on a marker there.
    let (range, above, below) = window(12, 5, 0);
    assert_eq!(range.start, 0);
    assert!(!above);
    assert!(below, "eight are hidden below and it has to say so");

    // Focus in the middle: cut on both sides, and the focused row is still visible.
    let (range, above, below) = window(12, 5, 6);
    assert!(above && below);
    assert!(
        range.contains(&6),
        "the running item must survive: {range:?}"
    );

    // Focus at the end: nothing below.
    let (range, above, below) = window(12, 5, 11);
    assert!(above);
    assert!(!below);
    assert!(range.contains(&11));

    // The window plus its markers never exceeds the budget, which is what protects the erase.
    for focus in 0..12 {
        let (range, above, below) = window(12, 5, focus);
        assert!(
            range.len() + usize::from(above) + usize::from(below) <= 5,
            "focus {focus} overran: {range:?} {above} {below}"
        );
    }
}

/// The unit rows are windowed too. Emitting them in full and trimming the overrun at the end
/// silently loses the last combinations of a matrix taller than the terminal.
#[test]
fn too_many_units_for_the_terminal_are_windowed_not_dropped() {
    let mut units: Vec<_> = (0..12)
        .map(|i| {
            unit(
                &format!("[{i}]"),
                UnitStatus::Pending,
                &format!("combo-{i}"),
            )
        })
        .collect();
    units[9].status = UnitStatus::Running;

    let lines = compose_block(&units, Some("run  1/12 done"), 200, 8, &Style::plain());

    assert!(
        lines.len() <= 8,
        "must fit the budget: {} lines",
        lines.len()
    );
    assert!(
        lines.iter().any(|l| l.contains("combo-9")),
        "the running combination must be visible: {lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.contains("more above")),
        "and it must admit what it cut: {lines:?}"
    );
}

/// The focused item is always inside the window, at every budget and every position.
///
/// Found by Lars resizing mid-run: a seven-task combination in a small terminal showed two finished
/// tasks and hid the running one under `… 3 more`. The window was positioned first and then had
/// marker rows subtracted from it, which slid it off the thing it existed to keep visible.
#[test]
fn the_focused_item_is_never_windowed_out() {
    use jig_core::live::window;

    for len in 1..14usize {
        for budget in 1..14usize {
            for focus in 0..len {
                let (range, above, below) = window(len, budget, focus);
                assert!(
                    range.contains(&focus),
                    "len {len} budget {budget} focus {focus} lost it: {range:?}"
                );
                assert!(
                    range.len() + usize::from(above) + usize::from(below) <= budget.max(1),
                    "len {len} budget {budget} focus {focus} overran: {range:?}"
                );
            }
        }
    }
}

/// The live view's step detail is the only place a reader learns *why* a long assertion has not
/// matched. `waiting for StatefulSet/x` restates the step label; the mismatch does not.
#[test]
fn a_retrying_assertion_replaces_the_waiting_text_with_the_reason() {
    let mut u = unit("a", UnitStatus::Running, "install-trino");
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: "install-trino".to_string(),
            index: 0,
            label: "manifests trino-assert.yaml".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::AssertionPolling {
            task_id: "install-trino".to_string(),
            kind: "StatefulSet".to_string(),
            name: "trino-worker-default".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::AssertionRetrying {
            task_id: "install-trino".to_string(),
            detail: "StatefulSet/trino-worker-default: status.readyReplicas is 1, expected 2"
                .to_string(),
        },
    );

    let lines = compose_block(&[u], None, 200, 100, &Style::plain());
    let step = &lines[1];

    assert!(step.contains("readyReplicas is 1, expected 2"), "{step}");
    assert!(
        !step.contains("waiting for"),
        "the reason replaces the restatement rather than joining it: {step}"
    );
}

/// An apply held for its kind reads "applying" otherwise, and a typo in an `apiVersion` would sit
/// that way for thirty seconds.
#[test]
fn an_apply_waiting_for_its_kind_says_so_until_the_kind_is_served() {
    let mut u = unit("a", UnitStatus::Running, "install");
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: "install".to_string(),
            index: 0,
            label: "manifests widget.yaml".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::KindWaiting {
            task_id: "install".to_string(),
            api_version: "example.com/v1alpha1".to_string(),
            kind: "Widget".to_string(),
            limit: Duration::from_secs(30),
        },
    );

    let lines = compose_block(&[u.clone()], None, 200, 100, &Style::plain());
    assert!(
        lines[1].contains("waiting up to 30s for Widget to be served"),
        "{}",
        lines[1]
    );

    apply_step_event(
        &mut u,
        &Event::KindServed {
            task_id: "install".to_string(),
            api_version: "example.com/v1alpha1".to_string(),
            kind: "Widget".to_string(),
            elapsed: Duration::from_secs(4),
        },
    );
    let lines = compose_block(&[u], None, 200, 100, &Style::plain());
    assert!(!lines[1].contains("waiting"), "{}", lines[1]);
}

/// The block counts the rows it drew so the next redraw can erase exactly that many. A line that
/// silently occupies two rows makes the count wrong, so the erase leaves debris — and the ticker
/// repeats it several times a second.
///
/// `summarise_diff` is the realistic source: it returns one line per mismatched field, and that
/// string travels to a row's detail as-is.
#[test]
fn no_drawn_line_ever_occupies_more_than_one_row() {
    let units = vec![
        unit(
            "openshift=false",
            UnitStatus::Running,
            "install  StatefulSet/zk: 2 fields do not match:\n    status.readyReplicas is 1, \
             want 2\n    status.replicas is 1, want 2",
        ),
        // A value read off the cluster reaches a detail line too, and can move the cursor itself.
        unit(
            "openshift=true",
            UnitStatus::Running,
            "ConfigMap/generated: greeting is \x1b[?1049hgone",
        ),
    ];

    for width in [40usize, 80, 200] {
        let lines = compose_block(&units, None, width, 100, &Style::plain());
        for line in &lines {
            assert!(
                !line.contains('\n') && !line.contains('\r'),
                "a drawn line must be one row: {line:?}"
            );
            assert!(
                !line.contains('\x1b'),
                "a drawn line must not move the cursor itself: {line:?}"
            );
            assert!(
                line.chars().count() <= width,
                "width {width} exceeded: {line:?}"
            );
        }
    }
}

/// The task Ctrl+C stopped is finished, with the glyph an interrupted combination gets, and not
/// marked failed.
#[test]
fn a_cancelled_task_row_does_not_read_as_failed() {
    use jig_core::live::{apply_task_event, task_rows};

    let mut u = unit("[1/1]", UnitStatus::Running, "trino_version=481");
    u.steps = task_rows(&["install-minio".to_string()]);
    apply_task_event(
        &mut u,
        &Event::TaskStarted {
            task_id: "install-minio".to_string(),
        },
    );
    apply_task_event(
        &mut u,
        &Event::TaskCancelled {
            task_id: "install-minio".to_string(),
            reason: "cancelled while installing helm release 'minio'".to_string(),
        },
    );

    let lines = compose_block(&[u], None, 200, 100, &Style::plain());
    assert!(lines[1].contains("○ install-minio"), "{}", lines[1]);
}

/// The step Ctrl+C stopped takes the cancelled task's glyph, not the failed one.
#[test]
fn a_cancelled_step_row_does_not_read_as_failed() {
    let mut u = unit("a", UnitStatus::Running, "install-hdfs");
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: "install-hdfs".to_string(),
            index: 0,
            label: "manifests hdfs.yaml".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::StepFinished {
            task_id: "install-hdfs".to_string(),
            index: 0,
            outcome: jig_core::events::StepOutcome::Cancelled,
        },
    );

    let lines = compose_block(&[u], None, 200, 100, &Style::plain());
    assert!(lines[1].contains("○ manifests hdfs.yaml"), "{}", lines[1]);
}

/// Teardown follows at once and the row already says "cleaning up", so this is nothing a reader
/// acts on.
#[test]
fn an_empty_namespace_does_not_interrupt_the_live_view() {
    assert!(!jig_core::live::is_notable(&Event::NamespaceEmpty));
}

fn running_combination(tasks: &[&str]) -> UnitState {
    use jig_core::live::{apply_task_event, task_rows};

    let tasks: Vec<String> = tasks.iter().map(|t| (*t).to_string()).collect();
    let mut u = unit("zookeeper=3.9.5", UnitStatus::Running, "install-zk");
    u.steps = task_rows(&tasks);
    apply_task_event(
        &mut u,
        &Event::ScenarioStarted {
            name: "znode".to_string(),
            namespace: "jig-znode-1a2b3c4d".to_string(),
        },
    );
    u
}

#[test]
fn a_running_combination_names_its_namespace_above_its_tasks() {
    let u = running_combination(&["install-zk", "check-znode"]);

    let lines = compose_block(&[u], None, 80, 24, &Style::plain());

    assert_eq!(lines[1], "    ns jig-znode-1a2b3c4d", "{lines:?}");
    assert!(lines[2].contains("install-zk"), "{lines:?}");
    assert!(lines[3].contains("check-znode"), "{lines:?}");
}

#[test]
fn the_namespace_stays_on_screen_while_the_combination_cleans_up() {
    use jig_core::live::apply_task_event;

    let mut u = running_combination(&["install-zk"]);
    apply_task_event(&mut u, &Event::CleanupStarted);

    let lines = compose_block(&[u], None, 80, 24, &Style::plain());

    assert_eq!(
        lines,
        [
            "▶ [1/4] zookeeper=3.9.5 install-zk 12s",
            "    ns jig-znode-1a2b3c4d"
        ],
        "a stuck teardown is when the namespace is most wanted"
    );
}

#[test]
fn the_namespace_displaces_a_pending_combination_and_not_the_running_task() {
    let mut running = running_combination(&["install-zk", "check-znode"]);
    running.steps[0].status = UnitStatus::Running;
    let mut units = vec![running];
    units.extend((0..10).map(|_| unit("zookeeper=3.9.6", UnitStatus::Pending, "")));
    assert_eq!(pane_rows(&units, 6, 1), 1, "the premise of this test");

    let lines = compose_block(&units, Some("znode"), 80, 6, &Style::plain());

    assert_eq!(lines[2], "    ns jig-znode-1a2b3c4d", "{lines:?}");
    assert!(lines[3].contains("▶ install-zk"), "{lines:?}");
    assert!(lines.len() <= 6, "{lines:?}");
}

#[test]
fn a_finished_combination_drops_its_namespace() {
    let mut u = running_combination(&["install-zk"]);
    u.status = UnitStatus::Passed;

    let lines = compose_block(&[u], None, 80, 24, &Style::plain());

    assert_eq!(lines.len(), 1, "{lines:?}");
}

#[test]
fn many_running_combinations_drop_their_namespaces_before_their_rows() {
    // 80x24 at --parallel 12: the CLI passes a budget of two rows less than the terminal.
    let mut units: Vec<UnitState> = (0..12)
        .map(|_| running_combination(&["install-zk", "check-znode"]))
        .collect();
    units.extend((0..18).map(|_| unit("zookeeper=3.9.6", UnitStatus::Pending, "")));

    let lines = compose_block(&units, Some("znode"), 80, 22, &Style::plain());

    let rows = lines.iter().filter(|line| line.starts_with("▶ ")).count();
    assert!(rows >= 8, "{lines:?}");
    assert!(
        !lines.iter().any(|line| line.contains("ns jig-")),
        "{lines:?}"
    );
}

#[test]
fn the_summary_label_yields_before_the_counts_do() {
    use jig_core::live::{Phase, summary_label, summary_line};

    let line_at = |width: usize| {
        let counts = summary_line(
            "",
            Some(Phase::CleaningUp),
            7,
            7,
            1,
            0,
            false,
            Duration::from_secs(65),
        );
        let label = summary_label(
            "hdfs-kerberos-ha",
            Some("jig-hdfs-kerberos-ha-1a2b3c4d"),
            width - counts.chars().count(),
        );
        summary_line(
            &label,
            Some(Phase::CleaningUp),
            7,
            7,
            1,
            0,
            false,
            Duration::from_secs(65),
        )
    };

    let wide = line_at(80);
    assert!(
        wide.starts_with("ns jig-hdfs-kerberos-ha-1a2b3c4d  cleaning up"),
        "{wide:?}"
    );

    // A namespace cut short cannot be pasted, so the case takes its place.
    let narrow = line_at(60);
    assert!(
        narrow.starts_with("hdfs-kerberos-ha  cleaning up"),
        "{narrow:?}"
    );
    assert!(narrow.ends_with("1m 05s"), "{narrow:?}");
    assert!(narrow.chars().count() <= 60, "{narrow:?}");

    let tiny = line_at(48);
    assert!(tiny.ends_with("1m 05s"), "{tiny:?}");
    assert!(tiny.chars().count() <= 48, "{tiny:?}");
}

/// Where the dump went is in the failure report. What it could not save is said nowhere else.
#[test]
fn a_state_dump_is_notable_only_when_something_was_not_saved() {
    assert!(!jig_core::live::is_notable(&Event::StateDumped {
        path: Some("dump/jig-c-1".to_string()),
        elapsed: Duration::from_secs(2),
        problems: vec![],
    }));
    assert!(jig_core::live::is_notable(&Event::StateDumped {
        path: Some("dump/jig-c-1".to_string()),
        elapsed: Duration::from_mins(1),
        problems: vec!["stopped after 60s".to_string()],
    }));
}

/// A single combination's record lists its tasks right above the failure report, so the report
/// printed after it leaves its own list out and each task appears once.
#[test]
fn a_single_combinations_record_and_failure_report_name_each_task_once() {
    use std::path::Path;

    use jig_core::report::RunReport;

    let mut report = RunReport::new("broken", Path::new("tests"), false);
    report.plan(0, Vec::new());
    for event in [
        Event::TaskStarted {
            task_id: "setup".to_string(),
        },
        Event::TaskCompleted {
            task_id: "setup".to_string(),
        },
        Event::TaskStarted {
            task_id: "broken".to_string(),
        },
        Event::TaskFailed {
            task_id: "broken".to_string(),
            error: "StatefulSet/never-created not found".to_string(),
        },
        Event::TaskSkipped {
            task_id: "never-runs".to_string(),
            reason: "dependency 'broken' failed".to_string(),
        },
    ] {
        report.observe(0, &event);
    }
    report.finish(0, false, Duration::from_secs(15));

    let units = vec![
        unit("setup", UnitStatus::Passed, ""),
        unit("broken", UnitStatus::Failed, ""),
        unit(
            "never-runs",
            UnitStatus::Skipped,
            "skipped: dependency 'broken' failed",
        ),
    ];
    let screen = format!(
        "{}\n{}",
        compose_record(&units, None, 120, &Style::plain()).join("\n"),
        report.render(&Style::plain(), false, false)
    );

    for once in [
        "setup",
        "never-runs",
        "dependency 'broken' failed",
        "not found",
    ] {
        assert_eq!(screen.matches(once).count(), 1, "{once:?} in:\n{screen}");
    }
}

/// A task skipped because its dependency failed is finished, but it did not pass.
#[test]
fn the_summary_line_counts_skipped_units_apart_from_the_rest() {
    use jig_core::live::summary_line;

    let line = summary_line("broken", None, 4, 4, 1, 2, false, Duration::from_secs(15));
    assert_eq!(line, "broken  4/4 done, 1 failed, 2 skipped  15s");
}

/// A combination failed by teardown alone has every task row passed, so without this the record
/// reads `1/1 done` above a FAILED report.
#[test]
fn the_summary_line_says_when_teardown_failed_a_run_whose_tasks_passed() {
    use jig_core::live::summary_line;

    let line = summary_line("held", None, 1, 1, 0, 0, true, Duration::from_secs(15));
    assert_eq!(line, "held  1/1 done, teardown failed  15s");
}

/// A refused request is the step passing, so its row says so where a duration would be.
#[test]
fn a_rejected_step_says_what_it_expects_and_then_rejected() {
    let mut u = unit("a", UnitStatus::Running, "refuse");
    let task = "refuse".to_string();
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: task.clone(),
            index: 0,
            label: "manifests internal-topic.yaml".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::RejectionExpected {
            task_id: task.clone(),
            request: "apply internal-topic.yaml".to_string(),
            expected: jig_core::config::Refusal::Text("internal to Kafka".to_string()),
        },
    );
    let lines = compose_block(&[u.clone()], None, 200, 100, &Style::plain());
    assert!(
        lines[1].contains("expecting a rejection with \"internal to Kafka\""),
        "{}",
        lines[1]
    );

    apply_step_event(
        &mut u,
        &Event::RejectionAnswered {
            task_id: task.clone(),
            object: Some("KafkaTopic/__consumer_offsets".to_string()),
            outcome: jig_core::events::RejectionOutcome::Rejected,
            message: Some("internal to Kafka".to_string()),
        },
    );
    apply_step_event(
        &mut u,
        &Event::StepFinished {
            task_id: task,
            index: 0,
            outcome: jig_core::events::StepOutcome::Passed,
        },
    );
    let lines = compose_block(&[u], None, 200, 100, &Style::plain());
    assert!(
        lines[1].ends_with("manifests internal-topic.yaml  rejected"),
        "{}",
        lines[1]
    );
}

/// A task reading a value another task bound says where it came from on its row, before its first
/// step starts.
#[test]
fn a_carried_value_names_its_task_on_the_row() {
    use jig_core::live::{apply_task_event, task_rows};

    let mut u = unit("[1/1]", UnitStatus::Running, "");
    u.steps = task_rows(&["verify".to_string()]);
    apply_task_event(
        &mut u,
        &Event::TaskStarted {
            task_id: "verify".to_string(),
        },
    );
    apply_task_event(
        &mut u,
        &Event::ValueCarried {
            task_id: "verify".to_string(),
            name: "queued".to_string(),
            value: Some("1342".to_string()),
            from_task: "queue".to_string(),
        },
    );

    assert_eq!(u.steps[0].detail, "read queued from queue");
}

/// A `run:` request's answer is what its step is doing until the step finishes.
#[test]
fn an_http_answer_is_the_running_steps_detail() {
    let mut u = unit("a", UnitStatus::Running, "login");
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: "login".to_string(),
            index: 0,
            label: "run GET /health".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::HttpAnswered {
            task_id: "login".to_string(),
            control: true,
            method: "GET".to_string(),
            url: "http://svc/health".to_string(),
            answer: jig_core::events::HttpAnswer::NoAnswer {
                failure: Some("timed out".to_string()),
                raw: "curl: (28) Operation timed out".to_string(),
            },
        },
    );
    let lines = compose_block(&[u], None, 200, 100, &Style::plain());
    assert!(lines[1].contains("control: timed out"), "{lines:?}");
}

/// A `log:` read is what its step is doing until the step finishes.
#[test]
fn a_log_read_is_the_running_steps_detail() {
    let mut u = unit("a", UnitStatus::Running, "logs");
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: "logs".to_string(),
            index: 0,
            label: "check log opa-0".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::LogRead {
            task_id: "logs".to_string(),
            pod: "opa-0".to_string(),
            container: "opa".to_string(),
            lines: 12,
            cut: false,
        },
    );
    let lines = compose_block(&[u], None, 200, 100, &Style::plain());
    assert!(lines[1].contains("read opa-0/opa: 12 lines"), "{lines:?}");
}

/// No step row shows a start at the end of the task, so the pane line is the only place it shows.
#[test]
fn an_operator_started_at_the_end_of_the_task_is_logged_and_one_started_by_a_step_is_not() {
    let started = |restored_after: Option<&str>| Event::OperatorStarted {
        task_id: "scale".to_string(),
        operator: "commons-operator".to_string(),
        namespace: "stackable-operators".to_string(),
        deployment: "commons-operator-deployment".to_string(),
        replicas: 1,
        restored_after: restored_after.map(str::to_string),
        changed: None,
        waited: true,
    };

    assert!(jig_core::live::is_notable(&started(Some("failed"))));
    assert!(!jig_core::live::is_notable(&started(None)));
    assert!(
        jig_core::live::outlives_interrupt(&started(Some("cancelled"))),
        "an interrupted run still says the operator runs again"
    );
    assert!(!jig_core::live::outlives_interrupt(&started(None)));
}

/// A command's control is what its step is doing until the command runs.
#[test]
fn a_control_is_the_running_steps_detail() {
    let mut u = unit("a", UnitStatus::Running, "plaintext");
    apply_step_event(
        &mut u,
        &Event::StepStarted {
            task_id: "plaintext".to_string(),
            index: 0,
            label: "run zkcli.sh plain".to_string(),
        },
    );
    apply_step_event(
        &mut u,
        &Event::ControlRan {
            task_id: "plaintext".to_string(),
            command: "zkcli.sh 'tls' (in zk-0)".to_string(),
            account: Some("tenant/owner".to_string()),
            exit_code: 1,
            stdout: String::new(),
            stderr: "Connection refused".to_string(),
        },
    );
    let lines = compose_block(&[u], None, 200, 100, &Style::plain());
    assert!(
        lines[1].contains("control as tenant/owner: exited 1"),
        "{lines:?}"
    );
}
