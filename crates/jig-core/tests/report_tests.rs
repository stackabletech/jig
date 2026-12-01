use std::{path::Path, time::Duration};

use jig_core::{
    events::Event,
    junit,
    markdown::{self, RunContext},
    reactor::{NamespaceCondition, Remaining, RemainingObject},
    report::{RunReport, RunSummary, TaskOutcome, render_combinations, render_counts, render_run},
    style::{ColorChoice, Style},
};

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
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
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
        .expect("setup must have been recorded");
    assert!(
        setup.log.is_empty(),
        "a passing task's output should not be retained"
    );
}

#[test]
fn verbose_keeps_a_passing_tasks_output() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), true);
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
        .expect("setup must have been recorded");
    assert!(!setup.log.is_empty(), "verbose should keep passing detail");
}

#[test]
fn a_failed_tasks_output_is_never_dropped() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, dims());

    report.observe(0, &started("verify"));
    report.observe(
        0,
        &run_output("verify", "the line that explains everything"),
    );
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

    let rendered = report.render(&Style::plain(), false, true);
    assert!(
        rendered.contains("the line that explains everything"),
        "failed detail must survive:\n{rendered}"
    );
}

#[test]
fn a_huge_task_log_is_capped_and_says_so() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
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

    let rendered = report.render(&Style::plain(), false, true);
    assert!(rendered.contains("line 0"), "head kept:\n{rendered}");
    assert!(rendered.contains("line 999"), "tail kept:\n{rendered}");
    // "events", not "lines": one entry is one event's detail, and an assertion diff is many
    // lines, so the old wording understated what had been dropped.
    assert!(
        rendered.contains("events elided"),
        "truncation must be stated, never silent:\n{rendered}"
    );
}

#[test]
fn the_report_shows_where_in_the_dag_it_failed() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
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

    let rendered = report.render(&Style::plain(), false, true);
    assert!(rendered.contains("✔ setup"), "{rendered}");
    assert!(rendered.contains("✖ verify"), "{rendered}");
    assert!(rendered.contains("← failed here"), "{rendered}");
    assert!(rendered.contains("○ cleanup-check"), "{rendered}");
    assert!(rendered.contains("assertion timeout for StatefulSet/test-zk"));
}

#[test]
fn the_report_gives_a_reproduce_command_for_that_combination() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, dims());
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "zk-smoke".to_string(),
            namespace: "jig-zk-smoke-abc12345".to_string(),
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

    let rendered = report.render(&Style::plain(), false, true);
    // Working out which of N combinations to rerun is the annoying part.
    assert!(
        rendered.contains("jig run --case zk-smoke --set use_server_tls=true,openshift=false"),
        "{rendered}"
    );
    assert!(rendered.contains("jig-zk-smoke-abc12345"), "{rendered}");
    assert!(
        rendered.contains("deleted"),
        "should say the namespace is gone:\n{rendered}"
    );
}

#[test]
fn a_passing_run_renders_no_report() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, dims());
    report.observe(0, &started("setup"));
    report.observe(
        0,
        &Event::TaskCompleted {
            task_id: "setup".to_string(),
        },
    );
    report.finish(0, true, Duration::from_secs(1));

    assert_eq!(report.render(&Style::plain(), false, true), "");
    assert!(
        report.failures().is_empty(),
        "a passing run has no failures to report"
    );
    let _ = TaskOutcome::Passed;
}

/// A combination that ran in `namespace` and passed, torn down or not.
fn passed_in(report: &mut RunReport, index: usize, namespace: &str, torn_down: bool) {
    report.observe(
        index,
        &Event::ScenarioStarted {
            name: "znode".to_string(),
            namespace: namespace.to_string(),
        },
    );
    if torn_down {
        report.observe(index, &Event::CleanupStarted);
        report.observe(
            index,
            &Event::CleanupCompleted {
                elapsed: Duration::from_secs(1),
            },
        );
    }
    report.finish(index, true, Duration::from_secs(1));
}

#[test]
fn a_passing_run_that_was_torn_down_says_nothing_about_its_namespace() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims());
    passed_in(&mut report, 0, "jig-znode-1", true);

    assert_eq!(report.render(&Style::plain(), true, true), "");
}

#[test]
fn a_passing_run_that_was_not_torn_down_names_the_namespace_it_kept() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims());
    passed_in(&mut report, 0, "jig-znode-1", false);

    assert_eq!(
        report.render(&Style::plain(), true, true),
        "\n  namespace  jig-znode-1  (kept — kubectl delete ns jig-znode-1)\n"
    );
}

fn discovery_failure() -> Vec<NamespaceCondition> {
    vec![NamespaceCondition {
        condition: "NamespaceDeletionDiscoveryFailure".to_string(),
        message: "Discovery failed for some groups, 1 failing: broken.example.com/v1alpha1"
            .to_string(),
    }]
}

/// A combination that ran in `namespace` and passed, and whose teardown deleted the namespace and
/// stopped waiting for it.
fn passed_terminating_in(
    report: &mut RunReport,
    index: usize,
    namespace: &str,
    conditions: Vec<NamespaceCondition>,
    remaining: Remaining,
) {
    report.observe(
        index,
        &Event::ScenarioStarted {
            name: "znode".to_string(),
            namespace: namespace.to_string(),
        },
    );
    report.observe(index, &Event::CleanupStarted);
    report.observe(
        index,
        &Event::CleanupFailed {
            error: format!("namespace {namespace} cannot finish terminating"),
            terminating: Some(conditions),
            remaining: Some(remaining),
            namespace_gone: false,
        },
    );
    report.finish(index, true, Duration::from_secs(1));
}

/// `kubectl delete ns` does nothing for a namespace that is already terminating.
#[test]
fn a_passing_run_whose_namespace_is_still_terminating_says_what_holds_it() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims());
    passed_terminating_in(
        &mut report,
        0,
        "jig-znode-1",
        discovery_failure(),
        Remaining::default(),
    );

    assert_eq!(
        report.render(&Style::plain(), true, true),
        "\n  namespace  jig-znode-1  (terminating, held by NamespaceDeletionDiscoveryFailure — kubectl get ns jig-znode-1 -o yaml)\n"
    );
}

#[test]
fn a_namespace_terminating_with_no_condition_is_still_not_called_kept() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims());
    passed_terminating_in(
        &mut report,
        0,
        "jig-znode-1",
        Vec::new(),
        Remaining::default(),
    );

    assert_eq!(
        report.render(&Style::plain(), true, true),
        "\n  namespace  jig-znode-1  (terminating — kubectl get ns jig-znode-1 -o yaml)\n"
    );
}

