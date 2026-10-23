use jig_core::{
    events::{Event, MatrixEvent},
    output::MatrixFormatter,
};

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

/// A case with no dimensions still runs as a combination under `--all`, and every line that names
/// one ends in its label: left empty, `[1/1] FAILED (15.1s): ` reads as a value that failed to
/// render.
#[test]
fn a_combination_without_dimensions_is_named_as_such() {
    let mut formatter = MatrixFormatter::new();
    let planned = formatter.format(&MatrixEvent::Planned {
        total: 1,
        combinations: vec![Vec::new()],
        parallel: 1,
    });
    let started = formatter.format(&MatrixEvent::CombinationStarted { index: 0 });
    let finished = formatter.format(&MatrixEvent::CombinationFinished {
        index: 0,
        passed: false,
        elapsed: Duration::from_secs(15),
    });
    let summary = formatter.failure_summary();

    assert!(planned.ends_with("[1/1] (no dimensions)"), "{planned}");
    assert_eq!(started, "[1/1] started: (no dimensions)");
    assert!(finished.ends_with(": (no dimensions)"), "{finished}");
    assert!(summary.contains("[1/1] (no dimensions)\n"), "{summary}");
}

use std::time::Duration;

use jig_core::output::EventFormatter;

fn format_event(event: &Event) -> String {
    EventFormatter::new().format(event)
}

