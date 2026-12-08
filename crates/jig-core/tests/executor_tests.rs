use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{
        CheckStep, Config, ManifestsStep, RunConfig, RunStep, Scenario, Step, Task, TeardownPolicy,
    },
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::{KindRef, MockReactor, Remaining, RemainingObject, Stdin},
    teardown::{MAX_REMAINING, REMAINING_TIME_LIMIT},
};
use tokio::sync::mpsc;

fn manifests_step(path: &str) -> Step {
    Step::Manifests(ManifestsStep {
        path: path.to_string(),
        timeout: None,
        remains: None,
        rejected: None,
        service_account: None,
    })
}

fn manifests_step_remaining(path: &str, remains: Duration) -> Step {
    Step::Manifests(ManifestsStep {
        path: path.to_string(),
        timeout: None,
        remains: Some(remains),
        rejected: None,
        service_account: None,
    })
}

fn run_step(command: &str) -> Step {
    Step::Run(RunStep {
        command: jig_core::config::Command::Shell(command.to_string()),
        timeout: None,
        rejected: None,
        service_account: None,
        control: None,
        bind: Vec::new(),
    })
}

fn check_step(command: &str) -> Step {
    Step::Check(CheckStep {
        command: jig_core::config::Command::Shell(command.to_string()),
        timeout: None,
        remains: None,
        rejected: None,
        service_account: None,
        control: None,
        bind: Vec::new(),
    })
}

fn check_step_remaining(command: &str, remains: Duration) -> Step {
    Step::Check(CheckStep {
        command: jig_core::config::Command::Shell(command.to_string()),
        timeout: None,
        remains: Some(remains),
        rejected: None,
        service_account: None,
        control: None,
        bind: Vec::new(),
    })
}

fn default_opts() -> RunOptions {
    RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    }
}

fn empty_config() -> Config {
    Config {
        operators: std::collections::BTreeMap::new(),
        teardown: None,
        consts: HashMap::new(),
        dimensions: HashMap::new(),
        presets: HashMap::new(),
        default_preset: None,
        namespace: jig_core::config::NamespaceConfig::default(),
        cluster_scoped: jig_core::config::ClusterScopedConfig::default(),
        unserved_kinds: jig_core::config::UnservedKindsConfig::default(),
    }
}

fn collect_events(mut rx: mpsc::UnboundedReceiver<Event>) -> Vec<Event> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

fn has_event(events: &[Event], pred: impl Fn(&Event) -> bool) -> bool {
    events.iter().any(pred)
}

#[tokio::test]
async fn executor_creates_and_deletes_namespace() {
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "empty".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::ScenarioStarted { .. }
    )));
    assert!(has_event(&events, |e| matches!(e, Event::CleanupStarted)));
    assert!(has_event(&events, |e| matches!(
        e,
        Event::CleanupCompleted { .. }
    )));
    assert!(has_event(&events, |e| matches!(
        e,
        Event::ScenarioCompleted { passed: true, .. }
    )));
}

#[tokio::test]
async fn executor_applies_manifests() {
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "setup".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("setup/rbac.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::ManifestApplying { task_id, path } if task_id == "setup" && path == "setup/rbac.yaml"
    )));
    assert!(has_event(&events, |e| matches!(
        e,
        Event::ManifestApplied { task_id, path } if task_id == "setup" && path == "setup/rbac.yaml"
    )));
}

#[tokio::test]
async fn executor_assertion_passes_immediately() {
    let reactor = MockReactor::new();
    // Pre-configure the resource that the assertion expects
    let expected: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: zookeeper-server-default\nstatus:\n  readyReplicas: 1\n  replicas: 1",
    )
    .unwrap();
    reactor.set_resource(
        "apps/v1",
        "StatefulSet",
        "zookeeper-server-default",
        expected,
    );

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("zookeeper.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::AssertionMatched { kind, name, .. } if kind == "StatefulSet" && name == "zookeeper-server-default"
    )));
}

#[tokio::test]
async fn executor_assertion_timeout() {
    let reactor = MockReactor::new();
    // Set a resource that doesn't match the assertion
    let wrong: yaml_serde::Value =
        yaml_serde::from_str("status:\n  readyReplicas: 0\n  replicas: 1").unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", wrong);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(200);
    opts.poll_interval = Duration::from_millis(50);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("zookeeper.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    assert_eq!(result.tasks_failed, 1);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::TaskFailed { .. }
    )));
}

#[tokio::test]
async fn executor_dag_ordering() {
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![
            Task {
                id: "first".to_string(),
                needs: vec![],
                timeout: None,
                steps: vec![],
                if_condition: None,
                vars: HashMap::default(),
            },
            Task {
                id: "second".to_string(),
                needs: vec!["first".to_string()],
                timeout: None,
                steps: vec![],
                if_condition: None,
                vars: HashMap::default(),
            },
        ],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.passed);
    let events = collect_events(rx);

    // Find task started events and verify ordering
    let started: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::TaskStarted { task_id } => Some(task_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(started, vec!["first", "second"]);
}

#[tokio::test]
async fn executor_run_step() {
    let reactor = MockReactor::new();
    reactor.set_command_result("echo hello\n", 0, "hello\n", "");
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "cmd".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![run_step("echo hello\n")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::RunCompleted { exit_code: 0, .. }
    )));
}

#[tokio::test]
async fn executor_cleanup_on_success_only() {
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.cleanup = CleanupMode::OnSuccess;

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "ok".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let _ = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(e, Event::CleanupStarted)));
}

// Cleanup is deliberately outside the run's reported duration: that number is "how long the test
// took" and has to stay comparable between runs. But it was 15.3s of a 37.6s zk-smoke run, so it is
// far too large to leave unaccounted, hence its own figure.

#[tokio::test]
async fn cleanup_is_timed_separately_from_the_run() {
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, _rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.cleanup = CleanupMode::Always;

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "ok".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(
        result.cleanup_elapsed.is_some(),
        "a run that cleaned up should report how long it took"
    );
}

/// A namespace usually goes within a second of its delete, and a wait at the assertion interval
/// made teardown outlast a short test. Measured on the paused tokio clock, which the waits sleep
/// on, so the test takes no real time.
#[tokio::test(start_paused = true)]
async fn teardown_checks_the_namespace_more_often_than_the_assertion_interval() {
    let reactor = MockReactor::new();
    reactor.keep_namespace_terminating_for(2);
    let runner = Runner::new(Arc::new(reactor));
    let (tx, _rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.poll_interval = Duration::from_secs(5);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![],
        known_defect: None,
    };

    let started = tokio::time::Instant::now();
    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(
        started.elapsed() <= Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_run_that_skipped_cleanup_reports_no_cleanup_time() {
    // Distinct from "took no measurable time": with --cleanup never there is nothing to report, and
    // printing "cleanup 0.0s" would claim a teardown happened.
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, _rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.cleanup = CleanupMode::Never;

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "ok".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.cleanup_elapsed.is_none());
}

#[tokio::test]
async fn executor_no_cleanup_on_failure_with_on_success_mode() {
    let reactor = MockReactor::new();
    // Set wrong resource so assertion fails
    let wrong: yaml_serde::Value = yaml_serde::from_str("status:\n  ready: false").unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", wrong);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.cleanup = CleanupMode::OnSuccess;
    opts.timeout = Duration::from_millis(200);
    opts.poll_interval = Duration::from_millis(50);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("zookeeper.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    assert!(!has_event(&events, |e| matches!(e, Event::CleanupStarted)));
}

#[tokio::test]
async fn task_timeout_bounds_the_whole_task_not_each_assertion_document() {
    let reactor = MockReactor::new();
    // Documents become ready 150ms apart, so they must be waited for in sequence. All three take
    // 450ms, which does not fit in a 250ms task. The multiplication only shows up on documents
    // that succeed: a failing one aborts the task before the later ones are reached.
    for (name, delay_ms) in [
        ("never-ready-a", 150),
        ("never-ready-b", 300),
        ("never-ready-c", 450),
    ] {
        let ready: yaml_serde::Value = yaml_serde::from_str(&format!(
            "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: {name}\nstatus:\n  readyReplicas: 3"
        ))
        .unwrap();
        reactor.set_resource_after(
            "apps/v1",
            "StatefulSet",
            name,
            Duration::from_millis(delay_ms),
            ready,
        );
    }

    let runner = Runner::new(Arc::new(reactor));
    let (tx, _rx) = mpsc::unbounded_channel();

    let task_timeout = Duration::from_millis(250);
    let mut opts = default_opts();
    opts.timeout = task_timeout;
    opts.poll_interval = Duration::from_millis(10);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("three-asserts.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let started = std::time::Instant::now();
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();
    let elapsed = started.elapsed();

    // One deadline for the task, not one per document. A deadline recomputed per document gives
    // each a fresh 250ms, so all three complete and the task passes despite taking far longer than
    // its timeout allows.
    assert!(
        !result.passed,
        "work needing 450ms must not pass under a {task_timeout:?} task timeout"
    );
    assert!(
        elapsed < task_timeout * 2,
        "a task with a {task_timeout:?} timeout ran for {elapsed:?}"
    );
}

#[tokio::test]
async fn run_step_is_bounded_by_the_deadline() {
    let reactor = MockReactor::new();
    reactor.hang_command("sleep forever");

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(200);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "hangs".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![run_step("sleep forever")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let started = std::time::Instant::now();
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert!(
        !result.passed,
        "a hung command must fail the task, not hang jig"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "run step was not bounded: {elapsed:?}"
    );

    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(e, Event::RunFailed { .. })));
}

/// One task with one step, run under a 300ms deadline.
async fn run_under_short_deadline(reactor: MockReactor, step: Step) -> Vec<Event> {
    run_under_short_deadline_in(reactor, step, Path::new(".")).await
}

/// [`run_under_short_deadline`], failing rather than hanging when the step ignores the deadline.
async fn run_bounded(reactor: MockReactor, step: Step, case_dir: &Path) -> Vec<Event> {
    tokio::time::timeout(
        Duration::from_secs(5),
        run_under_short_deadline_in(reactor, step, case_dir),
    )
    .await
    .expect("the step must end at the task deadline, not run on past it")
}

fn task_error(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|e| match e {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the task must fail")
}

async fn run_under_short_deadline_in(
    reactor: MockReactor,
    step: Step,
    case_dir: &Path,
) -> Vec<Event> {
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();
    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(300);
    opts.poll_interval = Duration::from_millis(50);
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "slow".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![step],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            case_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("a failing step must fail its task, not the run");
    assert!(!result.passed, "a step the deadline ended must not pass");
    collect_events(rx)
}

#[tokio::test]
async fn a_helm_step_ends_at_the_task_deadline() {
    let reactor = MockReactor::new();
    reactor.hang_commands_starting_with("helm upgrade");

    let events = run_bounded(reactor, helm_step("r", "c", None, None), Path::new(".")).await;

    let error = task_error(&events);
    assert!(
        error.contains("helm release 'r' was still running at the deadline"),
        "{error}"
    );
}

fn crash_looping_hook() -> jig_core::reactor::PodTrouble {
    jig_core::reactor::PodTrouble {
        pod: "r-post-install-job-x7k2p".to_string(),
        container: "hook".to_string(),
        reason: "CrashLoopBackOff".to_string(),
        message: "back-off 20s restarting failed container".to_string(),
        exited: None,
    }
}

#[tokio::test]
async fn a_helm_step_cut_off_at_the_deadline_says_what_the_namespace_reports() {
    let reactor = MockReactor::new();
    reactor.hang_commands_starting_with("helm upgrade");
    reactor.set_unready_pods(&[crash_looping_hook()]);

    let events = run_bounded(reactor, helm_step("r", "c", None, None), Path::new(".")).await;

    let error = task_error(&events);
    let Some((_, complaints)) = error.split_once("pods that are not ready:") else {
        panic!("the namespace's complaints must follow the failure: {error}");
    };
    assert!(complaints.contains("r-post-install-job-x7k2p"), "{error}");
}

#[tokio::test]
async fn a_failed_helm_step_says_what_the_namespace_reports() {
    let reactor = MockReactor::new();
    reactor.set_command_result_for_prefix(
        "helm upgrade",
        1,
        "",
        "Error: INSTALLATION FAILED: failed post-install: 1 error occurred:\n\t* job r-post-install-job failed: BackoffLimitExceeded",
    );
    reactor.set_unready_pods(&[crash_looping_hook()]);

    let events = run_bounded(reactor, helm_step("r", "c", None, None), Path::new(".")).await;

    let error = task_error(&events);
    assert!(error.contains("BackoffLimitExceeded"), "{error}");
    let Some((_, complaints)) = error.split_once("pods that are not ready:") else {
        panic!("the namespace's complaints must follow the failure: {error}");
    };
    assert!(complaints.contains("r-post-install-job-x7k2p"), "{error}");
}

/// The failure is already known, so an API server that stopped answering costs its explanation and
/// not minutes of the run.
#[tokio::test(start_paused = true)]
async fn a_failure_is_reported_when_the_cluster_does_not_answer_what_it_reports() {
    let reactor = MockReactor::new();
    reactor.set_command_result_for_prefix("helm upgrade", 1, "", "Error: INSTALLATION FAILED");
    reactor.hang_cluster_reads();

    let events = tokio::time::timeout(
        Duration::from_mins(1),
        run_under_short_deadline_in(reactor, helm_step("r", "c", None, None), Path::new(".")),
    )
    .await
    .expect("reading what the cluster reports must be bounded");

    let error = task_error(&events);
    assert!(error.contains("INSTALLATION FAILED"), "{error}");
    assert!(
        error.contains("could not read pods: no answer within"),
        "{error}"
    );
    assert!(
        error.contains("could not read cluster events: no answer within"),
        "{error}"
    );
}

#[tokio::test]
async fn a_patch_step_ends_at_the_task_deadline() {
    let reactor = MockReactor::new();
    reactor.hang_patches();
    let body = yaml_serde::from_str(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: cm\ndata:\n  a: b\n",
    )
    .unwrap();
    let step = Step::Patch(jig_core::config::PatchStep {
        body,
        timeout: None,
        rejected: None,
        service_account: None,
        status: false,
    });

    let events = run_bounded(reactor, step, Path::new(".")).await;

    let error = task_error(&events);
    assert!(error.contains("patching ConfigMap/cm timed out"), "{error}");
}

fn program_step() -> Step {
    Step::Run(jig_core::config::RunStep {
        command: jig_core::config::Command::Program(jig_core::config::ProgramSpec {
            program: "check script.sh".to_string(),
            pod: "pod".to_string(),
            container: None,
            args: vec![],
        }),
        timeout: None,
        rejected: None,
        service_account: None,
        control: None,
        bind: Vec::new(),
    })
}

#[tokio::test]
async fn copying_a_program_into_its_pod_ends_at_the_task_deadline() {
    let reactor = MockReactor::new();
    reactor.hang_commands_starting_with("kubectl cp");

    let events = run_bounded(
        reactor,
        program_step(),
        Path::new("tests/fixtures/spaced path/tests/smoke"),
    )
    .await;

    let error = task_error(&events);
    assert!(
        error
            .contains("could not copy check script.sh into pod: was still running at the deadline"),
        "{error}"
    );
}

#[tokio::test]
async fn probing_a_program_pod_for_a_shell_ends_at_the_task_deadline() {
    let reactor = MockReactor::new();
    reactor.pass_unknown_commands();
    reactor.hang_commands_starting_with("kubectl exec");

    let events = run_bounded(
        reactor,
        program_step(),
        Path::new("tests/fixtures/spaced path/tests/smoke"),
    )
    .await;

    let error = task_error(&events);
    assert!(
        error.contains("could not start check script.sh in pod: was still running at the deadline"),
        "{error}"
    );
}

/// With no attempt finished, the one the deadline ended is all there is to report, so blank
/// streams would read as a program that printed nothing.
#[tokio::test]
async fn a_check_whose_only_attempt_the_deadline_ends_says_so_with_its_output() {
    let reactor = MockReactor::new();
    reactor.hang_command_printing("connect", "connecting to 9084\n", "no answer yet\n");

    let events = run_under_short_deadline(reactor, check_step("connect")).await;
    let (error, stdout, stderr) = events
        .iter()
        .find_map(|e| match e {
            Event::CheckFailed {
                error,
                stdout,
                stderr,
                ..
            } => Some((error.clone(), stdout.clone(), stderr.clone())),
            _ => None,
        })
        .expect("the check must fail");
    assert!(
        error.contains("did not finish: the deadline ended its only attempt after"),
        "{error}"
    );
    assert_eq!(stdout, "connecting to 9084\n");
    assert_eq!(stderr, "no answer yet\n");
}

/// A `|` block quoted whole puts its later lines, and the closing quote, at column 0 of whatever
/// prints the error.
#[tokio::test]
async fn a_multi_line_check_is_quoted_by_its_first_line() {
    let script = "echo connecting\necho waiting >&2\nsleep 600\n";
    let reactor = MockReactor::new();
    reactor.hang_command_printing(script, "connecting\n", "");

    let events = run_under_short_deadline(reactor, check_step(script)).await;
    let error = task_error(&events);

    assert!(
        error.starts_with("check command 'echo connecting …' did not finish"),
        "{error}"
    );
    assert!(!error.contains("sleep 600"), "{error}");
}

#[tokio::test]
async fn a_check_cut_off_after_a_finished_attempt_reports_the_finished_one() {
    let reactor = MockReactor::new();
    reactor.set_command_result("connect", 2, "", "connection refused\n");
    reactor.hang_command_after("connect", 1);

    let events = run_under_short_deadline(reactor, check_step("connect")).await;
    let (error, stderr) = events
        .iter()
        .find_map(|e| match e {
            Event::CheckFailed { error, stderr, .. } => Some((error.clone(), stderr.clone())),
            _ => None,
        })
        .expect("the check must fail");
    assert!(
        error.contains("the deadline ended the attempt in progress after")
            && error.contains("The one before it exited with code 2"),
        "{error}"
    );
    assert_eq!(stderr, "connection refused\n");
}

#[tokio::test]
async fn a_run_step_the_deadline_ends_reports_what_it_wrote() {
    let reactor = MockReactor::new();
    reactor.hang_command_printing("install", "step 1 of 3\n", "");

    let events = run_under_short_deadline(reactor, run_step("install")).await;
    let (error, stdout) = events
        .iter()
        .find_map(|e| match e {
            Event::RunFailed { error, stdout, .. } => Some((error.clone(), stdout.clone())),
            _ => None,
        })
        .expect("the run must fail");
    assert!(
        error.contains("command 'install' was still running at the deadline, which ended it after"),
        "{error}"
    );
    assert_eq!(stdout, "step 1 of 3\n");
}

#[tokio::test]
async fn check_step_retries_until_the_command_succeeds() {
    let reactor = MockReactor::new();
    // Fails the first two attempts, like a health check right after a deploy.
    reactor.fail_command_times("check-zk", 2);
    reactor.set_command_result("check-zk", 0, "ok", "");

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_secs(5);
    opts.poll_interval = Duration::from_millis(10);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "verify".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![check_step("check-zk")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(
        result.passed,
        "check: must retry, not fail on the first attempt"
    );
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::CheckPassed { .. }
    )));
}

#[tokio::test]
async fn check_step_fails_when_the_deadline_passes() {
    let reactor = MockReactor::new();
    reactor.fail_command_times("never-ok", usize::MAX);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(150);
    opts.poll_interval = Duration::from_millis(20);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "verify".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![check_step("never-ok")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    // The failure must say why the command failed, not only that it timed out. The command's own
    // output is now carried structurally rather than stringified into the error.
    assert!(has_event(&events, |e| matches!(
        e,
        Event::CheckFailed { error, stderr, .. }
            if error.contains("exited with code 1") && stderr.contains("not ready yet")
    )));
}

#[tokio::test]
async fn run_step_captures_output_when_it_succeeds() {
    let reactor = MockReactor::new();
    reactor.set_command_result("echo hi", 0, "namespace/jig-x patched\n", "a warning\n");

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![run_step("echo hi")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    // A passing command's stdout and stderr are reported too, not only its exit code.
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::RunCompleted { stdout, stderr, .. }
            if stdout.contains("patched") && stderr.contains("a warning")
    )));
}