#[test]
fn several_passing_combinations_list_kept_and_terminating_namespaces_apart() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, vec![("v".to_string(), "1".to_string())]);
    report.plan(1, vec![("v".to_string(), "2".to_string())]);
    passed_in(&mut report, 0, "jig-znode-1", false);
    passed_terminating_in(
        &mut report,
        1,
        "jig-znode-2",
        discovery_failure(),
        stuck_topic(),
    );

    assert_eq!(
        report.render(&Style::plain(), true, true),
        "\n  passed, namespace kept:\n    [1/2] v=1  jig-znode-1\n\
         \n  passed, namespace still terminating:\n    [2/2] v=2  jig-znode-2  held by NamespaceDeletionDiscoveryFailure\n\
         \x20     still in it  KafkaTopic/orders  finalizers: kafka.stackable.tech/topic\n"
    );
}

/// A KafkaTopic its operator never released, and a ConfigMap the namespace controller had not
/// reached.
fn stuck_topic() -> Remaining {
    Remaining {
        objects: vec![RemainingObject {
            kind: "KafkaTopic".to_string(),
            name: "orders".to_string(),
            finalizers: vec!["kafka.stackable.tech/topic".to_string()],
            deletion_timestamp: Some("2026-11-24T10:00:00Z".to_string()),
        }],
        total: 1,
        problems: vec![],
    }
}

/// The conditions name finalizers and counts, so only the objects say which controller to look at.
#[test]
fn a_namespace_still_terminating_lists_what_is_left_in_it() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims());
    let mut remaining = stuck_topic();
    remaining.objects.push(RemainingObject {
        kind: "ConfigMap".to_string(),
        name: "untouched".to_string(),
        finalizers: vec![],
        deletion_timestamp: None,
    });
    remaining.total = 14;
    remaining.problems = vec!["failed to list Widget in jig-znode-1: 503".to_string()];
    passed_terminating_in(
        &mut report,
        0,
        "jig-znode-1",
        discovery_failure(),
        remaining,
    );

    assert_eq!(
        report.render(&Style::plain(), true, true),
        [
            "",
            "  namespace  jig-znode-1  (terminating, held by NamespaceDeletionDiscoveryFailure — kubectl get ns jig-znode-1 -o yaml)",
            "  still in it  KafkaTopic/orders  finalizers: kafka.stackable.tech/topic",
            "               ConfigMap/untouched  not deleted yet",
            "               and 12 more",
            "  not listed   failed to list Widget in jig-znode-1: 503",
            "",
        ]
        .join("\n")
    );
}

/// Under `--cleanup always` a teardown that stopped before the namespace delete leaves the namespace
/// there, and another delete is what removes it.
#[test]
fn a_failed_namespace_teardown_never_deleted_is_kept_under_cleanup_always() {
    let mut report = failed_in("jig-c-1");
    report.observe(0, &Event::CleanupStarted);
    report.observe(
        0,
        &Event::CleanupFailed {
            error: "pods still present: wedged-0".into(),
            terminating: None,
            remaining: None,
            namespace_gone: false,
        },
    );
    report.finish(0, false, Duration::from_secs(2));

    let rendered = report.render(&Style::plain(), false, true);
    assert!(
        rendered.contains("jig-c-1  (kept — kubectl delete ns jig-c-1)"),
        "{rendered}"
    );
}

/// Under `--cleanup always` a failed namespace is deleted, and one that did not go is not gone.
#[test]
fn a_failed_namespace_still_terminating_is_not_called_deleted() {
    let mut report = failed_in("jig-c-1");
    report.observe(0, &Event::CleanupStarted);
    report.observe(
        0,
        &Event::CleanupFailed {
            error: "namespace jig-c-1 cannot finish terminating".into(),
            terminating: Some(discovery_failure()),
            remaining: Some(Remaining::default()),
            namespace_gone: false,
        },
    );
    report.finish(0, false, Duration::from_secs(2));

    let rendered = report.render(&Style::plain(), false, true);
    assert!(
        rendered.contains(
            "jig-c-1  (terminating, held by NamespaceDeletionDiscoveryFailure — kubectl get ns jig-c-1 -o yaml)"
        ),
        "{rendered}"
    );
}

/// The failed combination has its own footer, so the list names only the passed ones.
#[test]
fn several_kept_passing_combinations_are_listed_one_per_line() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, vec![("v".to_string(), "1".to_string())]);
    report.plan(1, vec![("v".to_string(), "2".to_string())]);
    report.plan(2, vec![("v".to_string(), "3".to_string())]);
    passed_in(&mut report, 0, "jig-znode-1", false);
    report.observe(1, &started("verify"));
    report.observe(
        1,
        &Event::TaskFailed {
            task_id: "verify".to_string(),
            error: "assertion timeout".to_string(),
        },
    );
    report.finish(1, false, Duration::from_secs(1));
    passed_in(&mut report, 2, "jig-znode-3", false);

    let rendered = report.render(&Style::plain(), true, true);
    let list = rendered
        .split_once("passed, namespace kept:\n")
        .expect("the kept passing combinations are listed")
        .1;

    assert_eq!(
        list,
        "    [1/3] v=1  jig-znode-1\n    [3/3] v=3  jig-znode-3\n"
    );
}

/// A combination that ran in `namespace` and failed its one task.
fn failed_at(report: &mut RunReport, index: usize, namespace: &str) {
    report.observe(
        index,
        &Event::ScenarioStarted {
            name: "znode".to_string(),
            namespace: namespace.to_string(),
        },
    );
    report.observe(index, &started("verify"));
    report.observe(
        index,
        &Event::TaskFailed {
            task_id: "verify".to_string(),
            error: "assertion timeout".to_string(),
        },
    );
    report.finish(index, false, Duration::from_secs(1));
}

/// One `jig cleanup --run` at the end replaces a command per footer, which `render_run` gives.
#[test]
fn several_kept_namespaces_are_named_without_a_delete_each() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, vec![("v".to_string(), "1".to_string())]);
    report.plan(1, vec![("v".to_string(), "2".to_string())]);
    failed_at(&mut report, 0, "jig-znode-1");
    failed_at(&mut report, 1, "jig-znode-2");

    let rendered = report.render(&Style::plain(), true, true);

    assert!(
        rendered.contains("  namespace  jig-znode-1  (kept)\n")
            && rendered.contains("  namespace  jig-znode-2  (kept)\n"),
        "{rendered}"
    );
    assert!(!rendered.contains("kubectl delete"), "{rendered}");
    assert_eq!(
        render_run("4a4abc57", &[report], true, Style::plain()),
        "  run  4a4abc57  (2 namespaces kept, 2 of them failed — once debugged: jig cleanup \
         --run 4a4abc57)\n"
    );
}

