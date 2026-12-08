use jig_core::{
    events::{Event, MatrixEvent, RejectionOutcome},
    output::MatrixFormatter,
};

#[test]
fn every_line_of_a_multi_line_event_carries_its_combination_tag() {
    let mut formatter = MatrixFormatter::with_style(jig_core::style::Style::plain());
    formatter.format(&MatrixEvent::Planned {
        total: 4,
        combinations: vec![
            vec![("tls".to_string(), "true".to_string())],
            vec![("tls".to_string(), "false".to_string())],
            vec![("x".to_string(), "1".to_string())],
            vec![("x".to_string(), "2".to_string())],
        ],
        attempts: vec![1; 4],
        repeat: 1,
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
    let mut formatter = MatrixFormatter::with_style(jig_core::style::Style::plain());
    let planned = formatter.format(&MatrixEvent::Planned {
        total: 1,
        combinations: vec![Vec::new()],
        attempts: vec![1; 1],
        repeat: 1,
        parallel: 1,
    });
    let started = formatter.format(&MatrixEvent::CombinationStarted { index: 0 });
    let finished = formatter.format(&MatrixEvent::CombinationFinished {
        index: 0,
        passed: false,
        elapsed: Duration::from_secs(15),
    });

    assert!(planned.ends_with("[1/1] (no dimensions)"), "{planned}");
    assert_eq!(started, "[1/1] started: (no dimensions)");
    assert!(finished.ends_with(": (no dimensions)"), "{finished}");
}

use std::time::Duration;

use jig_core::output::EventFormatter;

fn format_event(event: &Event) -> String {
    EventFormatter::with_style(jig_core::style::Style::plain()).format(event)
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
fn each_of_the_case_s_namespaces_gets_a_line_naming_it() {
    let output = format_event(&Event::NamespaceCreated {
        name: "tenant".to_string(),
        namespace: "jig-smoke-abc-tenant".to_string(),
    });
    assert!(
        output.ends_with("namespace tenant: jig-smoke-abc-tenant"),
        "{output}"
    );
}

#[test]
fn a_step_run_as_a_service_account_says_which() {
    let output = format_event(&Event::ActingAs {
        task_id: "intrude".to_string(),
        index: 1,
        account: "tenant/intruder".to_string(),
        namespace: "jig-smoke-abc-tenant".to_string(),
    });
    assert!(
        output.ends_with("tenant/intruder (ServiceAccount in jig-smoke-abc-tenant)"),
        "{output}"
    );
    assert!(output.contains("[intrude]"), "{output}");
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
        known_defect: None,
    };
    let output = format_event(&event);
    assert!(output.contains("PASSED"));
    assert!(output.contains("12.5s"));
}

#[test]
fn cleanup_reports_how_long_it_took() {
    // On zk-smoke this is 15.3s of a 37.6s wall clock, and the scenario line deliberately does not
    // include it. Without a number here that time is missing from the output.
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

/// This line is all a CI log gets of a namespace that will not go, so it names the objects.
#[test]
fn a_namespace_that_will_not_go_is_reported_with_what_is_left_in_it() {
    use jig_core::reactor::{NamespaceCondition, Remaining, RemainingObject};

    let output = format_event(&Event::CleanupFailed {
        error: "namespace jig-znode-1 is still terminating: NamespaceFinalizersRemaining: …"
            .to_string(),
        terminating: Some(vec![NamespaceCondition {
            condition: "NamespaceFinalizersRemaining".to_string(),
            message: "…".to_string(),
        }]),
        remaining: Some(Remaining {
            objects: vec![RemainingObject {
                kind: "KafkaTopic".to_string(),
                name: "orders".to_string(),
                finalizers: vec!["kafka.stackable.tech/topic".to_string()],
                deletion_timestamp: Some("2026-11-24T10:00:00Z".to_string()),
            }],
            total: 1,
            problems: vec![],
        }),
        namespace_gone: false,
    });
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 2, "{output}");
    assert!(lines[0].contains("Cleanup FAILED"), "{output}");
    assert_eq!(
        lines[1],
        "  still in it  KafkaTopic/orders  finalizers: kafka.stackable.tech/topic"
    );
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
    // Nothing has failed while this prints: the assertion may still come true. So it carries the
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
        known_defect: None,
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
        attempts: vec![1; 2],
        repeat: 1,
        parallel: 1,
    });

    let line = formatter.format(&MatrixEvent::Stopped {
        index: 0,
        reason: "helm release 'minio' could not connect: connection refused".to_string(),
    });

    assert_eq!(
        line,
        "[1/2] STOPPED: helm release 'minio' could not connect: connection refused. No further \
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

/// The plain stream for one failed `check:`: the step's line, then the task's.
fn failed_check_lines(error: &str) -> String {
    let formatter = jig_core::output::EventFormatter::with_style(jig_core::style::Style::plain());
    [
        Event::CheckFailed {
            task_id: "check".to_string(),
            command: "./check.sh\n--verbose\n".to_string(),
            error: error.to_string(),
            elapsed: std::time::Duration::from_secs(5),
            stdout: "querying\n".to_string(),
            stderr: "AssertionError: no events\n".to_string(),
        },
        Event::TaskFailed {
            task_id: "check".to_string(),
            error: error.to_string(),
        },
    ]
    .iter()
    .map(|event| formatter.format(event))
    .collect::<Vec<_>>()
    .join("\n")
}

#[test]
fn a_failed_check_prints_its_reason_and_its_output_once() {
    let error = "exited with code 1: AssertionError: no events\n\npods that are not ready:\n  \
                 Pod/opa-0 ImagePullBackOff";
    let rendered = failed_check_lines(error);

    for once in [
        "exited with code 1",
        "out | querying",
        "err | AssertionError: no events",
        "pods that are not ready",
        "Pod/opa-0 ImagePullBackOff",
        "./check.sh",
    ] {
        assert_eq!(
            rendered.matches(once).count(),
            1,
            "{once:?} in:\n{rendered}"
        );
    }
}

/// Text at column 0 inside an indented failure reads as output that escaped its block.
#[test]
fn a_failed_check_prints_nothing_at_column_0_but_its_event_lines() {
    let error =
        "exited with code 1: AssertionError\n\npods that are not ready:\n  Pod/opa-0 Pending";
    let rendered = failed_check_lines(error);

    for line in rendered.lines() {
        assert!(
            line.starts_with('[') || line.starts_with(' '),
            "{line:?} in:\n{rendered}"
        );
    }
}

#[test]
fn a_multi_line_command_is_shown_by_its_first_line() {
    let formatter = jig_core::output::EventFormatter::with_style(jig_core::style::Style::plain());
    let command = "echo connecting\necho waiting >&2\nsleep 600\n";

    for event in [
        Event::CheckStarted {
            task_id: "check".to_string(),
            command: command.to_string(),
        },
        Event::RunStarted {
            task_id: "check".to_string(),
            command: command.to_string(),
        },
    ] {
        let rendered = formatter.format(&event);
        assert_eq!(rendered.lines().count(), 1, "{rendered}");
        assert!(rendered.ends_with("echo connecting …"), "{rendered}");
    }
}

#[test]
fn a_one_line_command_with_a_trailing_newline_has_no_ellipsis() {
    assert_eq!(
        jig_core::output::command_headline("kubectl get pods\n"),
        "kubectl get pods"
    );
}

/// Two attempts of one combination have the same dimensions, so without the attempt their start
/// and finish lines read as a duplicate.
#[test]
fn a_repeated_combination_names_its_attempt() {
    let mut formatter = MatrixFormatter::with_style(jig_core::style::Style::plain());
    let planned = formatter.format(&MatrixEvent::Planned {
        total: 2,
        combinations: vec![
            vec![("v".to_string(), "a".to_string())],
            vec![("v".to_string(), "a".to_string())],
        ],
        attempts: vec![1, 2],
        repeat: 2,
        parallel: 2,
    });
    let started = formatter.format(&MatrixEvent::CombinationStarted { index: 1 });

    assert!(
        planned.starts_with("Running 1 combination 2 times each, 2 attempts (parallel: 2)"),
        "{planned}"
    );
    assert_eq!(started, "[2/2] started: v=a, attempt 2/2");
}

#[test]
fn a_rejected_step_says_what_it_expects_and_how_the_api_server_answered() {
    let output = format_event(&Event::RejectionExpected {
        task_id: "refuse".to_string(),
        request: "apply internal-topic.yaml".to_string(),
        expected: jig_core::config::Refusal::Text("internal to Kafka".to_string()),
    });
    assert!(
        output.ends_with(
            "[refuse] apply  internal-topic.yaml, expecting a rejection with \"internal to Kafka\""
        ),
        "{output}"
    );

    let answered = |outcome, message: Option<&str>| {
        format_event(&Event::RejectionAnswered {
            task_id: "refuse".to_string(),
            object: Some("KafkaTopic/__consumer_offsets".to_string()),
            outcome,
            message: message.map(str::to_string),
        })
    };
    let output = answered(RejectionOutcome::Rejected, Some("is internal to Kafka"));
    assert!(
        output.ends_with("rejected as expected: is internal to Kafka"),
        "{output}"
    );
    let output = answered(RejectionOutcome::Accepted, None);
    assert!(
        output.ends_with("accepted: KafkaTopic/__consumer_offsets, where a rejection was expected"),
        "{output}"
    );
    let output = answered(
        RejectionOutcome::RejectedOtherwise,
        Some("connection refused"),
    );
    assert!(
        output.ends_with("rejected, with other text: connection refused"),
        "{output}"
    );
}

/// The `Running:` or `check:` line above already names the command, so the expectation goes under
/// it rather than repeating it.
#[test]
fn a_rejected_command_says_what_it_expects_under_its_own_line() {
    let output = format_event(&Event::RejectionExpected {
        task_id: "refuse".to_string(),
        request: "check ./as_user.sh alice -ls /bob".to_string(),
        expected: jig_core::config::Refusal::Text("OPA denied the request".to_string()),
    });
    assert!(
        output.ends_with("[refuse]   expecting a rejection with \"OPA denied the request\""),
        "{output}"
    );

    let output = format_event(&Event::RejectionAnswered {
        task_id: "refuse".to_string(),
        object: None,
        outcome: RejectionOutcome::Accepted,
        message: None,
    });
    assert!(
        output.ends_with("accepted: exited 0, where a rejection was expected"),
        "{output}"
    );
}

/// A multi-line value is its first line and a mark that there is more, as a command is, and a
/// secret is never printed.
#[test]
fn a_bound_value_is_printed_on_one_line_and_a_secret_not_at_all() {
    let bound = |value: Option<&str>| {
        format_event(&Event::ValueBound {
            task_id: "queue".to_string(),
            name: "queued".to_string(),
            value: value.map(str::to_string),
        })
    };
    assert!(bound(Some("1342")).ends_with("[queue] bound  queued = 1342"));
    assert!(bound(Some("a\nb")).ends_with("[queue] bound  queued = a…"));
    assert!(bound(None).ends_with("[queue] bound  queued (secret)"));
}

#[test]
fn a_carried_value_names_the_task_that_bound_it() {
    let output = format_event(&Event::ValueCarried {
        task_id: "verify".to_string(),
        name: "queued".to_string(),
        value: Some("1342".to_string()),
        from_task: "queue".to_string(),
    });
    assert!(
        output.ends_with("[verify] read   queued = 1342 from task queue"),
        "{output}"
    );
}

/// What the operators run is the first question about anything that fails after them.
#[test]
fn operators_ready_names_each_operator_and_its_version() {
    let mut formatter = MatrixFormatter::with_style(jig_core::style::Style::plain());
    formatter.format(&MatrixEvent::Planned {
        total: 1,
        combinations: vec![Vec::new()],
        attempts: vec![1],
        repeat: 1,
        parallel: 1,
    });

    let rendered = formatter.format(&MatrixEvent::Scenario {
        index: 0,
        event: Event::OperatorsReady {
            task_id: "install-operators".to_string(),
            release: "26.7".to_string(),
            versions: [
                ("secret".to_string(), "26.7.0".to_string()),
                ("zookeeper".to_string(), "26.7.0".to_string()),
            ]
            .into(),
            elapsed: std::time::Duration::from_secs(42),
        },
    });

    assert!(
        rendered.contains(
            "[install-operators] operators: release 26.7 running (42.0s): secret 26.7.0, \
             zookeeper 26.7.0"
        ),
        "{rendered}"
    );
}

/// Under the `Running:` or `check:` line that named the request: the status, or jig's name for the
/// failure with curl's own words beside it.
#[test]
fn an_http_answer_is_printed_under_its_request() {
    let answered = |control: bool, answer: jig_core::events::HttpAnswer| {
        format_event(&Event::HttpAnswered {
            task_id: "login".to_string(),
            control,
            method: "GET".to_string(),
            url: "https://svc/health".to_string(),
            answer,
        })
    };
    let output = answered(
        true,
        jig_core::events::HttpAnswer::Status {
            code: 200,
            body: "true".to_string(),
        },
    );
    assert!(
        output.ends_with("[login]   control: answered HTTP 200"),
        "{output}"
    );
    let output = answered(
        false,
        jig_core::events::HttpAnswer::NoAnswer {
            failure: Some("connection refused".to_string()),
            raw: "curl: (7) Failed to connect".to_string(),
        },
    );
    assert!(
        output.ends_with("[login]   no answer: connection refused (curl: (7) Failed to connect)"),
        "{output}"
    );
}

/// Under the `Running:` or `check:` line that named the pods: one line per container read.
#[test]
fn a_log_read_is_printed_under_its_step() {
    let read = |cut: bool| {
        format_event(&Event::LogRead {
            task_id: "logs".to_string(),
            pod: "opa-0".to_string(),
            container: "opa".to_string(),
            lines: 212,
            cut,
        })
    };
    let output = read(false);
    assert!(
        output.ends_with("[logs]   read opa-0/opa: 212 lines"),
        "{output}"
    );
    let output = read(true);
    assert!(
        output.ends_with("read opa-0/opa: 212 lines, cut at 16 MiB"),
        "{output}"
    );
}

/// The reader of a red run needs to see which Deployment was stopped, from what count, and that it
/// ran again after the failure.
#[test]
fn an_operator_stop_and_its_restore_name_the_deployment_and_the_count() {
    let mut formatter = MatrixFormatter::with_style(jig_core::style::Style::plain());
    formatter.format(&MatrixEvent::Planned {
        total: 1,
        combinations: vec![Vec::new()],
        attempts: vec![1],
        repeat: 1,
        parallel: 1,
    });
    let format = |formatter: &mut MatrixFormatter, event| {
        formatter.format(&MatrixEvent::Scenario { index: 0, event })
    };

    let stopped = format(
        &mut formatter,
        Event::OperatorStopped {
            task_id: "scale".to_string(),
            operator: "commons-operator".to_string(),
            namespace: "stackable-operators".to_string(),
            deployment: "commons-operator-deployment".to_string(),
            replicas: 1,
        },
    );
    let restored = format(
        &mut formatter,
        Event::OperatorStarted {
            task_id: "scale".to_string(),
            operator: "commons-operator".to_string(),
            namespace: "stackable-operators".to_string(),
            deployment: "commons-operator-deployment".to_string(),
            replicas: 1,
            restored_after: Some("failed".to_string()),
            changed: None,
            waited: false,
        },
    );

    assert!(
        stopped.contains(
            "[scale] operator: stopped commons-operator \
             (stackable-operators/commons-operator-deployment, 1 → 0 replicas)"
        ),
        "{stopped}"
    );
    assert!(
        restored.contains(
            "[scale] operator: restored commons-operator \
             (stackable-operators/commons-operator-deployment, 1 replica) after the task failed, \
             without waiting for it to be available"
        ),
        "{restored}"
    );
}

/// Under the `Running:` or `check:` line that named the refused command, with who it ran as.
#[test]
fn a_control_is_printed_under_its_command() {
    let output = format_event(&Event::ControlRan {
        task_id: "plaintext".to_string(),
        command: "zkcli.sh 'tls' (in zk-0)".to_string(),
        account: Some("tenant/owner".to_string()),
        exit_code: 1,
        stdout: String::new(),
        stderr: "Connection refused".to_string(),
    });
    assert!(
        output
            .contains("[plaintext]   control as tenant/owner: 'zkcli.sh 'tls' (in zk-0)' exited 1"),
        "{output}"
    );
    assert!(output.contains("Connection refused"), "{output}");
}