#[test]
fn format_scenario_started() {
    let event = Event::ScenarioStarted {
        name: "smoke".to_string(),
        namespace: "jig-smoke-abc".to_string(),
    };
    let output = format_event(&event);
    assert!(output.contains("smoke"));
    assert!(output.contains("jig-smoke-abc"));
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
        cancelled: false,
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

#[test]
fn a_cleanup_warning_names_what_may_be_left_behind() {
    let event = Event::CleanupWarning {
        message: "uninstalling helm release minio failed: context deadline exceeded".to_string(),
    };
    let output = format_event(&event);
    assert!(output.contains("warning"), "{output}");
    assert!(output.contains("helm release minio"), "{output}");
}

#[test]
fn an_apply_waiting_for_its_kind_names_the_kind_and_how_long_it_waits() {
    let output = format_event(&Event::KindWaiting {
        task_id: "install".to_string(),
        api_version: "example.com/v1alpha1".to_string(),
        kind: "Widget".to_string(),
        limit: Duration::from_secs(30),
    });
    assert!(
        output.contains("waiting up to 30s for the cluster to serve Widget (example.com/v1alpha1)"),
        "{output}"
    );

    let output = format_event(&Event::KindServed {
        task_id: "install".to_string(),
        api_version: "example.com/v1alpha1".to_string(),
        kind: "Widget".to_string(),
        elapsed: Duration::from_millis(4200),
    });
    assert!(output.contains("Widget served after 4.2s"), "{output}");
}

#[test]
fn a_retrying_assertion_says_what_is_wrong_without_calling_it_a_failure() {
    // Nothing has failed while this prints — the assertion may still come true. So it carries the
    // diagnosis but not the vocabulary of a failure, and it indents under the `assert` line above.
    let event = Event::AssertionRetrying {
        task_id: "install-trino".to_string(),
        detail: "StatefulSet/doomed: status.readyReplicas is <missing>, expected 1".to_string(),
    };
    let output = format_event(&event);
    assert!(output.contains("not yet:"), "{output}");
    assert!(
        output.contains("status.readyReplicas is <missing>"),
        "{output}"
    );
    assert!(
        !output.contains("FAILED"),
        "nothing has failed yet: {output}"
    );
}

/// Two independent tasks can both fail in one combination, and the summary has to name both.
///
/// The reasons were kept in a `HashMap<usize, String>` and each `TaskFailed` overwrote the entry, so
/// the last failure won and the earlier one was absent — which reads as "that task was fine".
#[test]
fn the_summary_names_every_failed_task_in_a_combination() {
    let mut formatter = MatrixFormatter::with_style(jig_core::style::Style::plain());
    formatter.format(&MatrixEvent::Planned {
        total: 1,
        combinations: vec![vec![("use_tls".to_string(), "true".to_string())]],
        parallel: 1,
    });

    for task in ["check-config", "check-pod"] {
        formatter.format(&MatrixEvent::Scenario {
            index: 0,
            event: Event::TaskFailed {
                task_id: task.to_string(),
                error: format!("{task} did not converge"),
            },
        });
    }
    formatter.format(&MatrixEvent::CombinationFinished {
        index: 0,
        passed: false,
        elapsed: std::time::Duration::from_secs(1),
    });

    let summary = formatter.failure_summary();
    for task in ["check-config", "check-pod"] {
        assert!(
            summary.contains(task),
            "the summary must name every failed task, {task} is missing:\n{summary}"
        );
    }
}

/// A summary line must not end in a colon, because the list it promises is not printed here.
///
/// `summarise_diff` writes `Pod/x: 4 fields do not match:` and puts the fields on the lines below.
/// The summary keeps one line per task, so it kept the promise and dropped the list.
#[test]
fn a_summary_line_does_not_promise_a_list_it_dropped() {
    let mut formatter = MatrixFormatter::with_style(jig_core::style::Style::plain());
    formatter.format(&MatrixEvent::Planned {
        total: 1,
        combinations: vec![vec![("use_tls".to_string(), "true".to_string())]],
        parallel: 1,
    });
    formatter.format(&MatrixEvent::Scenario {
        index: 0,
        event: Event::TaskFailed {
            task_id: "check-pod".to_string(),
            error: "Pod/worker: 4 fields do not match:\n    status.phase is Pending, expected \
                    Running\n    spec.replicas is 1, expected 3"
                .to_string(),
        },
    });
    formatter.format(&MatrixEvent::CombinationFinished {
        index: 0,
        passed: false,
        elapsed: std::time::Duration::from_secs(1),
    });

    let summary = formatter.failure_summary();
    let reason = summary
        .lines()
        .find(|line| line.contains("check-pod"))
        .expect("the summary must carry the failed task's line");

    assert!(
        reason.contains("4 fields do not match"),
        "the count is the informative part: {reason:?}"
    );
    assert!(
        !reason.trim_end().ends_with(':'),
        "a line ending in a colon promises the fields, which are not printed here: {reason:?}"
    );
}

/// An interrupt stops a task and a scenario without either failing, and a `FAILED` here would
/// send the reader looking for a broken product.
#[test]
fn a_cancelled_task_and_scenario_do_not_read_as_failed() {
    let task = format_event(&Event::TaskCancelled {
        task_id: "install-minio".to_string(),
        reason: "cancelled while installing helm release 'minio'".to_string(),
    });
    assert!(task.contains("Cancelled"), "{task}");
    assert!(!task.contains("FAILED"), "{task}");

    let scenario = format_event(&Event::ScenarioCompleted {
        passed: false,
        cancelled: true,
        elapsed: Duration::from_secs(4),
    });
    assert!(scenario.contains("CANCELLED"), "{scenario}");
    assert!(!scenario.contains("FAILED"), "{scenario}");
}

#[test]
fn an_empty_namespace_says_why_it_is_not_kept() {
    let output = format_event(&Event::NamespaceEmpty);
    assert!(output.contains("not kept"), "{output}");
}

#[test]
fn a_stopped_run_says_why_under_the_combination_that_stopped_it() {
    let mut formatter = MatrixFormatter::with_style(jig_core::style::Style::plain());
    formatter.format(&MatrixEvent::Planned {
        total: 2,
        combinations: vec![
            vec![("v".to_string(), "a".to_string())],
            vec![("v".to_string(), "b".to_string())],
        ],
        parallel: 1,
    });

    let line = formatter.format(&MatrixEvent::Stopped {
        index: 0,
        reason: "helm release 'minio' could not connect: connection refused".to_string(),
    });

    assert_eq!(
        line,
        "[1/2] STOPPED: helm release 'minio' could not connect: connection refused; no further \
         combination starts"
    );
}

#[test]
fn a_state_dump_says_where_it_went_and_what_it_could_not_save() {
    let output = format_event(&Event::StateDumped {
        path: Some("dump/jig-c-1".to_string()),
        elapsed: Duration::from_secs_f64(2.4),
        problems: vec![
            "failed to read the log of p/main: container is waiting to start".to_string(),
        ],
    });
    assert!(output.contains("dump/jig-c-1 (2.4s)"), "{output}");
    assert!(
        output.contains("not saved: failed to read the log of p/main"),
        "{output}"
    );
}

#[test]
fn a_delete_names_what_it_took_and_how_long_each_has_to_come_back() {
    let output = format_event(&Event::Deleted {
        task_id: "sweep".to_string(),
        kind: "ConfigMap".to_string(),
        names: vec!["a".to_string(), "b".to_string()],
        window: Some(Duration::from_secs(30)),
    });
    assert!(
        output.contains("ConfigMap/a, ConfigMap/b, each has 30s to come back"),
        "{output}"
    );

    let output = format_event(&Event::Deleted {
        task_id: "sweep".to_string(),
        kind: "ConfigMap".to_string(),
        names: vec!["a".to_string()],
        window: None,
    });
    assert!(output.ends_with("ConfigMap/a"), "{output}");

    let output = format_event(&Event::Recreated {
        task_id: "sweep".to_string(),
        kind: "ConfigMap".to_string(),
        name: "a".to_string(),
        elapsed: Duration::from_millis(1200),
    });
    assert!(
        output.contains("ConfigMap/a recreated after 1.2s"),
        "{output}"
    );
}