/// Nothing a reader is debugging goes with the delete, so the line needs no warning.
#[test]
fn namespaces_kept_by_passing_combinations_are_deleted_without_a_warning() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, vec![("v".to_string(), "1".to_string())]);
    report.plan(1, vec![("v".to_string(), "2".to_string())]);
    passed_in(&mut report, 0, "jig-znode-1", false);
    passed_in(&mut report, 1, "jig-znode-2", false);

    assert_eq!(
        render_run("4a4abc57", &[report], true, Style::plain()),
        "  run  4a4abc57  (2 namespaces kept — jig cleanup --run 4a4abc57)\n"
    );
}

#[test]
fn one_kept_namespace_keeps_its_own_delete() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, vec![("v".to_string(), "1".to_string())]);
    report.plan(1, vec![("v".to_string(), "2".to_string())]);
    failed_at(&mut report, 0, "jig-znode-1");
    passed_in(&mut report, 1, "jig-znode-2", true);

    let rendered = report.render(&Style::plain(), true, true);

    assert!(
        rendered.contains("  namespace  jig-znode-1  (kept — kubectl delete ns jig-znode-1)\n"),
        "{rendered}"
    );
    assert_eq!(
        render_run("4a4abc57", &[report], true, Style::plain()),
        "  run  4a4abc57\n"
    );
}

/// The run id reaches every case of the run, so a namespace kept by each of two cases is two.
#[test]
fn the_run_counts_kept_namespaces_across_cases() {
    let mut first = RunReport::new("znode", Path::new("tests"), false);
    first.plan(0, dims());
    failed_at(&mut first, 0, "jig-znode-1");
    let mut second = RunReport::new("smoke", Path::new("tests"), false);
    second.plan(0, dims());
    passed_in(&mut second, 0, "jig-smoke-1", false);

    assert!(
        render_run("4a4abc57", &[first, second], true, Style::plain()).contains(
            "(2 namespaces kept, 1 of them failed — once debugged: jig cleanup --run 4a4abc57)"
        )
    );
}

/// This is the line people copy out of a failure, and without the flag it searches again.
#[test]
fn the_reproduce_command_carries_a_given_test_directory() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests/zookeeper"), false)
        .with_test_directory_given(true);
    report.plan(0, vec![("openshift".into(), "false".into())]);
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "c".into(),
            namespace: "ns".into(),
        },
    );
    report.finish(0, false, Duration::from_secs(1));

    let rendered = report.render(&Style::plain(), true, true);
    assert!(
        rendered.contains("--test-directory tests/zookeeper"),
        "reproduce must name the directory: {rendered}"
    );
}

/// A search from the directory the run started in finds the same test directory again.
#[test]
fn the_reproduce_command_omits_a_test_directory_found_by_searching() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests/jig"), false);
    report.plan(0, vec![]);
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "c".into(),
            namespace: "ns".into(),
        },
    );
    report.finish(0, false, Duration::from_secs(1));

    let rendered = report.render(&Style::plain(), true, true);
    assert!(
        !rendered.contains("--test-directory"),
        "a searched directory should not be spelled out: {rendered}"
    );
}

#[test]
fn diff_lines_are_coloured_in_the_report_but_command_output_is_not() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, vec![]);
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "c".into(),
            namespace: "ns".into(),
        },
    );
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "t".into(),
        },
    );
    report.observe(
        0,
        &Event::AssertionFailed {
            task_id: "t".into(),
            kind: "ConfigMap".into(),
            name: "cm".into(),
            diff: "  data:\n    -   a: 1\n    +   a: 2".into(),
        },
    );
    // A shell line starting with a dash must not be mistaken for a diff line.
    report.observe(
        0,
        &Event::RunCompleted {
            task_id: "t".into(),
            exit_code: 0,
            stdout: "--- not a diff ---".into(),
            stderr: String::new(),
        },
    );
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "t".into(),
            error: "boom".into(),
        },
    );
    report.finish(0, false, Duration::from_secs(1));

    let rendered = report.render(&Style::new(ColorChoice::Always), true, true);
    let red = "\u{1b}[31m";
    assert!(
        rendered.contains(red),
        "the diff's '-' line should be red: {rendered:?}"
    );
    let out_line = rendered
        .lines()
        .find(|l| l.contains("not a diff"))
        .expect("the command output must be present");
    assert!(
        !out_line.contains(red),
        "shell output starting with a dash must stay uncoloured: {out_line:?}"
    );
}

#[test]
fn every_line_of_a_multiline_diff_is_indented() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, vec![]);
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "c".into(),
            namespace: "ns".into(),
        },
    );
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "t".into(),
        },
    );
    report.observe(
        0,
        &Event::AssertionFailed {
            task_id: "t".into(),
            kind: "ConfigMap".into(),
            name: "cm".into(),
            diff: "first\nsecond\nthird".into(),
        },
    );
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "t".into(),
            error: "boom".into(),
        },
    );
    report.finish(0, false, Duration::from_secs(1));

    let rendered = report.render(&Style::plain(), true, true);
    for needle in ["first", "second", "third"] {
        let line = rendered.lines().find(|l| l.contains(needle)).unwrap();
        assert!(
            line.starts_with("    "),
            "every line of the entry should be indented, got {line:?}"
        );
    }
}

/// A case with no dimensions has no combination label, and the separator around an empty one reads
/// as a value that failed to render. Visible in every failing example that declares no dimensions.
#[test]
fn a_case_without_dimensions_has_no_empty_separator() {
    let mut report = RunReport::new("stuck-pod", Path::new("tests"), false);
    report.plan(0, Vec::new());
    report.observe(0, &started("never-ready"));
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "never-ready".to_string(),
            error: "readyReplicas is <missing>".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(30));

    let rendered = report.render(&Style::plain(), false, true);
    assert!(
        rendered.contains("━━━ [1/1] FAILED ━━━\n"),
        "the heading should end after FAILED: {rendered}"
    );
    assert!(
        !rendered.contains("FAILED ━━━  ━━━"),
        "no empty label slot: {rendered}"
    );
}

