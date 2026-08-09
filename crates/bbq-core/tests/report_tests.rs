use bbq_core::events::Event;
use bbq_core::report::{RunReport, TaskOutcome};
use bbq_core::style::Style;
use std::time::Duration;

fn dims() -> Vec<(String, String)> {
    vec![
        ("use_server_tls".to_string(), "true".to_string()),
        ("openshift".to_string(), "false".to_string()),
    ]
}

fn run_output(task: &str, stdout: &str) -> Event {
    Event::RunCompleted {
        task_id: task.to_string(),
        exit_code: 0,
        stdout: stdout.to_string(),
        stderr: String::new(),
    }
}

fn started(task: &str) -> Event {
    Event::TaskStarted {
        task_id: task.to_string(),
    }
}

#[test]
fn a_passing_tasks_output_is_dropped() {
    let mut report = RunReport::new("zk-smoke", false);
    report.plan(0, dims());

    report.observe(0, &started("setup"));
    report.observe(0, &run_output("setup", "lots of noise nobody will read"));
    report.observe(
        0,
        &Event::TaskCompleted {
            task_id: "setup".to_string(),
        },
    );

    report.observe(0, &started("verify"));
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "verify".to_string(),
            error: "assertion timeout".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(10));

    // Assert on the retained model, not the rendering: render() only prints the failed task's
    // log, so it would pass whether or not the memory was actually released — and holding every
    // passing task's output is exactly what forces buildx into a global cap.
    let failed = report.failures();
    let setup = failed[0]
        .tasks
        .iter()
        .find(|t| t.id == "setup")
        .expect("setup recorded");
    assert!(
        setup.log.is_empty(),
        "a passing task's output should not be retained"
    );
}

#[test]
fn verbose_keeps_a_passing_tasks_output() {
    let mut report = RunReport::new("zk-smoke", true);
    report.plan(0, dims());

    report.observe(0, &started("setup"));
    report.observe(0, &run_output("setup", "kept because verbose"));
    report.observe(
        0,
        &Event::TaskCompleted {
            task_id: "setup".to_string(),
        },
    );
    report.observe(0, &started("verify"));
    report.observe(0, &run_output("verify", "context for the failure"));
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "verify".to_string(),
            error: "boom".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(1));

    let failed = report.failures();
    let setup = failed[0]
        .tasks
        .iter()
        .find(|t| t.id == "setup")
        .expect("setup recorded");
    assert!(!setup.log.is_empty(), "verbose should keep passing detail");
}

#[test]
fn a_failed_tasks_output_is_never_dropped() {
    let mut report = RunReport::new("zk-smoke", false);
    report.plan(0, dims());

    report.observe(0, &started("verify"));
    report.observe(0, &run_output("verify", "the line that explains everything"));
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "verify".to_string(),
            error: "command exited 1".to_string(),
        },
    );

    // ...and later combinations must not evict it, which a global cap would do.
    for i in 0..500 {
        report.observe(1, &started("other"));
        report.observe(1, &run_output("other", &format!("unrelated noise {i}")));
    }
    report.finish(0, false, Duration::from_secs(5));

    let rendered = report.render(&Style::plain(), false);
    assert!(
        rendered.contains("the line that explains everything"),
        "failed detail must survive:\n{rendered}"
    );
}

#[test]
fn a_huge_task_log_is_capped_and_says_so() {
    let mut report = RunReport::new("zk-smoke", false);
    report.plan(0, dims());
    report.observe(0, &started("noisy"));

    for i in 0..1000 {
        report.observe(0, &run_output("noisy", &format!("line {i}")));
    }
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "noisy".to_string(),
            error: "boom".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(1));

    let rendered = report.render(&Style::plain(), false);
    assert!(rendered.contains("line 0"), "head kept:\n{rendered}");
    assert!(rendered.contains("line 999"), "tail kept:\n{rendered}");
    assert!(
        rendered.contains("lines elided"),
        "truncation must be stated, never silent:\n{rendered}"
    );
}

#[test]
fn the_report_shows_where_in_the_dag_it_failed() {
    let mut report = RunReport::new("zk-smoke", false);
    report.plan(0, dims());

    report.observe(0, &started("setup"));
    report.observe(
        0,
        &Event::TaskCompleted {
            task_id: "setup".to_string(),
        },
    );
    report.observe(0, &started("verify"));
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "verify".to_string(),
            error: "assertion timeout for StatefulSet/test-zk".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskSkipped {
            task_id: "cleanup-check".to_string(),
            reason: "dependency 'verify' failed".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(30));

    let rendered = report.render(&Style::plain(), false);
    assert!(rendered.contains("✔ setup"), "{rendered}");
    assert!(rendered.contains("✖ verify"), "{rendered}");
    assert!(rendered.contains("← failed here"), "{rendered}");
    assert!(rendered.contains("○ cleanup-check"), "{rendered}");
    assert!(rendered.contains("assertion timeout for StatefulSet/test-zk"));
}

#[test]
fn the_report_gives_a_reproduce_command_for_that_combination() {
    let mut report = RunReport::new("zk-smoke", false);
    report.plan(0, dims());
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "zk-smoke".to_string(),
            namespace: "bbq-zk-smoke-abc12345".to_string(),
        },
    );
    report.observe(0, &started("verify"));
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "verify".to_string(),
            error: "boom".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(1));

    let rendered = report.render(&Style::plain(), false);
    // Working out which of N combinations to rerun is the annoying part.
    assert!(
        rendered.contains("bbq run --case zk-smoke --set use_server_tls=true --set openshift=false"),
        "{rendered}"
    );
    assert!(rendered.contains("bbq-zk-smoke-abc12345"), "{rendered}");
    assert!(rendered.contains("deleted"), "should say the namespace is gone:\n{rendered}");
}

#[test]
fn a_passing_run_renders_no_report() {
    let mut report = RunReport::new("zk-smoke", false);
    report.plan(0, dims());
    report.observe(0, &started("setup"));
    report.observe(
        0,
        &Event::TaskCompleted {
            task_id: "setup".to_string(),
        },
    );
    report.finish(0, true, Duration::from_secs(1));

    assert_eq!(report.render(&Style::plain(), false), "");
    assert!(
        report.failures().is_empty(),
        "a passing run has no failures to report"
    );
    let _ = TaskOutcome::Passed;
}