#[tokio::test]
async fn run_step_captures_output_when_it_fails() {
    let reactor = MockReactor::new();
    reactor.set_command_result("boom", 3, "partial output\n", "it broke\n");

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![run_step("boom")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::RunFailed { stdout, stderr, .. }
            if stdout.contains("partial output") && stderr.contains("it broke")
    )));
}

const TRACEBACK: &str = "Traceback (most recent call last):\n  File \"check.py\", line 3, in \
                         <module>\nAssertionError: No events were sent\n\n";

// The first line of a task's error is all the end-of-run table and a JUnit message show of it.
#[tokio::test]
async fn a_failed_run_step_names_its_last_stderr_line_and_leaves_the_rest_to_its_output() {
    let reactor = MockReactor::new();
    reactor.set_command_result("check", 1, "checking\n", TRACEBACK);

    let events = run_under_short_deadline(reactor, run_step("check")).await;
    let error = task_error(&events);
    assert_eq!(
        error,
        "command exited with code 1: AssertionError: No events were sent"
    );
    assert!(has_event(&events, |e| matches!(
        e,
        Event::RunFailed { stderr, .. } if stderr == TRACEBACK
    )));
}

#[tokio::test]
async fn a_failed_check_skips_the_exit_code_line_kubectl_exec_appends() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        "check",
        1,
        "",
        &format!("{TRACEBACK}command terminated with exit code 1\n"),
    );

    let events = run_under_short_deadline(reactor, check_step("check")).await;
    assert_eq!(
        task_error(&events),
        "exited with code 1: AssertionError: No events were sent"
    );
}

#[tokio::test]
async fn a_failed_check_skips_the_stack_trace_a_java_client_ends_with() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        "check",
        1,
        "",
        "Exception in thread \"main\" java.lang.RuntimeException: core-site.xml not found\n\
         \tat org.apache.hadoop.conf.Configuration.loadResource(Configuration.java:3108)\n\
         \tat org.apache.hadoop.fs.FsShell.main(FsShell.java:390)\n\
         \t... 3 more\n\
         command terminated with exit code 1\n",
    );

    let events = run_under_short_deadline(reactor, check_step("check")).await;
    assert_eq!(
        task_error(&events),
        "exited with code 1: Exception in thread \"main\" java.lang.RuntimeException: \
         core-site.xml not found"
    );
}

#[tokio::test]
async fn a_failed_command_with_nothing_on_stderr_names_only_its_exit_code() {
    let reactor = MockReactor::new();
    reactor.set_command_result("check", 2, "everything is fine\n", "\n");

    let events = run_under_short_deadline(reactor, run_step("check")).await;
    assert_eq!(task_error(&events), "command exited with code 2");
}

#[tokio::test]
async fn check_step_captures_output_of_the_attempt_that_passed() {
    let reactor = MockReactor::new();
    reactor.fail_command_times("check-zk", 1);
    reactor.set_command_result("check-zk", 0, "Test successful!\n", "");

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.poll_interval = Duration::from_millis(10);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "verify".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![check_step("check-zk")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::CheckPassed { stdout, .. } if stdout.contains("Test successful!")
    )));
}

#[tokio::test]
async fn absent_assertion_passes_when_the_resource_is_gone() {
    let reactor = MockReactor::new();
    // Nothing registered, so the StatefulSet does not exist.
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "removed".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("absent.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::AssertionMatched { name, .. } if name == "test-zk-server-secondary"
    )));
}

#[tokio::test]
async fn absent_assertion_fails_while_the_resource_still_exists() {
    let reactor = MockReactor::new();
    let still_there: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: test-zk-server-secondary",
    )
    .unwrap();
    reactor.set_resource(
        "apps/v1",
        "StatefulSet",
        "test-zk-server-secondary",
        still_there,
    );

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(150);
    opts.poll_interval = Duration::from_millis(20);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "removed".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("absent.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::AssertionFailed { diff, .. } if diff.contains("still exists")
    )));
}

/// Assertions are read from the run's namespace only. Read there, this one would pass without
/// having looked where it says.
#[tokio::test]
async fn an_assertion_declaring_another_namespace_fails_the_task() {
    let runner = Runner::new(Arc::new(MockReactor::new()));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "removed".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("absent-elsewhere.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::TaskFailed { error, .. } if error.contains("declares namespace 'somewhere-else'")
    )));
    assert!(!has_event(&events, |e| matches!(
        e,
        Event::AssertionPolling { .. }
    )));
}

/// A cluster-scoped object has no namespace to match, so even the run's own would never match.
#[tokio::test]
async fn an_assertion_declaring_a_namespace_on_a_cluster_scoped_kind_fails_the_task() {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("cluster-scoped-namespace.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::TaskFailed { error, .. }
            if error.contains("AuthenticationClass is cluster-scoped and has none. Remove metadata.namespace")
                && !error.contains("set it to")
    )));
}

#[tokio::test]
async fn cleanup_tears_down_in_order_before_deleting_the_namespace() {
    let zk = KindRef::new("zookeeper.stackable.tech/v1alpha1", "ZookeeperCluster");
    let sts = KindRef::new("apps/v1", "StatefulSet");

    let reactor = MockReactor::new();
    reactor.set_discoverable_kinds(std::slice::from_ref(&zk));
    reactor.add_object(&zk, "test-zk", &[]);
    reactor.add_owned_object(
        &sts,
        "test-zk-server",
        &[("stackable.tech/vendor", "Stackable")],
        (&zk, "test-zk"),
    );

    let reactor = Arc::new(reactor);
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "noop".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.passed);
    // Cleanup must not be a bare delete_namespace: the CRs go first, so the StatefulSet
    // controller cannot recreate pods while the namespace is terminating.
    assert!(
        reactor.live_objects(&zk).is_empty(),
        "cleanup should have deleted the Stackable CRs first"
    );
    let log = reactor.teardown_log();
    assert!(
        log.len() > 1 && log.last().map(String::as_str) == Some("delete_namespace"),
        "namespace delete must come last, got: {log:#?}"
    );
}