/// And a case that *does* have dimensions still names them, since that is the whole point of the
/// slot being there.
#[test]
fn a_combination_still_names_its_dimensions() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, dims());
    report.observe(0, &started("verify"));
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "verify".to_string(),
            error: "nope".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(5));

    let rendered = report.render(&Style::plain(), false, true);
    assert!(
        rendered.contains("FAILED ━━━ use_server_tls=true, openshift=false ━━━"),
        "{rendered}"
    );
}

/// A combination that errored before any task ran has no timeline and no failed task, so the
/// error itself is the whole report. Rendered as ERRORED rather than FAILED because the two want
/// different first moves: a failure is the product's, an error is the suite's or the cluster's.
#[test]
fn an_errored_combination_renders_its_error_under_its_own_verdict() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, vec![("openshift".to_string(), "false".to_string())]);
    report.error(
        0,
        "failed to create namespace jig-zk-smoke-868b0000: already exists",
    );

    let rendered = report.render(&Style::plain(), false, true);

    assert!(
        rendered.contains("ERRORED"),
        "an error is not a failed assertion and must not read as one: {rendered}"
    );
    assert!(
        rendered.contains("already exists"),
        "the only thing known about this combination must appear: {rendered}"
    );
}

/// A skipped combination is not a failure. Reporting it as one would put a wall of nothing in
/// front of the failure that actually caused the fail-fast.
#[test]
fn a_skipped_combination_is_not_in_the_failure_report() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, vec![("openshift".to_string(), "false".to_string())]);
    report.skip(0, "fail-fast".to_string());

    assert_eq!(report.render(&Style::plain(), false, true), "");
}

/// The failure report replays retained output at the very end of the run, which is the worst
/// moment for it: the process exits straight afterwards, so a surviving alt-screen sequence leaves
/// the shell looking wiped with nothing left to redraw it.
#[test]
fn the_failure_report_cannot_reshape_the_terminal() {
    const HOSTILE: &str = "\x1b[?1049hgone\x1b[2J";

    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, vec![("openshift".to_string(), "false".to_string())]);
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "check".to_string(),
        },
    );
    report.observe(
        0,
        &Event::RunCompleted {
            task_id: "check".to_string(),
            exit_code: 0,
            stdout: HOSTILE.to_string(),
            stderr: String::new(),
        },
    );
    // A value read off the cluster reaches the report through the diff.
    report.observe(
        0,
        &Event::AssertionFailed {
            task_id: "check".to_string(),
            kind: "ConfigMap".to_string(),
            name: "generated".to_string(),
            diff: format!("-   greeting: {HOSTILE}"),
        },
    );
    // A failed `run:` step builds its error out of its own stdout and stderr, and the report
    // prints that error in full.
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "check".to_string(),
            error: format!("command failed\nstdout: {HOSTILE}"),
        },
    );

    let rendered = report.render(&Style::plain(), false, true);

    assert!(
        !rendered.contains('\x1b'),
        "nothing retained from outside jig may reach the terminal verbatim: {rendered:?}"
    );
    assert!(
        rendered.contains("gone"),
        "the text itself still has to survive: {rendered}"
    );
}

/// Both failed tasks get their own block in the report, not only the first one found.
///
/// The detailed block resolved the task with `.find()`, so a combination with two failures printed
/// one of them. Together with the summary naming the other, neither view showed both.
#[test]
fn the_report_shows_every_failed_task_not_only_the_first() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, dims());

    for task in ["check-config", "check-pod"] {
        report.observe(0, &started(task));
        report.observe(
            0,
            &Event::TaskFailed {
                task_id: task.to_string(),
                error: format!("{task}: the detail that explains {task}"),
            },
        );
    }
    report.finish(0, false, Duration::from_secs(5));

    let rendered = report.render(&Style::plain(), false, true);
    for task in ["check-config", "check-pod"] {
        assert!(
            rendered.contains(&format!("the detail that explains {task}")),
            "every failed task needs its own block, {task} is missing:\n{rendered}"
        );
    }
}

fn failed_in(namespace: &str) -> RunReport {
    let mut report = RunReport::new("c", Path::new("tests"), false);
    report.plan(0, vec![]);
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "c".into(),
            namespace: namespace.into(),
        },
    );
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "install".into(),
        },
    );
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "install".into(),
            error: "helm release 'minio' failed".into(),
        },
    );
    report
}

#[test]
fn a_namespace_deleted_for_being_empty_is_not_called_kept() {
    let mut report = failed_in("jig-c-1");
    report.observe(0, &Event::NamespaceEmpty);
    report.observe(0, &Event::CleanupStarted);
    report.observe(
        0,
        &Event::CleanupCompleted {
            elapsed: Duration::from_secs(1),
        },
    );
    report.finish(0, false, Duration::from_secs(2));

    let rendered = report.render(&Style::plain(), true, true);
    assert!(
        rendered.contains("jig-c-1  (deleted: nothing was created in it)"),
        "{rendered}"
    );
    assert!(!rendered.contains("kept"), "{rendered}");
}

/// A teardown that failed leaves the namespace there, so the reader is still pointed at it.
#[test]
fn an_empty_namespace_whose_teardown_failed_is_still_kept() {
    let mut report = failed_in("jig-c-1");
    report.observe(0, &Event::NamespaceEmpty);
    report.observe(0, &Event::CleanupStarted);
    report.observe(
        0,
        &Event::CleanupFailed {
            error: "pods still present: wedged-0".into(),
            terminating: None,
            remaining: None,
            namespace_gone: false,
        },
    );
    report.finish(0, false, Duration::from_secs(2));

    let rendered = report.render(&Style::plain(), true, true);
    assert!(
        rendered.contains("(kept — kubectl delete ns jig-c-1)"),
        "{rendered}"
    );
}

#[test]
fn a_dumped_combination_says_where_its_state_is() {
    let mut report = failed_in("jig-c-1");
    report.observe(
        0,
        &Event::StateDumped {
            path: Some("dump/jig-c-1".into()),
            elapsed: Duration::from_secs(2),
            problems: vec![],
        },
    );
    report.finish(0, false, Duration::from_secs(2));

    let rendered = report.render(&Style::plain(), false, true);
    assert!(
        rendered.contains("  state      dump/jig-c-1\n"),
        "{rendered}"
    );
}

/// A directory that could not be created is no place to send the reader.
#[test]
fn a_dump_that_wrote_nothing_is_not_pointed_at() {
    let mut report = failed_in("jig-c-1");
    report.observe(
        0,
        &Event::StateDumped {
            path: None,
            elapsed: Duration::from_secs(0),
            problems: vec!["failed to create dump/jig-c-1: permission denied".into()],
        },
    );
    report.finish(0, false, Duration::from_secs(2));

    let rendered = report.render(&Style::plain(), false, true);
    assert!(!rendered.contains("state "), "{rendered}");
}

