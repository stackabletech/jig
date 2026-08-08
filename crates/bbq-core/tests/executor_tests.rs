use bbq_core::config::{Config, Scenario, Step, Task};
use bbq_core::events::Event;
use bbq_core::executor::{CleanupMode, RunOptions, Runner};
use bbq_core::reactor::MockReactor;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

fn default_opts() -> RunOptions {
    RunOptions {
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
    }
}

fn empty_config() -> Config {
    Config {
        consts: HashMap::new(),
        dimensions: HashMap::new(),
        presets: HashMap::new(),
        default_preset: None,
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
        dimensions: vec![],
        tasks: vec![Task {
            id: "empty".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
        }],
    };

    let result = runner
        .run_scenario("test", &scenario, &empty_config(), Path::new("."), &default_opts(), &HashMap::new(), tx)
        .await
        .unwrap();

    assert!(result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(e, Event::ScenarioStarted { .. })));
    assert!(has_event(&events, |e| matches!(e, Event::CleanupStarted)));
    assert!(has_event(&events, |e| matches!(e, Event::CleanupCompleted)));
    assert!(has_event(&events, |e| matches!(e, Event::ScenarioCompleted { passed: true, .. })));
}

#[tokio::test]
async fn executor_applies_manifests() {
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        dimensions: vec![],
        tasks: vec![Task {
            id: "setup".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Manifests("setup/rbac.yaml".to_string())],
            if_condition: None,
        }],
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario("test", &scenario, &empty_config(), test_dir, &default_opts(), &HashMap::new(), tx)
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
    let expected: serde_yaml::Value = serde_yaml::from_str(
        "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: zookeeper-server-default\nstatus:\n  readyReplicas: 1\n  replicas: 1",
    )
    .unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", expected);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        dimensions: vec![],
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Manifests("zookeeper.yaml".to_string())],
            if_condition: None,
        }],
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario("test", &scenario, &empty_config(), test_dir, &default_opts(), &HashMap::new(), tx)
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
    let wrong: serde_yaml::Value = serde_yaml::from_str(
        "status:\n  readyReplicas: 0\n  replicas: 1",
    )
    .unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", wrong);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.timeout = Duration::from_millis(200);
    opts.poll_interval = Duration::from_millis(50);

    let scenario = Scenario {
        dimensions: vec![],
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Manifests("zookeeper.yaml".to_string())],
            if_condition: None,
        }],
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario("test", &scenario, &empty_config(), test_dir, &opts, &HashMap::new(), tx)
        .await
        .unwrap();

    assert!(!result.passed);
    assert_eq!(result.tasks_failed, 1);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(e, Event::TaskFailed { .. })));
}

#[tokio::test]
async fn executor_dag_ordering() {
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        dimensions: vec![],
        tasks: vec![
            Task {
                id: "first".to_string(),
                needs: vec![],
                timeout: None,
                steps: vec![],
                if_condition: None,
            },
            Task {
                id: "second".to_string(),
                needs: vec!["first".to_string()],
                timeout: None,
                steps: vec![],
                if_condition: None,
            },
        ],
    };

    let result = runner
        .run_scenario("test", &scenario, &empty_config(), Path::new("."), &default_opts(), &HashMap::new(), tx)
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
        dimensions: vec![],
        tasks: vec![Task {
            id: "cmd".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Run("echo hello\n".to_string())],
            if_condition: None,
        }],
    };

    let result = runner
        .run_scenario("test", &scenario, &empty_config(), Path::new("."), &default_opts(), &HashMap::new(), tx)
        .await
        .unwrap();

    assert!(result.passed);
    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(e, Event::RunCompleted { exit_code: 0, .. })));
}

#[tokio::test]
async fn executor_cleanup_on_success_only() {
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.cleanup = CleanupMode::OnSuccess;

    let scenario = Scenario {
        dimensions: vec![],
        tasks: vec![Task {
            id: "ok".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
        }],
    };

    let _ = runner
        .run_scenario("test", &scenario, &empty_config(), Path::new("."), &opts, &HashMap::new(), tx)
        .await
        .unwrap();

    let events = collect_events(rx);
    assert!(has_event(&events, |e| matches!(e, Event::CleanupStarted)));
}

#[tokio::test]
async fn executor_no_cleanup_on_failure_with_on_success_mode() {
    let reactor = MockReactor::new();
    // Set wrong resource so assertion fails
    let wrong: serde_yaml::Value = serde_yaml::from_str("status:\n  ready: false").unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", wrong);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.cleanup = CleanupMode::OnSuccess;
    opts.timeout = Duration::from_millis(200);
    opts.poll_interval = Duration::from_millis(50);

    let scenario = Scenario {
        dimensions: vec![],
        tasks: vec![Task {
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Manifests("zookeeper.yaml".to_string())],
            if_condition: None,
        }],
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario("test", &scenario, &empty_config(), test_dir, &opts, &HashMap::new(), tx)
        .await
        .unwrap();

    assert!(!result.passed);
    let events = collect_events(rx);
    assert!(!has_event(&events, |e| matches!(e, Event::CleanupStarted)));
}

#[tokio::test]
async fn cleanup_failure_is_reported_not_swallowed() {
    let reactor = MockReactor::new();
    reactor.fail_namespace_deletion("namespace stuck in Terminating");

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        dimensions: vec![],
        tasks: vec![Task {
            id: "noop".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: None,
        }],
    };

    let result = runner
        .run_scenario("test", &scenario, &empty_config(), Path::new("."), &default_opts(), &HashMap::new(), tx)
        .await
        .unwrap();

    // The test itself passed; only cleanup failed.
    assert!(result.passed);

    let events = collect_events(rx);
    assert!(
        has_event(&events, |e| matches!(e, Event::CleanupFailed { .. })),
        "a failed namespace deletion must be reported, not discarded"
    );
    assert!(
        !has_event(&events, |e| matches!(e, Event::CleanupCompleted)),
        "cleanup must not report success when the delete failed"
    );
}

#[tokio::test]
async fn executor_fail_fast_does_not_run_remaining_independent_tasks() {
    let reactor = MockReactor::new();
    // No resources configured, so assertions will fail
    let wrong: serde_yaml::Value = serde_yaml::from_str("status:\n  ready: false").unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", wrong);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, rx) = mpsc::unbounded_channel();

    let mut opts = default_opts();
    opts.fail_fast = true;
    opts.timeout = Duration::from_millis(200);
    opts.poll_interval = Duration::from_millis(50);

    // ready_tasks() sorts alphabetically, so the failing task runs first and the independent
    // one is still pending when fail-fast kicks in.
    let scenario = Scenario {
        dimensions: vec![],
        tasks: vec![
            Task {
                id: "aaa-fails".to_string(),
                needs: vec![],
                timeout: None,
                steps: vec![Step::Manifests("zookeeper.yaml".to_string())],
                if_condition: None,
            },
            Task {
                id: "zzz-independent".to_string(),
                needs: vec![],
                timeout: None,
                steps: vec![],
                if_condition: None,
            },
        ],
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario("test", &scenario, &empty_config(), test_dir, &opts, &HashMap::new(), tx)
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