#[tokio::test]
async fn cleanup_deletes_applied_resources_in_reverse_order() {
    let reactor = Arc::new(MockReactor::new());
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    // setup/rbac.yaml applies a ServiceAccount then a RoleBinding that references it.
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "setup".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("setup/rbac.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let deletes: Vec<String> = reactor
        .teardown_log()
        .into_iter()
        .filter(|entry| entry.starts_with("delete "))
        .collect();

    assert!(
        deletes.len() >= 2,
        "cleanup should delete what the run applied, got: {deletes:#?}"
    );

    let applied_order: Vec<String> = reactor
        .applied_resources()
        .iter()
        .filter_map(|r| {
            r.get("metadata")
                .and_then(|m| m.get("name"))
                .and_then(|n| n.as_str())
                .map(String::from)
        })
        .collect();
    let first_applied = applied_order
        .first()
        .expect("something must have been applied");

    assert!(
        deletes
            .last()
            .is_some_and(|last| last.contains(first_applied)),
        "the first resource applied must be the last deleted. applied: {applied_order:?}, \
         deletes: {deletes:?}"
    );
}

/// Runs a case with one empty task against a namespace whose delete fails, under `policy` from
/// `jig.yaml` and `case_policy` from the case, and returns the result and the events.
async fn run_with_failing_teardown(
    policy: Option<TeardownPolicy>,
    case_policy: Option<TeardownPolicy>,
) -> (jig_core::executor::RunResult, Vec<Event>) {
    let reactor = MockReactor::new();
    reactor.fail_namespace_deletion("namespace stuck in Terminating");

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: case_policy,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "noop".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };
    let config = Config {
        operators: std::collections::BTreeMap::new(),
        teardown: policy,
        ..empty_config()
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config.clone()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("a failed teardown is reported, not returned");
    (result, collect_events(rx))
}

#[tokio::test]
async fn a_failed_teardown_fails_a_combination_whose_tasks_passed() {
    let (result, events) = run_with_failing_teardown(None, None).await;

    assert!(!result.passed, "teardown is part of the test by default");
    assert_eq!(result.tasks_failed, 0);
    assert!(
        has_event(&events, |e| matches!(
            e,
            Event::CleanupFailed {
                terminating: None,
                ..
            }
        )),
        "a failed namespace deletion must be reported, not discarded, and the namespace is not \
         terminating"
    );
    assert!(
        !has_event(&events, |e| matches!(e, Event::CleanupCompleted { .. })),
        "cleanup must not report success when the delete failed"
    );
    assert!(has_event(&events, |e| matches!(
        e,
        Event::ScenarioCompleted { passed: false, .. }
    )));
}

#[tokio::test]
async fn best_effort_teardown_keeps_the_verdict_of_the_tasks() {
    let (result, events) = run_with_failing_teardown(Some(TeardownPolicy::BestEffort), None).await;

    assert!(result.passed);
    assert!(
        has_event(&events, |e| matches!(e, Event::CleanupFailed { .. })),
        "the failure is still reported"
    );
}

#[tokio::test]
async fn the_case_overrides_the_suite_teardown_policy() {
    let (result, _) = run_with_failing_teardown(
        Some(TeardownPolicy::BestEffort),
        Some(TeardownPolicy::MustSucceed),
    )
    .await;
    assert!(!result.passed);

    let (result, _) = run_with_failing_teardown(
        Some(TeardownPolicy::MustSucceed),
        Some(TeardownPolicy::BestEffort),
    )
    .await;
    assert!(result.passed);
}

/// Another delete does nothing for a namespace that is already terminating, so the report has to
/// tell it apart from one teardown never deleted.
#[tokio::test]
async fn a_namespace_still_terminating_after_teardown_is_reported_with_what_holds_it() {
    let reactor = MockReactor::new();
    reactor.keep_namespace_terminating();
    reactor.set_namespace_conditions(&[(
        "NamespaceFinalizersRemaining",
        "Some content in the namespace has finalizers remaining: example.com/hold in 1 resource instances",
    )]);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "noop".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };
    let opts = RunOptions {
        pause_on_failure: None,
        cleanup_timeout: Duration::from_millis(200),
        ..default_opts()
    };

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let events = collect_events(rx);
    let terminating = events.iter().find_map(|e| match e {
        Event::CleanupFailed { terminating, .. } => Some(terminating.clone()),
        _ => None,
    });
    let conditions = terminating
        .expect("the teardown that timed out must be reported")
        .expect("the namespace was deleted, so it is terminating");
    assert_eq!(
        conditions
            .iter()
            .map(|c| c.condition.as_str())
            .collect::<Vec<_>>(),
        ["NamespaceFinalizersRemaining"]
    );
}

/// Runs a case with nothing in it against a namespace that never finishes terminating, and returns
/// what the `CleanupFailed` said was left in it.
async fn remaining_after_stuck_teardown(reactor: MockReactor) -> Remaining {
    reactor.keep_namespace_terminating();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "noop".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };
    let opts = RunOptions {
        pause_on_failure: None,
        cleanup_timeout: Duration::from_millis(200),
        ..default_opts()
    };
    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("a stuck teardown does not fail the scenario");
    collect_events(rx)
        .into_iter()
        .find_map(|e| match e {
            Event::CleanupFailed { remaining, .. } => Some(remaining),
            _ => None,
        })
        .expect("the teardown that timed out must be reported")
        .expect("the namespace was deleted, so what is left in it was listed")
}

fn held(kind: &str, name: &str, finalizer: &str) -> RemainingObject {
    RemainingObject {
        kind: kind.to_string(),
        name: name.to_string(),
        finalizers: vec![finalizer.to_string()],
        deletion_timestamp: Some("2026-11-24T10:00:00Z".to_string()),
    }
}

/// The conditions name a finalizer and a count, never the object, so the object is what tells the
/// reader which controller failed to remove it.
#[tokio::test]
async fn a_namespace_still_terminating_after_teardown_lists_what_is_left_in_it() {
    let reactor = MockReactor::new();
    let left = Remaining {
        objects: vec![held("KafkaTopic", "orders", "kafka.stackable.tech/topic")],
        total: 1,
        problems: vec![],
    };
    reactor.set_remaining(Duration::ZERO, Ok(left.clone()));

    assert_eq!(remaining_after_stuck_teardown(reactor).await, left);
}

#[tokio::test]
async fn the_objects_left_in_a_stuck_namespace_are_cut_but_counted() {
    let reactor = MockReactor::new();
    let objects: Vec<RemainingObject> = (0..MAX_REMAINING + 10)
        .map(|i| held("ConfigMap", &format!("cm-{i}"), "example.com/hold"))
        .collect();
    reactor.set_remaining(
        Duration::ZERO,
        Ok(Remaining {
            total: objects.len(),
            objects,
            problems: vec![],
        }),
    );

    let remaining = remaining_after_stuck_teardown(reactor).await;
    assert_eq!(remaining.objects.len(), MAX_REMAINING);
    assert_eq!(remaining.total, MAX_REMAINING + 10);
}

/// Listing is one request per kind the cluster serves, after teardown has used its timeout, so a
/// slow API server must not hold the run.
#[tokio::test(start_paused = true)]
async fn listing_what_is_left_in_a_stuck_namespace_gives_up_at_its_time_limit() {
    let reactor = MockReactor::new();
    reactor.set_remaining(
        REMAINING_TIME_LIMIT * 6,
        Ok(Remaining {
            objects: vec![held("ConfigMap", "late", "example.com/hold")],
            total: 1,
            problems: vec![],
        }),
    );

    let remaining = remaining_after_stuck_teardown(reactor).await;
    assert!(remaining.objects.is_empty());
    assert_eq!(remaining.problems.len(), 1, "{:?}", remaining.problems);
    assert!(
        remaining.problems[0].starts_with("listing what is left in jig-test-")
            && remaining.problems[0].ends_with("took longer than 10s"),
        "{:?}",
        remaining.problems
    );
}

#[tokio::test]
async fn a_failed_listing_of_a_stuck_namespace_is_reported_not_dropped() {
    let reactor = MockReactor::new();
    reactor.set_remaining(Duration::ZERO, Err("failed to run API discovery: refused"));

    let remaining = remaining_after_stuck_teardown(reactor).await;
    assert!(remaining.objects.is_empty());
    assert_eq!(remaining.problems, ["failed to run API discovery: refused"]);
}

#[tokio::test]
async fn executor_fail_fast_does_not_run_remaining_independent_tasks() {
    let reactor = MockReactor::new();
    // No resources configured, so assertions will fail
    let wrong: yaml_serde::Value = yaml_serde::from_str("status:\n  ready: false").unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", wrong);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.fail_fast = true;
    opts.timeout = Duration::from_millis(200);
    opts.poll_interval = Duration::from_millis(50);

    // Unblocked tasks run in declaration order, so the failing one is declared first and the
    // independent one is still pending when fail-fast kicks in. Order is the point of the test, so
    // it is stated here rather than left to how the ids happen to sort.
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![
            Task {
                id: "aaa-fails".to_string(),
                needs: vec![],
                timeout: None,
                steps: vec![manifests_step("zookeeper.yaml")],
                if_condition: None,
                vars: HashMap::default(),
            },
            Task {
                id: "zzz-independent".to_string(),
                needs: vec![],
                timeout: None,
                steps: vec![],
                if_condition: None,
                vars: HashMap::default(),
            },
        ],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    assert!(result.tasks_failed >= 1);

    let events = collect_events(rx);
    assert!(
        !has_event(&events, |e| matches!(
            e,
            Event::TaskStarted { task_id } if task_id == "zzz-independent"
        )),
        "fail_fast must stop the scenario, but 'zzz-independent' still ran"
    );
}

// Kubernetes already knows why a namespace is not converging. A StatefulSet assertion that times
// out reports that reason next to the field diff, because teardown is about to delete the namespace
// where `kubectl get events` would find it.

#[tokio::test]
async fn a_failed_assertion_reports_what_the_cluster_was_complaining_about() {
    let reactor = MockReactor::new();
    let wrong: yaml_serde::Value = yaml_serde::from_str("status:\n  readyReplicas: 0").unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", wrong);
    reactor.set_warning_events(&[jig_core::reactor::ClusterEvent {
        event_type: "Warning".to_string(),
        reason: "Failed".to_string(),
        object: "Pod/zookeeper-server-default-0".to_string(),
        message: "Failed to pull image \"zookeeper:9.9.9\": not found".to_string(),
        count: 12,
        age: Some(Duration::ZERO),
    }]);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(200);
    opts.poll_interval = Duration::from_millis(50);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("zookeeper.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    let reported = events
        .iter()
        .filter_map(|e| match e {
            Event::AssertionFailed { diff, .. } => Some(diff.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        reported.contains("Failed to pull image"),
        "the cluster's own complaint should be in the failure: {reported}"
    );
    assert!(
        reported.contains("Pod/zookeeper-server-default-0"),
        "and it should say which object: {reported}"
    );
    assert!(
        reported.contains("x12"),
        "a repeat count is a signal on its own: {reported}"
    );
}

// --- `remains:` --------------------------------------------------------------------------------
//
// The reason this exists at all: every other assertion here proves a state was *reached*, which
// cannot express "the operator did not act". Trino and ZooKeeper both ship a pause test that
// asserts a value the previous step already made true, so it matches on the first poll and an
// operator ignoring the pause passes.

#[tokio::test]
async fn a_claim_that_stays_true_survives_its_remains_window() {
    let reactor = MockReactor::new();
    let matching: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: zookeeper-server-default\nstatus:\n  readyReplicas: 1\n  replicas: 1",
    )
    .unwrap();
    reactor.set_resource(
        "apps/v1",
        "StatefulSet",
        "zookeeper-server-default",
        matching,
    );

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.poll_interval = Duration::from_millis(20);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step_remaining(
                "zookeeper.yaml",
                Duration::from_millis(120),
            )],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.passed);
    let events = collect_events(rx);
    // Both events matter on a green run: without `Held` there is no way to tell the window
    // happened from `remains:` being silently ignored.
    assert!(has_event(&events, |e| matches!(e, Event::Holding { .. })));
    assert!(has_event(&events, |e| matches!(e, Event::Held { .. })));
}

#[tokio::test]
async fn a_claim_that_stops_being_true_fails_inside_its_remains_window() {
    let reactor = MockReactor::new();
    let matching: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: zookeeper-server-default\nstatus:\n  readyReplicas: 1\n  replicas: 1",
    )
    .unwrap();
    reactor.set_resource(
        "apps/v1",
        "StatefulSet",
        "zookeeper-server-default",
        matching,
    );

    // Matches when the assertion is first made, then goes wrong 60ms in. This is the operator
    // scaling back up despite the pause, and *no* poll-until-true assertion can see it.
    let scaled_up: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: zookeeper-server-default\nstatus:\n  readyReplicas: 3\n  replicas: 3",
    )
    .unwrap();
    reactor.change_resource_after(
        "apps/v1",
        "StatefulSet",
        "zookeeper-server-default",
        Duration::from_millis(60),
        scaled_up,
    );

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.poll_interval = Duration::from_millis(20);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step_remaining(
                "zookeeper.yaml",
                Duration::from_millis(400),
            )],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    // It matched first, otherwise this would be an ordinary assertion failure and would prove
    // nothing about the window.
    assert!(has_event(&events, |e| matches!(
        e,
        Event::AssertionMatched { .. }
    )));
    assert!(has_event(&events, |e| matches!(e, Event::Holding { .. })));
    assert!(!has_event(&events, |e| matches!(e, Event::Held { .. })));

    let failure = events
        .iter()
        .find_map(|e| match e {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the task must have failed");
    assert!(
        failure.contains("stopped matching"),
        "the failure has to say the claim went wrong rather than never arrived: {failure}"
    );
}

#[tokio::test]
async fn running_out_of_task_deadline_mid_window_is_a_failure() {
    let reactor = MockReactor::new();
    let matching: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: zookeeper-server-default\nstatus:\n  readyReplicas: 1\n  replicas: 1",
    )
    .unwrap();
    reactor.set_resource(
        "apps/v1",
        "StatefulSet",
        "zookeeper-server-default",
        matching,
    );

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.poll_interval = Duration::from_millis(20);
    // Deliberately shorter than the window below.
    opts.timeout = Duration::from_millis(100);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step_remaining(
                "zookeeper.yaml",
                Duration::from_secs(5),
            )],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            test_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    // Asking for five seconds of evidence and accepting a tenth of one is how an assertion goes
    // quietly vacuous, which is the thing `remains:` exists to remove.
    assert!(!result.passed);
    let events = collect_events(rx);
    let failure = events
        .iter()
        .find_map(|e| match e {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the task must have failed");
    assert!(
        failure.contains("deadline"),
        "the failure should point at the task timeout, not at the claim: {failure}"
    );
}

#[tokio::test]
async fn a_check_command_must_keep_passing_for_its_remains_window() {
    let reactor = MockReactor::new();
    // Two successful runs, then it starts failing: the check passes, the window opens, and the
    // thing it was checking goes wrong underneath it.
    reactor.set_command_result("check-it", 0, "ok", "");
    reactor.fail_command_after("check-it", 2);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.poll_interval = Duration::from_millis(20);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![check_step_remaining("check-it", Duration::from_millis(300))],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(e, Event::Holding { .. })));
    assert!(!has_event(&events, |e| matches!(e, Event::Held { .. })));
}