fn combination_in(report: &mut RunReport, index: usize, value: &str, namespace: &str) {
    report.plan(index, vec![("version".to_string(), value.to_string())]);
    report.observe(
        index,
        &Event::ScenarioStarted {
            name: "smoke".to_string(),
            namespace: namespace.to_string(),
        },
    );
}

/// An interrupted run prints no failure report, so this is the only place it says which
/// namespaces are still there.
#[test]
fn an_interrupted_run_names_what_became_of_each_namespace() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    let cleaned = Event::CleanupCompleted {
        elapsed: Duration::from_secs(1),
    };

    combination_in(&mut report, 0, "1", "jig-smoke-a");
    report.observe(0, &cleaned);
    report.finish(0, true, Duration::from_secs(5));

    combination_in(&mut report, 1, "2", "jig-smoke-b");
    report.observe(1, &cleaned);
    report.skip(1, "interrupted".to_string());

    combination_in(&mut report, 2, "3", "jig-smoke-c");
    report.skip(2, "interrupted".to_string());

    assert_eq!(
        report.render_interrupted(Style::plain()),
        "  [2/3] version=2  jig-smoke-b  (deleted)\n  [3/3] version=3  jig-smoke-c  (kept — \
         kubectl delete ns jig-smoke-c)\n"
    );
}

#[test]
fn a_delete_teardown_could_not_do_is_in_the_failure_footer() {
    let mut report = failed_in("jig-c-1");
    report.observe(
        0,
        &Event::CleanupWarning {
            message: "failed to delete ConfigMap/held: denied by policy".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(2));

    let rendered = report.render(&Style::plain(), false, true);
    assert!(
        rendered.contains("  cleanup    failed to delete ConfigMap/held: denied by policy\n"),
        "{rendered}"
    );
}

/// A passed combination has no footer, and what its teardown left is still on the cluster.
#[test]
fn a_delete_teardown_could_not_do_after_a_pass_is_named_with_its_combination() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    let cleaned = Event::CleanupCompleted {
        elapsed: Duration::from_secs(1),
    };
    combination_in(&mut report, 0, "1", "jig-smoke-a");
    report.observe(0, &cleaned);
    report.finish(0, true, Duration::from_secs(5));
    combination_in(&mut report, 1, "2", "jig-smoke-b");
    report.observe(
        1,
        &Event::CleanupWarning {
            message: "helm uninstall r failed: denied".to_string(),
        },
    );
    report.observe(1, &cleaned);
    report.finish(1, true, Duration::from_secs(5));

    assert_eq!(
        report.render(&Style::plain(), true, true),
        "\n  passed, teardown warned:\n    [2/2] version=2  helm uninstall r failed: denied\n"
    );
}

/// The live output stops at the interrupt, so this is the only place a refused delete after
/// Ctrl+C reaches the terminal.
#[test]
fn an_interrupted_run_names_what_teardown_could_not_delete() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    combination_in(&mut report, 0, "1", "jig-smoke-a");
    report.observe(
        0,
        &Event::CleanupWarning {
            message: "failed to delete ConfigMap/held: denied".to_string(),
        },
    );
    report.observe(
        0,
        &Event::CleanupCompleted {
            elapsed: Duration::from_secs(1),
        },
    );
    report.skip(0, "interrupted".to_string());

    assert_eq!(
        report.render_interrupted(Style::plain()),
        "  namespace  jig-smoke-a  (deleted)\n    cleanup  failed to delete ConfigMap/held: denied\n"
    );
}

fn variant(value: &str) -> Vec<(String, String)> {
    vec![("variant".to_string(), value.to_string())]
}

/// A combination that ran `check` and passed or failed it.
fn checked(report: &mut RunReport, index: usize, value: &str, error: Option<&str>, secs: u64) {
    report.plan(index, variant(value));
    report.observe(index, &started("check"));
    report.observe(
        index,
        &match error {
            Some(error) => Event::TaskFailed {
                task_id: "check".to_string(),
                error: error.to_string(),
            },
            None => Event::TaskCompleted {
                task_id: "check".to_string(),
            },
        },
    );
    report.finish(index, error.is_none(), Duration::from_secs(secs));
}

#[test]
fn the_closing_table_lists_failures_first_then_the_rest_in_planned_order() {
    let mut report = RunReport::new("some-fail", Path::new("tests"), false);
    checked(&mut report, 0, "a", None, 3);
    checked(
        &mut report,
        1,
        "b",
        Some("ConfigMap/x: data.v is a, expected b"),
        15,
    );
    checked(&mut report, 2, "c", None, 120);
    report.plan(3, variant("d"));
    report.skip(3, "fail-fast".to_string());

    let table = render_combinations(&[report], false, Style::plain());
    let lines: Vec<&str> = table.lines().collect();
    assert_eq!(
        lines,
        [
            "",
            "  FAILED    15.0s  [2/4] variant=b",
            "                   task 'check': ConfigMap/x: data.v is a, expected b",
            "                   reproduce  jig run --case some-fail --set variant=b",
            "  PASSED     3.0s  [1/4] variant=a",
            "  PASSED   120.0s  [3/4] variant=c",
            "  SKIPPED          [4/4] variant=d (fail-fast)",
        ],
        "{table}"
    );
}

/// The live view leaves a record of every combination on screen, so a row for one that passed or
/// was skipped would say it twice.
#[test]
fn the_live_views_closing_table_lists_only_failures() {
    let mut report = RunReport::new("some-fail", Path::new("tests"), false);
    checked(&mut report, 0, "a", Some("wrong"), 15);
    checked(&mut report, 1, "b", None, 1);
    report.plan(2, variant("c"));
    report.skip(2, "fail-fast".to_string());

    let table = render_combinations(&[report], true, Style::plain());
    assert!(table.contains("FAILED"), "{table}");
    assert!(table.contains("reproduce"), "{table}");
    assert!(!table.contains("variant=b"), "{table}");
    assert!(!table.contains("variant=c"), "{table}");

    let mut passed = RunReport::new("some-fail", Path::new("tests"), false);
    checked(&mut passed, 0, "a", None, 1);
    checked(&mut passed, 1, "b", None, 1);
    assert_eq!(render_combinations(&[passed], true, Style::plain()), "");
}