/// The report has to show what the command said when it failed, not what it said when it passed.
#[tokio::test]
async fn a_check_failing_in_its_remains_window_reports_the_failing_output() {
    let reactor = MockReactor::new();
    reactor.set_command_result("check-it", 0, "ok", "");
    reactor.fail_command_after("check-it", 2);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.poll_interval = Duration::from_millis(20);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![check_step_remaining("check-it", Duration::from_millis(300))],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let (stdout, stderr) = collect_events(rx)
        .into_iter()
        .find_map(|e| match e {
            Event::CheckFailed { stdout, stderr, .. } => Some((stdout, stderr)),
            _ => None,
        })
        .expect("the check must fail in its window");
    assert_eq!(stdout, "");
    assert_eq!(stderr, "mock: check-it stopped passing");
}

/// The scenario every diagnostics test wants: one assertion that can never match, so the failure
/// arrives at the deadline the way a real one does.
async fn failure_diagnostics(reactor: MockReactor) -> String {
    let wrong: yaml_serde::Value =
        yaml_serde::from_str("status:\n  readyReplicas: 0").expect("the fixture must be valid");
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", wrong);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(200);
    opts.poll_interval = Duration::from_millis(50);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("zookeeper.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the fixture must be valid");

    collect_events(rx)
        .iter()
        .find_map(|e| match e {
            Event::AssertionFailed { diff, .. } => Some(diff.clone()),
            _ => None,
        })
        .expect("the assertion must have failed")
}

#[tokio::test]
async fn warnings_the_cluster_has_moved_on_from_are_not_reported_as_the_cause() {
    // An assertion only ever fails at its deadline, so a namespace that converged normally always
    // has minutes-old scheduling and readiness warnings from its own startup by then. Reporting
    // those as the cause of a field mismatch on a healthy object is what this filters out: it was
    // nine lines of recovered history above the one line that mattered.
    let reactor = MockReactor::new();
    reactor.set_warning_events(&[
        jig_core::reactor::ClusterEvent {
            event_type: "Warning".to_string(),
            reason: "FailedScheduling".to_string(),
            object: "Pod/zookeeper-server-default-0".to_string(),
            message: "waiting for the ephemeral volume controller".to_string(),
            count: 1,
            age: Some(Duration::from_mins(4)),
        },
        jig_core::reactor::ClusterEvent {
            event_type: "Warning".to_string(),
            reason: "Unhealthy".to_string(),
            object: "Pod/zookeeper-server-default-0".to_string(),
            message: "Readiness probe failed: connection refused".to_string(),
            count: 4,
            age: Some(Duration::from_mins(3)),
        },
    ]);

    let diff = failure_diagnostics(reactor).await;
    assert!(
        !diff.contains("what the cluster reported"),
        "a cluster with nothing current to say should say nothing: {diff}"
    );
}

#[tokio::test]
async fn an_undatable_warning_counts_as_stale() {
    // It cannot be shown to be current, and letting unknowns through would put the noise back.
    let reactor = MockReactor::new();
    reactor.set_warning_events(&[jig_core::reactor::ClusterEvent {
        event_type: "Warning".to_string(),
        reason: "FailedScheduling".to_string(),
        object: "Pod/zookeeper-server-default-0".to_string(),
        message: "no nodes available".to_string(),
        count: 1,
        age: None,
    }]);

    let diff = failure_diagnostics(reactor).await;
    assert!(!diff.contains("what the cluster reported"), "{diff}");
}

#[tokio::test]
async fn a_pod_that_is_still_broken_is_reported_however_old_its_events_are() {
    // The reason unready pods exist alongside events rather than instead of them: the kubelet backs
    // an image pull off to five minutes, so a pod stuck for ten has a stale last event and is very
    // much still stuck. State cannot go stale. History can.
    let reactor = MockReactor::new();
    reactor.set_warning_events(&[jig_core::reactor::ClusterEvent {
        event_type: "Warning".to_string(),
        reason: "Failed".to_string(),
        object: "Pod/zookeeper-server-default-0".to_string(),
        message: "Failed to pull image".to_string(),
        count: 9,
        age: Some(Duration::from_secs(290)),
    }]);
    reactor.set_unready_pods(&[jig_core::reactor::PodTrouble {
        pod: "zookeeper-server-default-0".to_string(),
        container: "zookeeper".to_string(),
        reason: "ImagePullBackOff".to_string(),
        message: "Back-off pulling image \"zookeeper:9.9.9\"".to_string(),
        exited: None,
    }]);

    let diff = failure_diagnostics(reactor).await;
    assert!(diff.contains("pods that are not ready"), "{diff}");
    assert!(diff.contains("ImagePullBackOff"), "{diff}");
    // The event itself is stale and stays out. The pod carries the same news, currently.
    assert!(!diff.contains("what the cluster reported"), "{diff}");
}

fn probe_warning(pod: &str, age: Duration) -> jig_core::reactor::ClusterEvent {
    jig_core::reactor::ClusterEvent {
        event_type: "Warning".to_string(),
        reason: "Unhealthy".to_string(),
        object: format!("Pod/{pod}"),
        message: "Readiness probe failed: dial tcp 10.42.0.17:2181: connect: connection refused"
            .to_string(),
        count: 20,
        age: Some(age),
    }
}

#[tokio::test]
async fn a_warning_from_before_a_pod_became_ready_is_not_reported() {
    // Recent enough for the window, but the pod has been Ready since, so the probe failures are
    // its startup and not the cause.
    let reactor = MockReactor::new();
    reactor.set_warning_events(&[probe_warning(
        "zookeeper-server-primary-0",
        Duration::from_secs(3),
    )]);
    reactor.set_ready_pods(&[("zookeeper-server-primary-0", Duration::from_secs(1))]);

    let diff = failure_diagnostics(reactor).await;
    assert!(!diff.contains("what the cluster reported"), "{diff}");
}

#[tokio::test]
async fn a_warning_about_a_pod_that_is_not_ready_is_reported() {
    // A running container failing its readiness probe has no waiting or terminated reason, so the
    // pod is in neither list and the warning is all there is to say about it.
    let reactor = MockReactor::new();
    reactor.set_warning_events(&[
        probe_warning("zookeeper-server-primary-0", Duration::from_secs(3)),
        probe_warning("zookeeper-server-primary-1", Duration::from_secs(3)),
    ]);
    reactor.set_ready_pods(&[("zookeeper-server-primary-1", Duration::from_secs(4))]);

    let diff = failure_diagnostics(reactor).await;
    assert!(diff.contains("Pod/zookeeper-server-primary-0"), "{diff}");
    assert!(
        diff.contains("Pod/zookeeper-server-primary-1"),
        "a warning after the pod became ready is current: {diff}"
    );
}

fn crash_looping(pod: &str, container: &str) -> jig_core::reactor::PodTrouble {
    jig_core::reactor::PodTrouble {
        pod: pod.to_string(),
        container: container.to_string(),
        reason: "CrashLoopBackOff".to_string(),
        message: "back-off 40s restarting failed container".to_string(),
        exited: Some(jig_core::reactor::Instance::Previous),
    }
}

#[tokio::test]
async fn a_crash_looping_container_shows_the_end_of_its_previous_log() {
    let reactor = MockReactor::new();
    reactor.set_unready_pods(&[crash_looping("zookeeper-server-default-0", "zookeeper")]);
    let log: String = (1..=12)
        .map(|n| format!("line {n}\n"))
        .chain(["\x1b[31mcannot open /config/zoo.cfg\x1b[0m\n".to_string()])
        .chain([format!("{}\n", "x".repeat(500))])
        .collect();
    reactor.set_log("zookeeper-server-default-0", "zookeeper", &log);

    let diff = failure_diagnostics(reactor).await;
    let Some((_, block)) = diff.split_once("pods that are not ready:\n") else {
        panic!("no pod list: {diff}");
    };
    let lines: Vec<&str> = block.lines().take(12).collect();
    assert_eq!(
        lines[..3],
        [
            "  Pod/zookeeper-server-default-0 (zookeeper) CrashLoopBackOff: back-off 40s restarting failed container",
            "    previous log, last 10 lines:",
            "      line 5",
        ],
        "{diff}"
    );
    assert_eq!(lines[10], "      cannot open /config/zoo.cfg", "{diff}");
    assert!(lines[11].ends_with('…'), "{diff}");
    assert!(lines[11].chars().count() < 200, "{diff}");
    assert!(!diff.contains("line 4\n"), "{diff}");
}

#[tokio::test]
async fn a_container_that_has_just_exited_shows_its_own_log() {
    let reactor = MockReactor::new();
    let mut exited = crash_looping("zookeeper-server-default-0", "zookeeper");
    exited.reason = "Error".to_string();
    exited.message = String::new();
    exited.exited = Some(jig_core::reactor::Instance::Current);
    reactor.set_unready_pods(&[exited]);
    reactor.set_log(
        "zookeeper-server-default-0",
        "zookeeper",
        "cannot open /config/zoo.cfg\n",
    );

    let diff = failure_diagnostics(reactor).await;
    assert!(
        diff.contains(
            "  Pod/zookeeper-server-default-0 (zookeeper) Error\n    log:\n      cannot open /config/zoo.cfg"
        ),
        "{diff}"
    );
}

/// A product container's shell wrapper runs under `bash -x`, and the trace of its exit fills the end
/// of the log. The end of a ZooKeeper server's log after `tickTime: abc`, as the kubelet serves it.
#[tokio::test]
async fn shell_trace_is_left_out_of_the_log_lines_shown() {
    let reactor = MockReactor::new();
    let mut exited = crash_looping("zookeeper-server-default-0", "zookeeper");
    exited.reason = "Completed".to_string();
    exited.message = "restarted 1 time".to_string();
    exited.exited = Some(jig_core::reactor::Instance::Current);
    reactor.set_unready_pods(&[exited]);
    reactor.set_log(
        "zookeeper-server-default-0",
        "zookeeper",
        "+ wait_for_termination 10\n\
         + set +e\n\
         + wait 10\n\
         + bin/zkServer.sh start-foreground /stackable/rwconfig/zoo.cfg\n\
         2026-11-18 07:34:21,093 [myid:] - ERROR [main:o.a.z.s.q.QuorumPeerMain@99] - Invalid config, exiting abnormally\n\
         org.apache.zookeeper.server.quorum.QuorumPeerConfig$ConfigException: Error processing /stackable/rwconfig/zoo.cfg\n\
         \tat org.apache.zookeeper.server.quorum.QuorumPeerConfig.parse(QuorumPeerConfig.java:198)\n\
         \tat org.apache.zookeeper.server.quorum.QuorumPeerMain.initializeAndRun(QuorumPeerMain.java:125)\n\
         \tat org.apache.zookeeper.server.quorum.QuorumPeerMain.main(QuorumPeerMain.java:91)\n\
         Caused by: java.lang.NumberFormatException: For input string: \"abc\"\n\
         \tat java.base/java.lang.NumberFormatException.forInputString(Unknown Source)\n\
         \tat java.base/java.lang.Integer.parseInt(Unknown Source)\n\
         \tat java.base/java.lang.Integer.parseInt(Unknown Source)\n\
         \tat org.apache.zookeeper.server.quorum.QuorumPeerConfig.parseProperties(QuorumPeerConfig.java:304)\n\
         \tat org.apache.zookeeper.server.quorum.QuorumPeerConfig.parse(QuorumPeerConfig.java:194)\n\
         \t... 2 common frames omitted\n\
         Invalid config, exiting abnormally\n\
         2026-11-18 07:34:21,094 [myid:] - INFO  [main:o.a.z.a.ZKAuditProvider@42] - ZooKeeper audit is disabled.\n\
         2026-11-18 07:34:21,150 [myid:] - ERROR [main:o.a.z.u.ServiceUtils@48] - Exiting JVM with code 2\n\
         + trap - TERM\n\
         + wait 10\n\
         + set -e\n\
         + mkdir -p /stackable/log/_vector\n\
         + touch /stackable/log/_vector/shutdown\n",
    );

    let diff = failure_diagnostics(reactor).await;
    let Some((_, block)) = diff.split_once("pods that are not ready:\n") else {
        panic!("no pod list: {diff}");
    };
    assert_eq!(
        block.lines().take(12).collect::<Vec<_>>(),
        [
            "  Pod/zookeeper-server-default-0 (zookeeper) Completed: restarted 1 time",
            "    log, last 10 lines:",
            "      Caused by: java.lang.NumberFormatException: For input string: \"abc\"",
            "        at java.base/java.lang.NumberFormatException.forInputString(Unknown Source)",
            "        at java.base/java.lang.Integer.parseInt(Unknown Source)",
            "        at java.base/java.lang.Integer.parseInt(Unknown Source)",
            "        at org.apache.zookeeper.server.quorum.QuorumPeerConfig.parseProperties(QuorumPeerConfig.java:304)",
            "        at org.apache.zookeeper.server.quorum.QuorumPeerConfig.parse(QuorumPeerConfig.java:194)",
            "        ... 2 common frames omitted",
            "      Invalid config, exiting abnormally",
            "      2026-11-18 07:34:21,094 [myid:] - INFO  [main:o.a.z.a.ZKAuditProvider@42] - ZooKeeper audit is disabled.",
            "      2026-11-18 07:34:21,150 [myid:] - ERROR [main:o.a.z.u.ServiceUtils@48] - Exiting JVM with code 2",
        ],
        "{diff}"
    );
}

/// A log that is nothing but trace still says what the script last did.
#[tokio::test]
async fn a_log_of_only_shell_trace_is_shown_as_it_is() {
    let reactor = MockReactor::new();
    reactor.set_unready_pods(&[crash_looping("zookeeper-server-default-0", "zookeeper")]);
    reactor.set_log(
        "zookeeper-server-default-0",
        "zookeeper",
        "+ mkdir --parents /stackable/log\n++ cat /stackable/config/missing\n",
    );

    let diff = failure_diagnostics(reactor).await;
    assert!(
        diff.contains(
            "    previous log:\n      + mkdir --parents /stackable/log\n      ++ cat /stackable/config/missing"
        ),
        "{diff}"
    );
}

#[tokio::test]
async fn a_previous_log_that_cannot_be_read_adds_nothing() {
    let reactor = MockReactor::new();
    reactor.set_unready_pods(&[crash_looping("zookeeper-server-default-0", "zookeeper")]);

    let diff = failure_diagnostics(reactor).await;
    assert!(diff.contains("CrashLoopBackOff"), "{diff}");
    assert!(!diff.contains("previous log"), "{diff}");
}

fn running_again(pod: &str, container: &str) -> jig_core::reactor::PodTrouble {
    jig_core::reactor::PodTrouble {
        reason: "Running".to_string(),
        message: "not ready, restarted 4 times (last: Error, exit code 1)".to_string(),
        ..crash_looping(pod, container)
    }
}

/// Between two crashes the container is running, and the instance that says why it crashed is the
/// one before the current, which is still starting up.
#[tokio::test]
async fn a_restarted_container_that_is_not_ready_shows_its_previous_log() {
    let reactor = MockReactor::new();
    reactor.set_unready_pods(&[running_again("zookeeper-server-default-0", "zookeeper")]);
    reactor.set_log(
        "zookeeper-server-default-0",
        "zookeeper",
        "java.lang.NumberFormatException: For input string: \"abc\"\n",
    );

    let diff = failure_diagnostics(reactor).await;
    assert!(
        diff.contains(
            "pods that are not ready:\n  Pod/zookeeper-server-default-0 (zookeeper) Running: not ready, restarted 4 times (last: Error, exit code 1)\n    previous log:\n      java.lang.NumberFormatException"
        ),
        "{diff}"
    );
}

#[tokio::test]
async fn only_a_few_previous_logs_are_shown_crash_loops_first() {
    let reactor = MockReactor::new();
    let mut pulled = crash_looping("zookeeper-server-default-0", "prepare");
    pulled.reason = "ImagePullBackOff".to_string();
    let pods = [
        pulled,
        crash_looping("zookeeper-server-default-1", "zookeeper"),
        running_again("zookeeper-server-default-2", "zookeeper"),
        crash_looping("zookeeper-server-default-3", "zookeeper"),
    ];
    reactor.set_unready_pods(&pods);
    for pod in &pods {
        reactor.set_log(&pod.pod, &pod.container, &format!("{} exiting\n", pod.pod));
    }

    let diff = failure_diagnostics(reactor).await;
    assert_eq!(diff.matches("previous log:").count(), 3, "{diff}");
    assert!(
        !diff.contains("zookeeper-server-default-0 exiting"),
        "a container that is not crash-looping goes after those that are: {diff}"
    );
}

#[tokio::test]
async fn an_event_about_a_pod_already_listed_is_not_repeated() {
    // Both halves would otherwise print the same image-pull failure back to back. The pod's status
    // is the shorter and more current of the two.
    let reactor = MockReactor::new();
    reactor.set_warning_events(&[
        jig_core::reactor::ClusterEvent {
            event_type: "Warning".to_string(),
            reason: "Failed".to_string(),
            object: "Pod/zookeeper-server-default-0".to_string(),
            message: "Failed to pull image".to_string(),
            count: 2,
            age: Some(Duration::ZERO),
        },
        // A different object, so nothing above covers it and it has to survive.
        jig_core::reactor::ClusterEvent {
            event_type: "Warning".to_string(),
            reason: "BuildDiscoveryConfig".to_string(),
            object: "ZookeeperCluster/test-zk".to_string(),
            message: "listener has no ingress addresses".to_string(),
            count: 1,
            age: Some(Duration::ZERO),
        },
    ]);
    reactor.set_unready_pods(&[jig_core::reactor::PodTrouble {
        pod: "zookeeper-server-default-0".to_string(),
        container: "zookeeper".to_string(),
        reason: "ImagePullBackOff".to_string(),
        message: "Back-off pulling image".to_string(),
        exited: None,
    }]);

    let diff = failure_diagnostics(reactor).await;
    assert!(diff.contains("ImagePullBackOff"), "{diff}");
    assert!(
        !diff.contains("Failed to pull image"),
        "the pod is already listed, so its event history is the same news twice: {diff}"
    );
    assert!(
        diff.contains("BuildDiscoveryConfig"),
        "an operator complaint has no pod to point at and must survive: {diff}"
    );
}