/// One combination's failure report and closing line already say everything a row would.
#[test]
fn a_run_of_one_combination_has_no_closing_table() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    checked(&mut report, 0, "a", Some("wrong"), 15);
    assert_eq!(render_combinations(&[report], false, Style::plain()), "");
}

/// Across cases a row names its case, and `[1/1]` on a case of one combination says nothing.
#[test]
fn the_closing_table_spans_every_case_of_the_run() {
    let mut smoke = RunReport::new("smoke", Path::new("tests"), false);
    checked(&mut smoke, 0, "a", None, 1);
    checked(&mut smoke, 1, "b", None, 2);
    let mut znode = RunReport::new("znode", Path::new("tests"), false);
    znode.plan(0, Vec::new());
    znode.error(0, "namespace could not be created\nsecond line");

    let table = render_combinations(&[smoke, znode], false, Style::plain());
    let lines: Vec<&str> = table.lines().collect();
    assert_eq!(
        lines,
        [
            "",
            "  ERRORED        znode",
            "                 namespace could not be created",
            "                 reproduce  jig run --case znode",
            "  PASSED   1.0s  smoke [1/2] variant=a",
            "  PASSED   2.0s  smoke [2/2] variant=b",
        ],
        "{table}"
    );
}

/// A DAG fans out, so two tasks with no dependency between them can both fail in one combination.
/// Naming one presents the other as fine.
#[test]
fn the_closing_table_names_every_failed_task_in_a_combination() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    checked(&mut report, 0, "a", None, 1);
    report.plan(1, variant("b"));
    for task in ["check-config", "check-pod"] {
        report.observe(1, &started(task));
        report.observe(
            1,
            &Event::TaskFailed {
                task_id: task.to_string(),
                error: format!("{task} did not converge"),
            },
        );
    }
    report.finish(1, false, Duration::from_secs(1));

    let table = render_combinations(&[report], false, Style::plain());
    for task in ["check-config", "check-pod"] {
        assert!(
            table.contains(&format!("task '{task}': {task} did not converge")),
            "{task} is missing:\n{table}"
        );
    }
}

/// `summarise_diff` writes `Pod/x: 4 fields do not match:` and puts the fields on the lines below.
/// A row keeps one line per task, so it keeps the count and not the colon promising the list.
#[test]
fn a_closing_table_row_does_not_promise_a_list_it_dropped() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    checked(&mut report, 0, "a", None, 1);
    checked(
        &mut report,
        1,
        "b",
        Some(
            "Pod/worker: 4 fields do not match:\n    status.phase is Pending, expected Running\n    \
             spec.replicas is 1, expected 3",
        ),
        1,
    );

    let table = render_combinations(&[report], false, Style::plain());
    let reason = table
        .lines()
        .find(|line| line.contains("task 'check'"))
        .expect("the table must carry the failed task's line");
    assert!(reason.ends_with("4 fields do not match"), "{reason:?}");
    assert!(!table.contains("status.phase"), "{table}");
}

#[test]
fn the_closing_counts_are_of_combinations() {
    let mut report = RunReport::new("some-fail", Path::new("tests"), false);
    checked(&mut report, 0, "a", None, 3);
    checked(&mut report, 1, "b", Some("wrong"), 15);
    report.plan(2, variant("c"));
    report.error(2, "boom");
    report.plan(3, variant("d"));
    report.skip(3, "fail-fast".to_string());
    assert_eq!(
        render_counts(&[report], None),
        "  1 passed, 2 failed, 1 skipped of 4 combinations\n"
    );
}

/// The duration is the combination's, so a run of one has one, and cleanup stays a figure of its
/// own so the duration remains comparable between runs.
#[test]
fn a_run_of_one_combination_counts_it_with_its_duration() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    checked(&mut report, 0, "a", Some("wrong"), 15);
    assert_eq!(
        render_counts(&[report], Some(Duration::from_millis(2100))),
        "  0 passed, 1 failed, 0 skipped of 1 combination (15.0s, cleanup 2.1s)\n"
    );

    let mut passed = RunReport::new("smoke", Path::new("tests"), false);
    checked(&mut passed, 0, "a", None, 4);
    assert_eq!(
        render_counts(&[passed], None),
        "  1 passed, 0 failed, 0 skipped of 1 combination (4.0s)\n"
    );
}

/// One failed combination whose task `drift` failed with `error` after `events`.
fn failed_with(events: Vec<Event>, error: &str) -> RunReport {
    let mut report = RunReport::new("drift", Path::new("tests"), false);
    report.plan(0, Vec::new());
    report.observe(0, &started("drift"));
    for event in events {
        report.observe(0, &event);
    }
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "drift".to_string(),
            error: error.to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(15));
    report
}

fn assertion_failed(name: &str, diff: &str) -> Event {
    Event::AssertionFailed {
        task_id: "drift".to_string(),
        kind: "ConfigMap".to_string(),
        name: name.to_string(),
        diff: diff.to_string(),
    }
}

/// An object that was never created has nothing to diff, so its diff is its error.
#[test]
fn an_assertion_whose_diff_is_its_error_prints_it_once() {
    let report = failed_with(
        vec![assertion_failed(
            "never-created",
            "ConfigMap/never-created not found",
        )],
        "ConfigMap/never-created not found",
    );

    let rendered = report.render(&Style::plain(), false, true);
    assert_eq!(
        rendered
            .matches("ConfigMap/never-created not found")
            .count(),
        1,
        "{rendered}"
    );
}

/// The error lists each assertion in one line, and the diffs below say the same at length.
#[test]
fn a_failed_files_diffs_follow_its_count_alone() {
    let report = failed_with(
        vec![
            assertion_failed(
                "first",
                "Assertion failed: ConfigMap/first  (- actual, + expected)\n\n  data:\n    -   \
                 replicas: 3\n    +   replicas: 7",
            ),
            assertion_failed(
                "second",
                "Assertion failed: ConfigMap/second  (- actual, + expected)\n\n  data:\n    -   \
                 level: INFO\n    +   level: DEBUG",
            ),
        ],
        "2 assertions in drifted.yaml never matched:\n    ConfigMap/first: data.replicas is 3, \
         expected 7\n    ConfigMap/second: data.level is INFO, expected DEBUG",
    );

    let rendered = report.render(&Style::plain(), false, true);
    for once in [
        "2 assertions in drifted.yaml never matched",
        "ConfigMap/first",
        "ConfigMap/second",
        "-   replicas: 3",
        "+   level: DEBUG",
    ] {
        assert_eq!(
            rendered.matches(once).count(),
            1,
            "{once:?} in:\n{rendered}"
        );
    }
}