#[tokio::test]
async fn a_command_failure_reports_only_warnings_from_while_it_ran() {
    // A `run:` step fails the moment its command exits, so the last minute reaches back into the
    // install before it, whose readiness warnings are still that recent with every pod ready.
    let reactor = MockReactor::new();
    reactor.set_command_result("check-heap", 1, "[ERROR] heap not set\n", "");
    reactor.set_warning_events(&[
        jig_core::reactor::ClusterEvent {
            event_type: "Warning".to_string(),
            reason: "Unhealthy".to_string(),
            object: "Pod/zookeeper-server-default-0".to_string(),
            message: "Readiness probe failed".to_string(),
            count: 19,
            age: Some(Duration::from_secs(40)),
        },
        jig_core::reactor::ClusterEvent {
            event_type: "Warning".to_string(),
            reason: "BuildDiscoveryConfig".to_string(),
            object: "ZookeeperCluster/test-zk".to_string(),
            message: "listener has no ingress addresses".to_string(),
            count: 1,
            age: Some(Duration::ZERO),
        },
    ]);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![run_step("check-heap")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };
    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let error = collect_events(rx)
        .iter()
        .find_map(|e| match e {
            Event::RunFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the command must have failed");
    assert!(
        !error.contains("Readiness probe failed"),
        "a warning from before the step started is not its cause: {error}"
    );
    assert!(
        error.contains("BuildDiscoveryConfig"),
        "a warning raised while the command ran must survive: {error}"
    );
}

#[tokio::test]
async fn a_healthy_namespace_adds_nothing_to_a_failure() {
    // The common case: the object exists, everything is running, and a declared field does not
    // match. The cluster has no opinion and the report offers none.
    let diff = failure_diagnostics(MockReactor::new()).await;
    assert!(!diff.contains("pods that are not ready"), "{diff}");
    assert!(!diff.contains("what the cluster reported"), "{diff}");
}

#[tokio::test]
async fn every_wrong_assertion_in_a_file_is_reported_in_one_run() {
    // The cost this removes: reporting only the first mismatch means one wrong field per cluster
    // round-trip, and a file with three typos takes three runs to find them. On a product that
    // takes 30s to install, that is the dominant cost of writing a test.
    let reactor = MockReactor::new();
    for (name, ready) in [("wrong-first", 0), ("correct-middle", 1), ("wrong-last", 0)] {
        let value: yaml_serde::Value = yaml_serde::from_str(&format!(
            "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: {name}\nstatus:\n  readyReplicas: {ready}"
        ))
        .unwrap();
        reactor.set_resource("apps/v1", "StatefulSet", name, value);
    }

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(150);
    opts.poll_interval = Duration::from_millis(30);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("mixed-asserts.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);

    let failed: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            Event::AssertionFailed { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        failed,
        vec!["wrong-first", "wrong-last"],
        "both mistakes have to be reported, in declaration order"
    );

    // The one in the middle is correct, and has to be evaluated even though the first assertion
    // already spent the deadline, otherwise "report everything" would mean "fail everything".
    assert!(
        has_event(&events, |e| matches!(
            e,
            Event::AssertionMatched { name, .. } if name == "correct-middle"
        )),
        "a correct assertion after a failing one must still be seen to match"
    );

    let error = events
        .iter()
        .find_map(|e| match e {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the task must have failed");
    assert!(
        error.contains("wrong-first") && error.contains("wrong-last"),
        "{error}"
    );
}

#[tokio::test]
async fn the_cluster_diagnostics_are_not_repeated_under_every_failure() {
    // The namespace's warning events describe the namespace, so three failures must not mean three
    // identical copies of them. Diagnostics that scale with the failure count stop being readable
    // at exactly the point they are needed.
    let reactor = MockReactor::new();
    reactor.set_warning_events(&[jig_core::reactor::ClusterEvent {
        event_type: "Warning".to_string(),
        reason: "Failed".to_string(),
        object: "Pod/somewhere-else".to_string(),
        message: "a namespace-wide complaint".to_string(),
        count: 1,
        age: Some(Duration::ZERO),
    }]);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(120);
    opts.poll_interval = Duration::from_millis(30);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("three-asserts.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let carrying: usize = collect_events(rx)
        .iter()
        .filter(|e| matches!(e, Event::AssertionFailed { diff, .. } if diff.contains("a namespace-wide complaint")))
        .count();
    assert_eq!(
        carrying, 1,
        "the cluster's state is per namespace, not per assertion"
    );
}

// --- `vars:` and `program:` ---------------------------------------------------------------------

fn var_task(field: &str) -> Task {
    let mut vars = HashMap::new();
    vars.insert(
        "server".to_string(),
        jig_core::config::VarBinding {
            api_version: "v1".to_string(),
            kind: "ConfigMap".to_string(),
            name: "test-zk".to_string(),
            field: field.to_string(),
        },
    );
    Task {
        id: "check".to_string(),
        needs: vec![],
        timeout: None,
        steps: vec![run_step("echo {{ vars.server }}")],
        if_condition: None,
        vars,
    }
}

async fn run_task(reactor: MockReactor, task: Task) -> (bool, Vec<Event>) {
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();
    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(150);
    opts.poll_interval = Duration::from_millis(30);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![task],
        known_defect: None,
    };
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the fixture must be valid");
    (result.passed, collect_events(rx))
}

/// A numeric matcher compares with the value a `vars:` binding read, rendered into the manifest.
#[tokio::test]
async fn a_numeric_matcher_compares_with_a_bound_value() {
    for (read, current, passes) in [(2, 3, true), (3, 3, false)] {
        let reactor = MockReactor::new();
        let config: yaml_serde::Value = yaml_serde::from_str(&format!(
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: before\ndata:\n  generation: \"{read}\""
        ))
        .unwrap();
        reactor.set_resource("v1", "ConfigMap", "before", config);
        let sts: yaml_serde::Value = yaml_serde::from_str(&format!(
            "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: grows\n  generation: {current}"
        ))
        .unwrap();
        reactor.set_resource("apps/v1", "StatefulSet", "grows", sts);
        let mut vars = HashMap::new();
        vars.insert(
            "before".to_string(),
            jig_core::config::VarBinding {
                api_version: "v1".to_string(),
                kind: "ConfigMap".to_string(),
                name: "before".to_string(),
                field: "data.generation".to_string(),
            },
        );
        let task = Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("tests/fixtures/grown-past-bound.yaml")],
            if_condition: None,
            vars,
        };

        let (passed, _) = run_task(reactor, task).await;

        assert_eq!(
            passed, passes,
            "generation {current} against a bound {read}: $jig/gt has to compare the bound value"
        );
    }
}

#[tokio::test]
async fn a_bound_var_reaches_the_step_that_uses_it() {
    let reactor = MockReactor::new();
    let cm: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: test-zk\ndata:\n  ZOOKEEPER_HOSTS: zk:2181",
    )
    .unwrap();
    reactor.set_resource("v1", "ConfigMap", "test-zk", cm);
    reactor.set_command_result("echo zk:2181", 0, "zk:2181", "");

    let (passed, events) = run_task(reactor, var_task("data.ZOOKEEPER_HOSTS")).await;

    assert!(
        passed,
        "the step's command should have rendered to `echo zk:2181`"
    );
    // Reported, not silent: a run that behaves differently for a value it never mentioned is the
    // failure mode cluster facts were built to avoid.
    assert!(has_event(&events, |e| matches!(
        e,
        Event::VarBound { name, value, .. } if name == "server" && value == "zk:2181"
    )));
}

/// The binding's name is rendered, as every other name that reaches the cluster is, so it can
/// differ per combination.
#[tokio::test]
async fn a_templated_binding_name_is_rendered_before_it_is_read() {
    let reactor = MockReactor::new();
    let cm: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: test-zk\ndata:\n  ZOOKEEPER_HOSTS: zk:2181",
    )
    .unwrap();
    reactor.set_resource("v1", "ConfigMap", "test-zk", cm);
    reactor.set_command_result("echo zk:2181", 0, "zk:2181", "");
    let mut task = var_task("data.ZOOKEEPER_HOSTS");
    task.vars.get_mut("server").unwrap().name = "{{ 'test' }}-zk".to_string();

    let (passed, events) = run_task(reactor, task).await;

    assert!(passed, "{events:#?}");
}

#[tokio::test]
async fn a_var_that_never_resolves_fails_the_task_without_running_its_steps() {
    let reactor = MockReactor::new();
    let cm: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: test-zk\ndata:\n  OTHER: x",
    )
    .unwrap();
    reactor.set_resource("v1", "ConfigMap", "test-zk", cm);

    let (passed, events) = run_task(reactor, var_task("data.ZOOKEEPER_HOSTS")).await;

    assert!(!passed);
    // Running the steps anyway would mean rendering `{{ vars.server }}` against nothing, and the
    // error would be about a template rather than about the cluster.
    assert!(!has_event(&events, |e| matches!(
        e,
        Event::RunStarted { .. }
    )));

    let error = events
        .iter()
        .find_map(|e| match e {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the task must have failed");
    assert!(error.contains("server"), "{error}");
    assert!(
        error.contains("OTHER"),
        "the keys that are there belong in it: {error}"
    );
}

#[tokio::test]
async fn a_program_that_does_not_exist_fails_before_anything_is_copied() {
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Run(jig_core::config::RunStep {
                command: jig_core::config::Command::Program(jig_core::config::ProgramSpec {
                    program: "no_such_program.sh".to_string(),
                    pod: "some-pod-0".to_string(),
                    container: None,
                    args: vec![],
                }),
                timeout: None,
                rejected: None,
                service_account: None,
                control: None,
                bind: Vec::new(),
            })],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let error = collect_events(rx)
        .iter()
        .find_map(|e| match e {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the task must have failed");
    // Named so the reader knows the path is case-relative rather than relative to jig's cwd, which
    // is the thing that would otherwise be guessed at.
    assert!(error.contains("no_such_program.sh"), "{error}");
    assert!(error.contains("case directory"), "{error}");
}

/// A `run:` step is anchored to the case directory, so `./check.sh` in a scenario file means the
/// script next to it, as for `manifests:` and `program:`. A path from the repository root would
/// break when the case moves into another repository.
#[tokio::test]
async fn a_run_step_is_anchored_to_the_case_directory() {
    let reactor = MockReactor::new();
    reactor.set_command_result("./check.sh", 0, "", "");
    reactor.set_command_result("./verify.sh", 0, "", "");
    let reactor = Arc::new(reactor);
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![run_step("./check.sh"), check_step("./verify.sh")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let case_dir = Path::new("tests/fixtures/simple/tests/smoke");
    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            case_dir,
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let dirs = reactor.command_dirs();
    assert_eq!(dirs.len(), 2, "both steps should have run: {dirs:?}");
    for dir in dirs {
        assert_eq!(dir, case_dir);
    }
}

fn helm_step(release: &str, chart: &str, repo: Option<&str>, version: Option<&str>) -> Step {
    Step::Helm(jig_core::config::HelmStep {
        release: release.to_string(),
        chart: chart.to_string(),
        repo: repo.map(str::to_string),
        version: version.map(str::to_string),
        values: None,
        timeout: None,
    })
}

/// Always `helm upgrade --install`, which is idempotent and covers the one upstream case that
/// wanted `upgrade` without a second knob.
#[test]
fn a_helm_step_builds_an_idempotent_pinned_install() {
    let renderer = jig_core::template::TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        Path::new("."),
    );

    let Step::Helm(step) = helm_step(
        "vector-aggregator",
        "vector",
        Some("https://helm.vector.dev"),
        Some("0.52.0"),
    ) else {
        unreachable!()
    };

    assert_eq!(
        jig_core::executor::helm_command(&step, "jig-logging-1234", &renderer).unwrap(),
        "helm upgrade 'vector-aggregator' 'vector' --install --namespace 'jig-logging-1234' \
         --repo 'https://helm.vector.dev' --version '0.52.0'"
    );
}

/// Values reach helm on stdin, so nothing is written to disk and there is no temp file to leak.
#[test]
fn helm_values_are_passed_on_stdin() {
    let renderer = jig_core::template::TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        Path::new("."),
    );

    let step = jig_core::config::HelmStep {
        release: "r".to_string(),
        chart: "c".to_string(),
        repo: None,
        version: None,
        values: Some("values.yaml".to_string()),
        timeout: None,
    };

    let command = jig_core::executor::helm_command(&step, "ns", &renderer).unwrap();
    assert!(command.ends_with("--values -"), "{command}");
}

/// A patch reaches the cluster templated, and as a patch rather than an apply.
///
/// The body is round-tripped through YAML to render it: the scenario file was parsed before
/// anything was templated, so `{{ namespace }}` is still a literal when the step is built. That
/// round trip is the part that can silently stop working.
#[tokio::test]
async fn a_patch_step_renders_its_body_and_patches() {
    let reactor = Arc::new(MockReactor::new());
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    let body: yaml_serde::Value = yaml_serde::from_str(
        r#"
apiVersion: trino.stackable.tech/v1alpha1
kind: TrinoCluster
metadata:
  name: trino
spec:
  clusterOperation:
    stopped: true
  namespaceItLandedIn: "{{ namespace }}"
"#,
    )
    .unwrap();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "stop".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Patch(jig_core::config::PatchStep {
                body,
                timeout: None,
                rejected: None,
                service_account: None,
                status: false,
            })],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();
    assert!(result.passed);

    let patched = reactor.patched_resources();
    assert_eq!(patched.len(), 1, "one patch, sent once");
    assert!(
        reactor.applied_resources().is_empty(),
        "a patch is not an apply: server-side apply would claim the object and strip the rest of \
         its spec"
    );

    let landed = patched[0]
        .get("spec")
        .and_then(|spec| spec.get("namespaceItLandedIn"))
        .and_then(|value| value.as_str())
        .expect("the rendered body must still have the field");
    assert!(
        landed.starts_with("jig-test-"),
        "the body should be templated, got {landed}"
    );
}

/// The target a patch reports is the object it went to, with its templated name rendered, in the
/// log and in the traces.
#[tokio::test]
async fn a_patch_reports_its_target_by_the_rendered_name() {
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();
    let body = yaml_serde::from_str(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: \"{{ consts.cm_name }}\"\ndata:\n  a: b\n",
    )
    .unwrap();
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::from([("cm_name".to_string(), "target".into())]),
        tasks: vec![Task {
            id: "patch".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Patch(jig_core::config::PatchStep {
                body,
                timeout: None,
                rejected: None,
                service_account: None,
                status: false,
            })],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let target = collect_events(rx)
        .into_iter()
        .find_map(|e| match e {
            Event::Patched { target, .. } => Some(target),
            _ => None,
        })
        .expect("the patch must have been sent");
    assert_eq!(target, "ConfigMap/target");
}

/// A slow assertion says what is currently wrong, while it is still waiting.
///
/// The diff is computed on every attempt anyway, so reporting it costs nothing. A ten-minute wait
/// that says what is wrong at second five is the difference between watching and guessing.
#[tokio::test]
async fn a_polling_assertion_reports_what_is_wrong_before_the_deadline() {
    let reactor = MockReactor::new();
    // Present from the start but not yet ready, so the assertion polls against a real object and
    // the mismatch is a field rather than an absence, which is the case worth reporting.
    reactor.set_resource(
        "apps/v1",
        "StatefulSet",
        "slow",
        yaml_serde::from_str(
            "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: slow\nstatus:\n  readyReplicas: 0",
        )
        .unwrap(),
    );
    reactor.change_resource_after(
        "apps/v1",
        "StatefulSet",
        "slow",
        Duration::from_millis(250),
        yaml_serde::from_str(
            "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: slow\nstatus:\n  readyReplicas: 1",
        )
        .unwrap(),
    );
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "wait".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("slow-assert.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let _ = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures/slow"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await;

    let events = collect_events(rx);
    let reported: Vec<&String> = events
        .iter()
        .filter_map(|e| match e {
            Event::AssertionRetrying { detail, .. } => Some(detail),
            _ => None,
        })
        .collect();

    assert!(
        !reported.is_empty(),
        "a retried assertion should say why, not wait silently: {events:#?}"
    );
    assert!(
        reported[0].contains("readyReplicas"),
        "should name the field that does not match, got {:?}",
        reported[0]
    );
}

/// Declared namespace labels reach the namespace, and a false condition keeps one off. The point of
/// the feature: twelve cases stop opening with a `kubectl patch` for OpenShift, without jig deciding
/// anything about a test's security posture.
#[tokio::test]
async fn declared_namespace_labels_are_applied_when_their_condition_holds() {
    let reactor = Arc::new(MockReactor::new());
    let scenario: Scenario = yaml_serde::from_str("tasks: []").unwrap();
    let mut config = empty_config();
    config.namespace = yaml_serde::from_str(
        "labels:\n  - name: pod-security.kubernetes.io/enforce\n    value: privileged\n    \
         if: facts.cluster.openshift\n  - name: team\n    value: platform\n  - name: skipped\n    \
         value: nope\n    if: not facts.cluster.openshift",
    )
    .unwrap();

    let (tx, _rx) = mpsc::unbounded_channel();
    Runner::new(reactor.clone())
        .run_scenario(
            "smoke",
            &scenario,
            &RunConfig::from(config.clone()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            // openshift=true, so the first condition holds and the third does not.
            &jig_core::facts::ClusterFacts::detect(&["security.openshift.io/v1".to_string()]),
            tx,
        )
        .await
        .unwrap();

    let labels: HashMap<String, String> = reactor.namespace_labels().into_iter().collect();
    assert_eq!(
        labels
            .get("pod-security.kubernetes.io/enforce")
            .map(String::as_str),
        Some("privileged")
    );
    assert_eq!(labels.get("team").map(String::as_str), Some("platform"));
    assert!(
        !labels.contains_key("skipped"),
        "a false condition must keep the label off: {labels:?}"
    );
    // And jig's own provenance is still there alongside them.
    assert_eq!(
        labels.get("jig.stackable.tech/case").map(String::as_str),
        Some("smoke")
    );
}

/// A label value is templated like every other string in a jig config.
#[tokio::test]
async fn a_namespace_label_value_can_read_a_dimension() {
    let reactor = Arc::new(MockReactor::new());
    let scenario: Scenario = yaml_serde::from_str("tasks: []").unwrap();
    let mut config = empty_config();
    config.namespace =
        yaml_serde::from_str("labels:\n  - name: tls\n    value: \"{{ dimensions.use_tls }}\"")
            .unwrap();

    let mut dims = HashMap::new();
    dims.insert(
        "use_tls".to_string(),
        yaml_serde::Value::String("true".into()),
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    Runner::new(reactor.clone())
        .run_scenario(
            "smoke",
            &scenario,
            &RunConfig::from(config.clone()),
            Path::new("."),
            &default_opts(),
            &dims,
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let labels: HashMap<String, String> = reactor.namespace_labels().into_iter().collect();
    assert_eq!(labels.get("tls").map(String::as_str), Some("true"));
}

/// The last surviving relative of the unbounded `run:` bug.
///
/// `hold_for` checks the deadline between attempts, so an attempt that never returns never gets
/// back to the check: a `kubectl exec` into a wedged pod inside `check: … remains: 30s` held the
/// whole run open past the task deadline. The command here succeeds once (which is what gets the
/// hold entered at all) and hangs from the second call on.
#[tokio::test]
async fn the_remains_hold_is_bounded_by_the_deadline() {
    let reactor = MockReactor::new();
    reactor.set_command_result("check the thing", 0, "", "");
    reactor.hang_command_after("check the thing", 1);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(300);
    opts.poll_interval = Duration::from_millis(50);

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "holds".to_string(),
            needs: vec![],
            timeout: None,
            // Far longer than the task deadline, so the deadline is what has to stop it.
            steps: vec![check_step_remaining(
                "check the thing",
                Duration::from_mins(5),
            )],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let started = std::time::Instant::now();
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();
    let elapsed = started.elapsed();
    drop(rx);

    assert!(
        !result.passed,
        "a hung command inside the hold must fail the task, not pass it"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the hold must end at the task deadline; it ran for {elapsed:?}"
    );
}

/// jig builds the `kubectl cp … && kubectl exec …` line for a `program:` step itself, out of the
/// namespace, the host path, the pod and the program's basename, so each of them has to reach the
/// shell as one argument, not only the `args` a case supplies.
#[tokio::test]
async fn a_program_step_survives_a_space_in_every_path_it_builds() {
    let reactor = MockReactor::new();
    // The copy line carries the generated namespace, so it cannot be registered in advance.
    reactor.pass_unknown_commands();
    let reactor = Arc::new(reactor);
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Run(jig_core::config::RunStep {
                command: jig_core::config::Command::Program(jig_core::config::ProgramSpec {
                    program: "check script.sh".to_string(),
                    pod: "my pod".to_string(),
                    container: Some("my container".to_string()),
                    args: vec!["an arg".to_string()],
                }),
                timeout: None,
                rejected: None,
                service_account: None,
                control: None,
                bind: Vec::new(),
            })],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures/spaced path/tests/smoke"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("a space in a path must not fail the run");

    let commands = reactor.commands();
    let copy = commands
        .iter()
        .find(|command| command.contains("kubectl cp"))
        .expect("the copy must have been attempted");

    // Each interpolation has to be one shell argument, so each appears wrapped in quotes. The host
    // path is absolute and machine-dependent, so only its quoted tail can be asserted on.
    for quoted in [
        "kubectl cp -n '",
        "kubectl exec -n '",
        "/tests/smoke/check script.sh'",
        "'my pod:/tmp/jig-check script.sh'",
        "--container='my container'",
        "chmod +x '/tmp/jig-check script.sh'",
    ] {
        assert!(
            copy.contains(quoted),
            "{quoted:?} must reach the shell as one argument: {copy}"
        );
    }

    let invocation = commands
        .iter()
        .find(|command| command.contains("kubectl exec") && command.contains("an arg"))
        .expect("the program must have been invoked");
    assert!(
        invocation.contains("-n '")
            && invocation.contains("'my pod'")
            && invocation.contains("'/tmp/jig-check script.sh'"),
        "the invocation quotes what it interpolates too: {invocation}"
    );
}

/// Asserts `check script.sh` in a pod with one argument, through a reactor where every command
/// passes unless the test registered a result for it.
async fn run_program_step(reactor: MockReactor) -> (Arc<MockReactor>, Vec<Event>) {
    reactor.pass_unknown_commands();
    let reactor = Arc::new(reactor);
    let runner = Runner::new(reactor.clone());
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Check(jig_core::config::CheckStep {
                command: jig_core::config::Command::Program(jig_core::config::ProgramSpec {
                    program: "check script.sh".to_string(),
                    pod: "checker".to_string(),
                    container: None,
                    args: vec!["an arg".to_string()],
                }),
                timeout: Some(Duration::from_millis(200)),
                remains: None,
                rejected: None,
                service_account: None,
                control: None,
                bind: Vec::new(),
            })],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures/spaced path/tests/smoke"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the fixture must be valid");
    (reactor, collect_events(rx))
}

fn program_invocation(reactor: &MockReactor) -> String {
    reactor
        .commands()
        .into_iter()
        .find(|command| command.contains("kubectl exec") && command.contains("an arg"))
        .expect("the program must have been invoked")
}

/// Ending the local `kubectl exec` leaves the program running in the container, so where the pod
/// has a shell the program runs under one that ends it when the exec stream's stdin closes.
#[tokio::test]
async fn a_program_in_a_pod_with_a_shell_ends_when_its_exec_stream_closes() {
    let reactor = MockReactor::new();
    reactor.set_command_result_for_suffix("'/tmp/jig-check script.sh' 'an arg'", 1, "", "no");

    let (reactor, events) = run_program_step(reactor).await;

    let invocation = program_invocation(&reactor);
    assert!(
        invocation.contains("kubectl exec -i ") && invocation.contains(" -- sh -c "),
        "the program must run under the in-pod shell, reading the stream: {invocation}"
    );
    let stdins = reactor.command_stdins();
    assert!(
        stdins.contains(&Stdin::HeldOpen),
        "end of file is what ends the program, so jig holds its stdin open: {stdins:?}"
    );

    let shown = events
        .iter()
        .find_map(|e| match e {
            Event::CheckFailed { command, .. } => Some(command.clone()),
            _ => None,
        })
        .expect("the program must have failed");
    assert!(
        shown.ends_with("-- '/tmp/jig-check script.sh' 'an arg'") && !shown.contains("sh -c"),
        "the report quotes the program, not the shell around it: {shown}"
    );
}

#[tokio::test]
async fn a_program_in_a_pod_without_a_shell_runs_unwrapped() {
    let reactor = MockReactor::new();
    reactor.set_command_result_for_suffix(
        " -- sh -c :",
        1,
        "",
        "exec: \"sh\": executable file not found in $PATH",
    );

    let (reactor, _) = run_program_step(reactor).await;

    let invocation = program_invocation(&reactor);
    assert!(
        !invocation.contains(" -i ") && !invocation.contains("sh -c"),
        "{invocation}"
    );
    assert!(!reactor.command_stdins().contains(&Stdin::HeldOpen));
}

#[tokio::test]
async fn a_shell_probe_that_fails_for_another_reason_fails_the_step() {
    let reactor = MockReactor::new();
    reactor.set_command_result_for_suffix(
        " -- sh -c :",
        1,
        "",
        "Error from server (NotFound): pods \"checker\" not found",
    );

    let (reactor, events) = run_program_step(reactor).await;

    assert!(
        !reactor
            .commands()
            .iter()
            .any(|command| command.contains("an arg")),
        "the program must not run without the wrapper on a guess"
    );
    let error = events
        .iter()
        .find_map(|e| match e {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the task must have failed");
    assert!(
        error.contains("could not start check script.sh in checker") && error.contains("NotFound"),
        "{error}"
    );
}

/// A pod replaced while a check polls, by a restart or a rollout, comes up without the program,
/// so every later attempt exited 127 until the deadline although the new pod would have passed.
#[tokio::test]
async fn a_check_copies_its_program_again_before_every_attempt() {
    let reactor = MockReactor::new();
    reactor.set_command_result_for_suffix("'/tmp/jig-check script.sh' 'an arg'", 1, "", "no");

    let (reactor, _) = run_program_step(reactor).await;

    let copy = reactor
        .commands()
        .into_iter()
        .find(|command| command.starts_with("kubectl cp"))
        .expect("the program must have been copied");
    let attempts = reactor.command_attempts(&program_invocation(&reactor));
    assert!(attempts > 1, "the check must have retried: {attempts}");
    assert_eq!(reactor.command_attempts(&copy), attempts);
}

/// A check names a pod that another task, or the operator, has yet to create. That is "not yet",
/// so the copy is retried with each attempt and does not fail the step on the spot.
#[tokio::test]
async fn a_check_waits_for_the_pod_its_program_runs_in() {
    let reactor = MockReactor::new();
    reactor.fail_commands_starting_with_times("kubectl cp", 2);

    let (reactor, events) = run_program_step(reactor).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::CheckPassed { .. })),
        "the check must pass once the copy does: {events:?}"
    );
    assert_eq!(reactor.command_attempts(&program_invocation(&reactor)), 1);
}

/// A program that never makes it into its pod has to say so at the deadline, also when the
/// deadline ends a copy rather than a run of the program.
#[tokio::test]
async fn a_check_whose_copy_never_succeeds_names_the_copy_at_the_deadline() {
    let reactor = MockReactor::new();
    reactor.fail_commands_starting_with_times("kubectl cp", 2);
    reactor.hang_commands_starting_with_after("kubectl cp", 2);

    let (_, events) = run_program_step(reactor).await;

    let error = events
        .iter()
        .find_map(|e| match e {
            Event::CheckFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the check must have failed");
    assert!(
        error.contains("could not copy check script.sh into checker"),
        "{error}"
    );
}

fn single_manifest_scenario(path: &str) -> Scenario {
    Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "apply".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step(path)],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    }
}

fn applied_of<'a>(applied: &'a [yaml_serde::Value], kind: &str) -> Option<&'a yaml_serde::Value> {
    applied
        .iter()
        .find(|o| o.get("kind").and_then(yaml_serde::Value::as_str) == Some(kind))
}