#[test]
fn a_failed_commands_reason_output_and_reproduce_command_appear_once() {
    let error = "exited with code 1: AssertionError: no events";
    let report = failed_with(
        vec![
            Event::CheckStarted {
                task_id: "drift".to_string(),
                command: "./check.sh\n--verbose\n".to_string(),
            },
            Event::CheckFailed {
                task_id: "drift".to_string(),
                command: "./check.sh\n--verbose\n".to_string(),
                error: error.to_string(),
                elapsed: Duration::from_secs(5),
                stdout: "querying\n".to_string(),
                stderr: "AssertionError: no events\n".to_string(),
            },
        ],
        error,
    );

    let rendered = report.render(&Style::plain(), false, true);
    for once in [
        "exited with code 1",
        "check: ./check.sh",
        "out | querying",
        "err | AssertionError: no events",
        "reproduce",
    ] {
        assert_eq!(
            rendered.matches(once).count(),
            1,
            "{once:?} in:\n{rendered}"
        );
    }
    // The log shows only the first line, so the report is where the whole script can be read.
    assert_eq!(rendered.matches("--verbose").count(), 1, "{rendered}");
}

/// The live view's record of a single combination lists its tasks just above the report.
#[test]
fn without_a_timeline_the_report_lists_no_tasks() {
    let report = failed_with(Vec::new(), "boom");

    assert!(
        report
            .render(&Style::plain(), false, true)
            .contains("✖ drift")
    );
    let rendered = report.render(&Style::plain(), false, false);
    assert!(!rendered.contains("✖ drift"), "{rendered}");
    assert!(rendered.contains("drift:\n  boom"), "{rendered}");
}

/// A combination that ran `check` in its own namespace and failed it with `error`.
fn failed_alike(report: &mut RunReport, index: usize, value: &str, error: &str) {
    report.plan(index, variant(value));
    report.observe(
        index,
        &Event::ScenarioStarted {
            name: "some-fail".to_string(),
            namespace: format!("jig-some-fail-{value}"),
        },
    );
    report.observe(index, &started("check"));
    report.observe(
        index,
        &Event::TaskFailed {
            task_id: "check".to_string(),
            error: error.to_string(),
        },
    );
    report.finish(index, false, Duration::from_secs(15));
}

#[test]
fn a_failure_identical_to_an_earlier_one_is_printed_once() {
    let mut report = RunReport::new("some-fail", Path::new("tests"), false);
    failed_alike(
        &mut report,
        0,
        "a",
        "ConfigMap/x in jig-some-fail-a: data.v is a, expected b",
    );
    failed_alike(
        &mut report,
        1,
        "b",
        "ConfigMap/x in jig-some-fail-b: data.v is a, expected b",
    );
    failed_alike(
        &mut report,
        2,
        "c",
        "ConfigMap/x in jig-some-fail-c: data.v is c, expected b",
    );

    let rendered = report.render(&Style::plain(), true, true);
    assert_eq!(
        rendered.matches("data.v is a, expected b").count(),
        1,
        "{rendered}"
    );
    assert!(rendered.contains("data.v is c, expected b"), "{rendered}");
    let second = rendered
        .split("━━━ [2/3]")
        .nth(1)
        .and_then(|rest| rest.split("━━━ [3/3]").next())
        .expect("the second combination has a section");
    assert!(second.contains("same failure as [1/3]"), "{rendered}");
    assert!(
        second.contains("reproduce  jig run --case some-fail --set variant=b"),
        "{rendered}"
    );

    let table = render_combinations(&[report], true, Style::plain());
    let lines: Vec<&str> = table.lines().collect();
    assert_eq!(
        lines,
        [
            "",
            "  FAILED   15.0s  [1/3] variant=a",
            "                  task 'check': ConfigMap/x in jig-some-fail-a: data.v is a, expected b",
            "                  reproduce  jig run --case some-fail --set variant=a",
            "  FAILED   15.0s  [2/3] variant=b",
            "                  same failure as [1/3]",
            "  FAILED   15.0s  [3/3] variant=c",
            "                  task 'check': ConfigMap/x in jig-some-fail-c: data.v is c, expected b",
            "                  reproduce  jig run --case some-fail --set variant=c",
        ],
        "{table}"
    );
}

/// Every task passed and teardown left a namespace that will not go, which fails the combination
/// under the default `teardown: must_succeed`.
fn failed_by_teardown() -> RunReport {
    let mut report = RunReport::new("c", Path::new("tests"), false);
    report.plan(0, vec![]);
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "c".into(),
            namespace: "jig-c-1".into(),
        },
    );
    report.observe(0, &started("install"));
    report.observe(
        0,
        &Event::TaskCompleted {
            task_id: "install".into(),
        },
    );
    report.observe(0, &Event::CleanupStarted);
    report.observe(
        0,
        &Event::CleanupFailed {
            error: "namespace jig-c-1 is still terminating: NamespaceFinalizersRemaining".into(),
            terminating: Some(vec![NamespaceCondition {
                condition: "NamespaceFinalizersRemaining".to_string(),
                message: "example.com/hold in 1 resource instances".to_string(),
            }]),
            remaining: Some(Remaining {
                objects: vec![RemainingObject {
                    kind: "ConfigMap".to_string(),
                    name: "held".to_string(),
                    finalizers: vec!["example.com/hold".to_string()],
                    deletion_timestamp: Some("2026-11-24T10:00:00Z".to_string()),
                }],
                total: 1,
                problems: vec![],
            }),
            namespace_gone: false,
        },
    );
    report.finish(0, false, Duration::from_secs(2));
    report
}

#[test]
fn a_combination_failed_by_teardown_says_its_tasks_passed() {
    let report = failed_by_teardown();
    let rendered = report.render(&Style::plain(), true, true);

    assert!(
        rendered.contains(
            "  teardown:\n  every task passed, and teardown failed:\n  namespace jig-c-1 is still terminating"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains("ConfigMap/held  finalizers: example.com/hold"),
        "the footer names what is left: {rendered}"
    );
}

/// The JSON, JUnit and Markdown reports each say that teardown, not a task, failed the combination.
#[test]
fn every_report_names_the_teardown_that_failed_a_combination() {
    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[failed_by_teardown()],
        true,
        None,
        None,
    ))
    .unwrap();
    let combination = &json["cases"][0]["combinations"][0];
    assert_eq!(combination["outcome"], "failed");
    assert_eq!(combination["failed_task"], serde_json::Value::Null);
    let error = "namespace jig-c-1 is still terminating: NamespaceFinalizersRemaining";
    assert_eq!(combination["error"], error);
    assert_eq!(combination["teardown_error"], error);

    let xml = junit::render("4a4abc57", &[failed_by_teardown()], true, None, None, None);
    assert!(
        xml.contains(&format!("message=\"teardown: {error}\"")),
        "{xml}"
    );

    let context = RunContext {
        elapsed: None,
        parallel: 1,
        shard: None,
        release: None,
        facts: None,
        operators: None,
    };
    let markdown = markdown::render(&[failed_by_teardown()], None, &context);
    assert!(
        markdown.contains("Every task passed, and teardown failed:"),
        "{markdown}"
    );
}

/// A value carried from an earlier task is the first suspect when the task reading it fails.
#[test]
fn a_failed_task_keeps_the_values_it_read_and_where_from() {
    let mut report = RunReport::new("nifi-upgrade", Path::new("tests"), false);
    report.plan(0, dims());
    report.observe(0, &started("check-flow-files"));
    report.observe(
        0,
        &Event::ValueCarried {
            task_id: "check-flow-files".to_string(),
            name: "queued_before".to_string(),
            value: Some("1342".to_string()),
            from_task: "queue-flow-files".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "check-flow-files".to_string(),
            error: "check command exited with code 1".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(10));

    let rendered = report.render(&Style::plain(), true, true);
    assert!(
        rendered.contains("read queued_before = 1342 from task queue-flow-files"),
        "{rendered}"
    );
}

/// A failed `http:` step keeps what its request got: the status and the start of the body, or how
/// it got none.
#[test]
fn a_failed_tasks_http_answer_is_kept() {
    let mut report = RunReport::new("opa-smoke", Path::new("tests"), false);
    report.plan(0, dims());
    report.observe(0, &started("decide"));
    report.observe(
        0,
        &Event::HttpAnswered {
            task_id: "decide".to_string(),
            control: false,
            method: "POST".to_string(),
            url: "http://opa:8081/v1/data/test/allow".to_string(),
            answer: jig_core::events::HttpAnswer::Status {
                code: 200,
                body: "{\"result\":false}".to_string(),
            },
        },
    );
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "decide".to_string(),
            error: "Response to POST ...".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(5));
    let rendered = report.render(&Style::plain(), false, true);
    assert!(
        rendered.contains("POST http://opa:8081/v1/data/test/allow: HTTP 200"),
        "{rendered}"
    );
    assert!(rendered.contains("body | {\"result\":false}"), "{rendered}");
}

/// A failed `log:` step keeps which containers it read, and how much of each.
#[test]
fn a_failed_tasks_log_reads_are_kept() {
    let mut report = RunReport::new("opa-logging", Path::new("tests"), false);
    report.plan(0, dims());
    report.observe(0, &started("logs"));
    report.observe(
        0,
        &Event::LogRead {
            task_id: "logs".to_string(),
            pod: "opa-0".to_string(),
            container: "opa".to_string(),
            lines: 4182,
            cut: true,
        },
    );
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "logs".to_string(),
            error: "log of opa-0/opa has a line containing \"decision_id\"".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(5));
    let rendered = report.render(&Style::plain(), false, true);
    assert!(
        rendered.contains("log of opa-0/opa: 4182 lines read, cut at 16 MiB"),
        "{rendered}"
    );
}

/// A kept namespace has seen the operator run again since the failure, and the report says so.
#[test]
fn a_failed_task_keeps_the_operator_it_stopped_and_restored() {
    let mut report = RunReport::new("restarter", Path::new("tests"), false);
    report.plan(0, dims());
    report.observe(0, &started("scale"));
    report.observe(
        0,
        &Event::OperatorStopped {
            task_id: "scale".to_string(),
            operator: "commons-operator".to_string(),
            namespace: "stackable-operators".to_string(),
            deployment: "commons-operator-deployment".to_string(),
            replicas: 1,
        },
    );
    report.observe(
        0,
        &Event::OperatorStarted {
            task_id: "scale".to_string(),
            operator: "commons-operator".to_string(),
            namespace: "stackable-operators".to_string(),
            deployment: "commons-operator-deployment".to_string(),
            replicas: 1,
            restored_after: Some("failed".to_string()),
            changed: None,
            waited: true,
        },
    );
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "scale".to_string(),
            error: "assertion never matched".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(5));

    let rendered = report.render(&Style::plain(), false, true);
    assert!(
        rendered.contains("stopped commons-operator (1 → 0 replicas)"),
        "{rendered}"
    );
    assert!(
        rendered.contains("restored commons-operator (1 replica) after the task failed"),
        "{rendered}"
    );
}

/// Kept together, so the delete hint names every one of them.
#[test]
fn a_kept_failure_names_each_of_the_case_s_namespaces() {
    let mut report = RunReport::new("zk-smoke", Path::new("tests"), false);
    report.plan(0, dims());
    report.observe(
        0,
        &Event::ScenarioStarted {
            name: "zk-smoke".to_string(),
            namespace: "jig-zk-smoke-1".to_string(),
        },
    );
    report.observe(
        0,
        &Event::NamespaceCreated {
            name: "tenant".to_string(),
            namespace: "jig-zk-smoke-1-tenant".to_string(),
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

    let rendered = report.render(&Style::plain(), true, false);
    assert!(
        rendered.contains("kubectl delete ns jig-zk-smoke-1 jig-zk-smoke-1-tenant"),
        "{rendered}"
    );
    assert!(
        rendered.contains("jig-zk-smoke-1-tenant  (tenant)"),
        "{rendered}"
    );
}

/// A failed task keeps its control's command line, who it ran as, and what it wrote.
#[test]
fn a_failed_tasks_control_is_kept() {
    let mut report = RunReport::new("zk", Path::new("tests"), false);
    report.plan(0, dims());
    report.observe(0, &started("plaintext"));
    report.observe(
        0,
        &Event::ControlRan {
            task_id: "plaintext".to_string(),
            command: "zkcli.sh 'tls' (in zk-0)".to_string(),
            account: Some("tenant/owner".to_string()),
            exit_code: 1,
            stdout: String::new(),
            stderr: "Connection refused".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "plaintext".to_string(),
            error: "control 'zkcli.sh' exited with code 1".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(5));
    let rendered = report.render(&Style::plain(), false, true);
    for expected in [
        "control as tenant/owner: $ zkcli.sh 'tls' (in zk-0)",
        "control exited 1",
        "err | Connection refused",
    ] {
        assert!(rendered.contains(expected), "{expected}: {rendered}");
    }
}