fn owner_references(object: &yaml_serde::Value) -> Option<&yaml_serde::Sequence> {
    object
        .get("metadata")?
        .get("ownerReferences")?
        .as_sequence()
}

#[tokio::test]
async fn a_cluster_scoped_object_is_owned_by_the_namespace() {
    let reactor = Arc::new(MockReactor::new());
    reactor.mark_cluster_scoped("AuthenticationClass");
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    runner
        .run_scenario(
            "test",
            &single_manifest_scenario("owner-ref.yaml"),
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let namespace = reactor.created_namespaces()[0].clone();
    let applied = reactor.applied_resources();

    let auth =
        applied_of(&applied, "AuthenticationClass").expect("AuthenticationClass was applied");
    let owners = owner_references(auth)
        .expect("a cluster-scoped object must carry an ownerReference to its namespace");
    assert_eq!(owners.len(), 1);
    let owner = &owners[0];
    assert_eq!(
        owner.get("kind").and_then(yaml_serde::Value::as_str),
        Some("Namespace")
    );
    assert_eq!(
        owner.get("apiVersion").and_then(yaml_serde::Value::as_str),
        Some("v1")
    );
    assert_eq!(
        owner.get("name").and_then(yaml_serde::Value::as_str),
        Some(namespace.as_str())
    );
    assert_eq!(
        owner.get("uid").and_then(yaml_serde::Value::as_str),
        Some(format!("uid-{namespace}").as_str())
    );

    // The namespaced object needs no owner reference: the namespace already owns it.
    let config = applied_of(&applied, "ConfigMap").expect("ConfigMap was applied");
    assert!(owner_references(config).is_none());
}

#[tokio::test]
async fn an_allowed_cluster_scoped_object_is_neither_owned_nor_deleted() {
    let reactor = Arc::new(MockReactor::new());
    reactor.mark_cluster_scoped("AuthenticationClass");
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    let mut config = empty_config();
    config
        .cluster_scoped
        .allow
        .push(jig_core::config::AllowEntry {
            kind: "AuthenticationClass".to_string(),
            api_version: None,
            name: None,
        });

    runner
        .run_scenario(
            "test",
            &single_manifest_scenario("owner-ref.yaml"),
            &RunConfig::from(config.clone()),
            Path::new("tests/fixtures"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let applied = reactor.applied_resources();
    let auth =
        applied_of(&applied, "AuthenticationClass").expect("AuthenticationClass was applied");
    assert!(
        owner_references(auth).is_none(),
        "an allowed object is owned elsewhere, so jig must not attach an owner reference"
    );
    assert!(
        !reactor
            .teardown_log()
            .iter()
            .any(|entry| entry.contains("AuthenticationClass")),
        "teardown deleted an allowed object, which every other combination still uses: {:?}",
        reactor.teardown_log()
    );
}

#[tokio::test]
async fn the_allow_list_does_not_apply_to_namespaced_objects() {
    let reactor = Arc::new(MockReactor::new());
    reactor.mark_cluster_scoped("AuthenticationClass");
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    let mut config = empty_config();
    config
        .cluster_scoped
        .allow
        .push(jig_core::config::AllowEntry {
            kind: "ConfigMap".to_string(),
            api_version: None,
            name: None,
        });

    runner
        .run_scenario(
            "test",
            &single_manifest_scenario("owner-ref.yaml"),
            &RunConfig::from(config.clone()),
            Path::new("tests/fixtures"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(
        reactor
            .teardown_log()
            .contains(&"delete ConfigMap/config".to_string()),
        "a namespaced object is the run's, allow-listed or not: {:?}",
        reactor.teardown_log()
    );
}

#[tokio::test]
async fn an_object_declaring_its_own_owner_keeps_it() {
    let reactor = Arc::new(MockReactor::new());
    reactor.mark_cluster_scoped("AuthenticationClass");
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    runner
        .run_scenario(
            "test",
            &single_manifest_scenario("declared-owner.yaml"),
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let applied = reactor.applied_resources();
    let auth =
        applied_of(&applied, "AuthenticationClass").expect("AuthenticationClass was applied");
    let owners = owner_references(auth)
        .expect("the object must still carry owner references after the append");
    assert_eq!(
        owners.len(),
        2,
        "the declared owner and the namespace: {owners:?}"
    );
    assert_eq!(
        owners[0].get("name").and_then(yaml_serde::Value::as_str),
        Some("existing-owner"),
        "the owner the manifest declared must survive"
    );
    assert_eq!(
        owners[1].get("kind").and_then(yaml_serde::Value::as_str),
        Some("Namespace")
    );
}

/// An `if:` is rendered after the namespace exists, so an error there has to reach teardown like
/// any other task failure.
#[tokio::test]
async fn an_if_that_cannot_be_evaluated_fails_its_task_and_still_tears_down() {
    let reactor = Arc::new(MockReactor::new());
    let runner = Runner::new(reactor.clone());
    let (tx, rx) = mpsc::unbounded_channel();

    let task = |id: &str, needs: &[&str], if_condition: Option<&str>| Task {
        id: id.to_string(),
        needs: needs.iter().map(|n| (*n).to_string()).collect(),
        timeout: None,
        steps: vec![],
        if_condition: if_condition.map(str::to_string),
        vars: HashMap::default(),
    };
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![
            task("setup", &[], None),
            task(
                "conditional",
                &["setup"],
                Some("dimensions.nosuch | length > 0"),
            ),
            task("after", &["conditional"], None),
        ],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("an `if:` error is the task's failure, not the run's");

    assert!(!result.passed);
    assert_eq!(result.tasks_failed, 1);
    assert_eq!(reactor.deleted_namespaces().len(), 1, "--cleanup always");
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::TaskFailed { task_id, error }
            if task_id == "conditional" && error.contains("failed to evaluate if condition")
    )));
    assert!(has_event(&events, |e| matches!(
        e,
        Event::TaskSkipped { task_id, .. } if task_id == "after"
    )));
}

/// A task that fails, for the state dump tests.
fn failing_scenario() -> Scenario {
    Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "broken".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![run_step("exit 1")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    }
}

/// A directory of its own per test, since the tests in this binary run concurrently.
fn dump_dir(test: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("jig-dump-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

async fn run_with_dump(
    reactor: &Arc<MockReactor>,
    scenario: &Scenario,
    opts: &RunOptions,
) -> (jig_core::executor::RunResult, Vec<Event>) {
    let runner = Runner::new(reactor.clone());
    let (tx, rx) = mpsc::unbounded_channel();
    let result = runner
        .run_scenario(
            "test",
            scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the scenario runs");
    (result, collect_events(rx))
}

fn namespace_of(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|e| match e {
            Event::ScenarioStarted { namespace, .. } => Some(namespace.clone()),
            _ => None,
        })
        .expect("the scenario started")
}

#[tokio::test]
async fn a_failed_scenario_saves_the_operators_logs_after_its_namespace() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("exit 1", 1, "", "boom");
    let dir = dump_dir("operator-logs");
    let mut opts = default_opts();
    let mut dump = jig_core::dump::StateDump::new(dir.clone());
    dump.operator_pods.insert(
        "stackable-operators".to_string(),
        vec!["zk-op-1".to_string()],
    );
    opts.dump = Some(dump);

    let (_, events) = run_with_dump(&reactor, &failing_scenario(), &opts).await;

    let expected = dir.join(namespace_of(&events));
    let log = reactor.teardown_log();
    assert_eq!(
        &log[..2],
        &[
            format!("dump_namespace {}", expected.display()),
            format!(
                "dump_pod_logs stackable-operators zk-op-1 {}",
                expected.join("operators").display()
            ),
        ],
        "{log:?}"
    );
}

#[tokio::test]
async fn a_failed_scenario_is_dumped_into_its_namespace_directory_before_teardown() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("exit 1", 1, "", "boom");
    let dir = dump_dir("before-teardown");
    let mut opts = default_opts();
    opts.dump = Some(jig_core::dump::StateDump::new(dir.clone()));

    let (result, events) = run_with_dump(&reactor, &failing_scenario(), &opts).await;

    assert!(!result.passed);
    let namespace = namespace_of(&events);
    let expected = dir.join(&namespace);
    let log = reactor.teardown_log();
    assert_eq!(
        log.first(),
        Some(&format!("dump_namespace {}", expected.display())),
        "the dump comes before anything teardown deletes: {log:?}"
    );
    assert!(log.contains(&"delete_namespace".to_string()), "{log:?}");
    assert!(events.iter().any(|e| matches!(
        e,
        Event::StateDumped { path, problems, .. }
            if path.as_deref() == Some(expected.display().to_string().as_str()) && problems.is_empty()
    )));
    assert!(
        !expected.join("problems.txt").exists(),
        "nothing went wrong, so there is no problems file"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_passing_scenario_is_not_dumped() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("true", 0, "", "");
    let dir = dump_dir("passing");
    let mut opts = default_opts();
    opts.dump = Some(jig_core::dump::StateDump::new(dir.clone()));
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "fine".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![run_step("true")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let (result, events) = run_with_dump(&reactor, &scenario, &opts).await;

    assert!(result.passed);
    assert!(!has_event(&events, |e| matches!(
        e,
        Event::StateDumpStarted { .. }
    )));
    assert!(!dir.exists());
}

#[tokio::test]
async fn a_passing_scenario_is_dumped_under_dump_on_always() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("true", 0, "", "");
    let dir = dump_dir("passing-always");
    let mut opts = default_opts();
    opts.dump = Some(jig_core::dump::StateDump {
        on: jig_core::dump::DumpOn::Always,
        ..jig_core::dump::StateDump::new(dir.clone())
    });
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "fine".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![run_step("true")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let (result, events) = run_with_dump(&reactor, &scenario, &opts).await;

    assert!(result.passed);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::StateDumped { path: Some(_), .. }
    )));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--cleanup never` keeps the namespace, and the dump is still written: the cluster it is kept on
/// usually goes with the CI job.
#[tokio::test]
async fn a_kept_namespace_is_dumped_too() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("exit 1", 1, "", "boom");
    let dir = dump_dir("kept");
    let mut opts = default_opts();
    opts.cleanup = CleanupMode::Never;
    opts.dump = Some(jig_core::dump::StateDump::new(dir.clone()));

    let (_, events) = run_with_dump(&reactor, &failing_scenario(), &opts).await;

    assert!(has_event(&events, |e| matches!(
        e,
        Event::StateDumped { .. }
    )));
    assert!(!has_event(&events, |e| matches!(e, Event::CleanupStarted)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_dump_past_its_time_limit_is_cut_short_and_teardown_goes_ahead() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("exit 1", 1, "", "boom");
    reactor.set_dump(Duration::from_mins(1), &[]);
    let dir = dump_dir("time-limit");
    let mut opts = default_opts();
    opts.dump = Some(jig_core::dump::StateDump {
        dir: dir.clone(),
        on: jig_core::dump::DumpOn::Failure,
        time_limit: Duration::from_millis(100),
        operator_pods: std::collections::BTreeMap::new(),
    });

    let started = std::time::Instant::now();
    let (_, events) = run_with_dump(&reactor, &failing_scenario(), &opts).await;

    assert!(started.elapsed() < Duration::from_secs(10));
    let problems = events
        .iter()
        .find_map(|e| match e {
            Event::StateDumped { problems, .. } => Some(problems.clone()),
            _ => None,
        })
        .expect("the dump finished, cut short");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("stopped after"), "{problems:?}");
    assert!(
        reactor
            .teardown_log()
            .contains(&"delete_namespace".to_string())
    );
    let written = std::fs::read_to_string(dir.join(namespace_of(&events)).join("problems.txt"))
        .expect("the directory says the dump is incomplete");
    assert!(written.contains("stopped after"), "{written}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn what_the_dump_could_not_write_is_reported() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("exit 1", 1, "", "boom");
    reactor.set_dump(Duration::ZERO, &["failed to list Widget in ns: forbidden"]);
    let dir = dump_dir("problems");
    let mut opts = default_opts();
    opts.dump = Some(jig_core::dump::StateDump::new(dir.clone()));

    let (_, events) = run_with_dump(&reactor, &failing_scenario(), &opts).await;

    assert!(has_event(&events, |e| matches!(
        e,
        Event::StateDumped { problems, .. } if problems == &["failed to list Widget in ns: forbidden"]
    )));
    let written = std::fs::read_to_string(dir.join(namespace_of(&events)).join("problems.txt"))
        .expect("problems.txt is written");
    assert_eq!(written, "failed to list Widget in ns: forbidden\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_dump_directory_that_cannot_be_created_is_not_reported_as_written() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("exit 1", 1, "", "boom");
    // A file where the directory should go.
    let blocker = dump_dir("uncreatable");
    std::fs::write(&blocker, "").expect("the blocking file is written");
    let mut opts = default_opts();
    opts.dump = Some(jig_core::dump::StateDump::new(blocker.clone()));

    let (_, events) = run_with_dump(&reactor, &failing_scenario(), &opts).await;

    assert!(
        has_event(&events, |e| matches!(
            e,
            Event::StateDumped { path: None, problems, .. } if problems.len() == 1
        )),
        "{events:?}"
    );
    let _ = std::fs::remove_file(&blocker);
}

#[tokio::test]
async fn an_apply_waits_for_the_cluster_to_serve_its_kind() {
    let reactor = Arc::new(MockReactor::new());
    reactor.serve_after("Widget", 3);
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    let result = runner
        .run_scenario(
            "test",
            &single_manifest_scenario("widget.yaml"),
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(
        result.passed,
        "a kind served within the deadline must not fail the apply"
    );
    assert!(applied_of(&reactor.applied_resources(), "Widget").is_some());
}

#[tokio::test]
async fn an_apply_says_it_is_waiting_for_its_kind_and_when_the_kind_is_served() {
    let reactor = Arc::new(MockReactor::new());
    reactor.serve_after("Widget", 3);
    let runner = Runner::new(reactor.clone());
    let (tx, mut rx) = mpsc::unbounded_channel();

    let result = runner
        .run_scenario(
            "test",
            &single_manifest_scenario("widget.yaml"),
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.passed);
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    let waiting = events
        .iter()
        .position(|e| matches!(e, Event::KindWaiting { kind, .. } if kind == "Widget"))
        .expect("the wait must be announced");
    let served = events
        .iter()
        .position(|e| matches!(e, Event::KindServed { kind, .. } if kind == "Widget"))
        .expect("the end of the wait must be announced");
    assert!(waiting < served, "{events:?}");
}

#[tokio::test]
async fn discovery_failing_mid_wait_is_not_reported_as_the_kind_being_served() {
    let reactor = Arc::new(MockReactor::new());
    reactor.mark_not_served("Widget");
    let runner = Runner::new(reactor.clone());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let breaker = reactor.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        breaker.mark_scope_unresolvable("Widget");
    });

    let result = runner
        .run_scenario(
            "test",
            &single_manifest_scenario("widget.yaml"),
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let mut waited = false;
    while let Ok(event) = rx.try_recv() {
        waited |= matches!(event, Event::KindWaiting { .. });
        assert!(!matches!(event, Event::KindServed { .. }), "{event:?}");
    }
    assert!(waited, "the wait must have started before discovery failed");
}

#[tokio::test]
async fn an_apply_of_a_served_kind_announces_no_wait() {
    let reactor = Arc::new(MockReactor::new());
    let runner = Runner::new(reactor.clone());
    let (tx, mut rx) = mpsc::unbounded_channel();

    let result = runner
        .run_scenario(
            "test",
            &single_manifest_scenario("widget.yaml"),
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.passed);
    while let Ok(event) = rx.try_recv() {
        assert!(
            !matches!(event, Event::KindWaiting { .. } | Event::KindServed { .. }),
            "{event:?}"
        );
    }
}

#[tokio::test]
async fn an_apply_fails_at_the_deadline_naming_the_kind_the_cluster_does_not_serve() {
    let reactor = Arc::new(MockReactor::new());
    reactor.mark_not_served("Widget");
    let runner = Runner::new(reactor.clone());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let opts = RunOptions {
        pause_on_failure: None,
        timeout: Duration::from_millis(300),
        ..default_opts()
    };

    let result = runner
        .run_scenario(
            "test",
            &single_manifest_scenario("widget.yaml"),
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures"),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let mut error = None;
    while let Ok(event) = rx.try_recv() {
        if let Event::TaskFailed { error: e, .. } = event {
            error = Some(e);
        }
    }
    let error = error.expect("the task must fail");
    assert!(
        error.contains("the cluster does not serve Widget (example.com/v1alpha1)"),
        "{error}"
    );
}

#[tokio::test]
async fn a_kind_nothing_installs_fails_after_the_short_wait_not_the_deadline() {
    let reactor = Arc::new(MockReactor::new());
    reactor.mark_not_served("Widget");
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();
    let opts = RunOptions {
        pause_on_failure: None,
        timeout: jig_core::executor::UNEXPECTED_KIND_WAIT * 4,
        ..default_opts()
    };
    let start = std::time::Instant::now();

    let result = runner
        .run_scenario(
            "test",
            &single_manifest_scenario("widget.yaml"),
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures"),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let elapsed = start.elapsed();
    assert!(
        elapsed >= jig_core::executor::UNEXPECTED_KIND_WAIT
            && elapsed < jig_core::executor::UNEXPECTED_KIND_WAIT * 2,
        "{elapsed:?}"
    );
}

/// One task, one step, with these facts, under a short deadline. Whether it passed.
async fn passes(
    reactor: Arc<MockReactor>,
    step: Step,
    if_condition: Option<&str>,
    facts: &jig_core::facts::ClusterFacts,
) -> bool {
    let runner = Runner::new(reactor);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(200);
    opts.poll_interval = Duration::from_millis(20);
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "only".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![step],
            if_condition: if_condition.map(str::to_string),
            vars: HashMap::default(),
        }],
        known_defect: None,
    };
    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &opts,
            &HashMap::new(),
            facts,
            tx,
        )
        .await
        .expect("a failing task must fail the run, not error it")
        .passed
}

/// A `manifests:` step that applies nothing is almost always a file emptied by mistake, so it
/// fails rather than reading as done.
#[tokio::test]
async fn a_manifest_with_no_documents_fails_its_step() {
    let reactor = Arc::new(MockReactor::new());
    let runner = Runner::new(reactor.clone());
    let (tx, rx) = mpsc::unbounded_channel();
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "install".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![manifests_step("empty.yaml")],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(
        e,
        Event::TaskFailed { error, .. }
            if error == "empty.yaml has no documents, so the step would apply and assert nothing"
    )));
}

/// A list the schema keys is matched element by element on its key, wherever the element sits in
/// the live object. Without the key the same assertion compares by position and fails.
#[tokio::test]
async fn a_keyed_list_matches_by_key_not_by_position() {
    let live: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: v1\nkind: Pod\nmetadata:\n  name: keyed\nspec:\n  containers:\n    - name: main\n      env:\n        - name: FIRST\n          value: \"1\"\n        - name: SECOND\n          value: \"2\"\n",
    )
    .unwrap();
    let keyed = jig_core::assertion::ListKeys::from([
        ("spec.containers".to_string(), vec!["name".to_string()]),
        ("spec.containers.env".to_string(), vec!["name".to_string()]),
    ]);

    for (keys, expected) in [(keyed, true), (jig_core::assertion::ListKeys::new(), false)] {
        let reactor = Arc::new(MockReactor::new());
        reactor.set_resource("v1", "Pod", "keyed", live.clone());
        reactor.set_list_keys(keys.clone());

        let passed = passes(
            reactor,
            manifests_step("keyed-env.yaml"),
            None,
            &jig_core::facts::ClusterFacts::detect(&[]),
        )
        .await;

        assert_eq!(passed, expected, "with list keys {keys:?}");
    }
}

/// `if:` reads the facts detected from the cluster's API groups, so the same task runs on one
/// cluster and is skipped on another.
#[tokio::test]
async fn a_task_gated_on_a_fact_runs_only_where_the_cluster_has_it() {
    for (groups, runs) in [(["route.openshift.io/v1"], true), (["apps/v1"], false)] {
        let reactor = Arc::new(MockReactor::new());
        reactor.set_api_groups(&groups);
        reactor.set_command_result("echo on-openshift", 0, "", "");
        let facts = jig_core::facts::ClusterFacts::detect(
            &jig_core::reactor::Reactor::api_groups(reactor.as_ref())
                .await
                .unwrap(),
        );

        let passed = passes(
            reactor.clone(),
            run_step("echo on-openshift"),
            Some("facts.cluster.openshift"),
            &facts,
        )
        .await;

        assert!(passed, "a skipped task does not fail the run");
        assert_eq!(
            reactor
                .commands()
                .contains(&"echo on-openshift".to_string()),
            runs,
            "API groups {groups:?}"
        );
    }
}

#[tokio::test]
async fn a_multi_line_event_message_is_printed_on_one_line() {
    let reactor = MockReactor::new();
    reactor.set_warning_events(&[jig_core::reactor::ClusterEvent {
        event_type: "Warning".to_string(),
        reason: "Unhealthy".to_string(),
        object: "Pod/test-zk-server-default-0".to_string(),
        message: "Readiness probe failed: bash: connect: Connection refused\nbash: line 1: \
                  /dev/tcp/127.0.0.1/2282: Connection refused\n"
            .to_string(),
        count: 4,
        age: Some(Duration::from_secs(5)),
    }]);

    let diff = failure_diagnostics(reactor).await;
    assert!(
        diff.contains(
            "Pod/test-zk-server-default-0 Unhealthy: Readiness probe failed: bash: connect: \
             Connection refused / bash: line 1: /dev/tcp/127.0.0.1/2282: Connection refused (x4)"
        ),
        "{diff}"
    );
}

#[tokio::test]
async fn what_the_pods_ran_is_read_before_teardown() {
    let reactor = MockReactor::new();
    reactor.set_pod_images(&[
        (
            "oci.stackable.tech/sdp/zookeeper:3.9.5-stackable26.7.0",
            "oci.stackable.tech/sdp/zookeeper@sha256:aaa",
        ),
        (
            "oci.stackable.tech/sdp/zookeeper:3.9.5-stackable26.7.0",
            "oci.stackable.tech/sdp/zookeeper@sha256:bbb",
        ),
    ]);
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "empty".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    };

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(empty_config()),
            Path::new("."),
            &default_opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let events = collect_events(rx);
    let images = events
        .iter()
        .position(|e| matches!(e, Event::PodImages { .. }));
    let cleanup = events
        .iter()
        .position(|e| matches!(e, Event::CleanupStarted));
    assert!(images.unwrap() < cleanup.unwrap());
    let Some(Event::PodImages { images }) = images.map(|i| &events[i]) else {
        unreachable!()
    };
    // A tag that moved between two pods' pulls keeps both digests.
    assert_eq!(
        images["oci.stackable.tech/sdp/zookeeper:3.9.5-stackable26.7.0"].len(),
        2
    );
}
