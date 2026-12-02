use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario, resolve_dimensions},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

/// Full pipeline test: load YAML from fixtures, build DAG, execute with MockReactor,
/// collect events, verify the complete flow.
#[tokio::test]
async fn end_to_end_smoke_test_with_mock_reactor() {
    // Load config
    let config = Config::from_file(Path::new("tests/fixtures/simple/jig.yaml")).unwrap();
    assert_eq!(config.consts.get("zookeeper_version").unwrap(), "3.9.4");

    // Load scenario
    let scenario =
        Scenario::from_file(Path::new("tests/fixtures/simple/tests/smoke/smoke.yaml")).unwrap();
    assert_eq!(scenario.tasks.len(), 4);

    // Set up mock reactor with resources that assertions will match against
    let reactor = MockReactor::new();

    // The zookeeper.yaml fixture has an assertion for StatefulSet/zookeeper-server-default
    // with status.readyReplicas: 1 and status.replicas: 1
    let zk_sts: yaml_serde::Value = yaml_serde::from_str(
        r"
apiVersion: apps/v1
kind: StatefulSet
metadata:
  name: zookeeper-server-default
status:
  readyReplicas: 1
  replicas: 1
",
    )
    .unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", zk_sts);

    // Manifests only, no `run:`. A command is rendered with the generated namespace and the mock
    // matches commands exactly, so this test cannot register a result for one. What it is checking
    // is that the DAG applies each task's manifests in dependency order.
    let simple_scenario: Scenario = yaml_serde::from_str(
        r"
tasks:
  - id: setup
    steps:
      - manifests: setup/rbac.yaml
  - id: zookeeper
    needs: [setup]
    steps:
      - manifests: zookeeper.yaml
",
    )
    .unwrap();

    let runner = Runner::new(Arc::new(reactor));
    let (tx, mut rx) = mpsc::unbounded_channel();

    let opts = RunOptions {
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
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "smoke",
            &simple_scenario,
            &RunConfig::from(config.clone()),
            test_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    // Collect all events
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }

    // Verify result
    assert!(result.passed, "scenario should pass");
    assert_eq!(result.tasks_passed, 2);
    assert_eq!(result.tasks_failed, 0);
    assert_eq!(result.tasks_skipped, 0);

    // Verify event flow
    // 1. ScenarioStarted
    assert!(matches!(&events[0], Event::ScenarioStarted { name, .. } if name == "smoke"));

    // 2. Tasks execute in order: setup before zookeeper
    let task_starts: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::TaskStarted { task_id } => Some(task_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(task_starts, vec!["setup", "zookeeper"]);

    // 3. Both tasks completed
    let task_completes: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::TaskCompleted { task_id } => Some(task_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(task_completes, vec!["setup", "zookeeper"]);

    // 4. Assertion matched for zookeeper
    assert!(events.iter().any(|e| matches!(
        e,
        Event::AssertionMatched { kind, name, .. }
        if kind == "StatefulSet" && name == "zookeeper-server-default"
    )));

    // 5. Cleanup happened
    assert!(events.iter().any(|e| matches!(e, Event::CleanupStarted)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::CleanupCompleted { .. }))
    );

    // 6. Scenario completed
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ScenarioCompleted { passed: true, .. }))
    );
}

#[tokio::test]
async fn end_to_end_assertion_failure_skips_dependents() {
    let config = Config {
        operators: std::collections::BTreeMap::new(),
        teardown: None,
        consts: HashMap::new(),
        dimensions: HashMap::new(),
        presets: HashMap::new(),
        default_preset: None,
        namespace: jig_core::config::NamespaceConfig::default(),
        cluster_scoped: jig_core::config::ClusterScopedConfig::default(),
        unserved_kinds: jig_core::config::UnservedKindsConfig::default(),
    };

    let scenario: Scenario = yaml_serde::from_str(
        r"
tasks:
  - id: zookeeper
    steps:
      - manifests: zookeeper.yaml
  - id: dependent
    needs: [zookeeper]
    steps: []
",
    )
    .unwrap();

    // Don't set up the right resource - assertion will fail
    let reactor = MockReactor::new();
    let wrong: yaml_serde::Value = yaml_serde::from_str("status:\n  readyReplicas: 0").unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", wrong);

    let runner = Runner::new(Arc::new(reactor));
    let (tx, mut rx) = mpsc::unbounded_channel();

    let opts = RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_millis(200),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "smoke",
            &scenario,
            &RunConfig::from(config.clone()),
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
    assert_eq!(result.tasks_skipped, 1);

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }

    // Verify dependent was skipped
    assert!(events.iter().any(|e| matches!(
        e,
        Event::TaskSkipped { task_id, .. } if task_id == "dependent"
    )));
}

#[tokio::test]
async fn end_to_end_demo_mode_skips_assertions() {
    let config = Config {
        operators: std::collections::BTreeMap::new(),
        teardown: None,
        consts: HashMap::new(),
        dimensions: HashMap::new(),
        presets: HashMap::new(),
        default_preset: None,
        namespace: jig_core::config::NamespaceConfig::default(),
        cluster_scoped: jig_core::config::ClusterScopedConfig::default(),
        unserved_kinds: jig_core::config::UnservedKindsConfig::default(),
    };

    let scenario: Scenario = yaml_serde::from_str(
        r"
tasks:
  - id: zookeeper
    steps:
      - manifests: zookeeper.yaml
",
    )
    .unwrap();

    // No resources configured - but assertions are disabled
    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, _rx) = mpsc::unbounded_channel();

    let opts = RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: false,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "smoke",
            &scenario,
            &RunConfig::from(config.clone()),
            test_dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    // Should pass because assertions are skipped in demo mode
    assert!(result.passed);
    assert_eq!(result.tasks_passed, 1);
}

/// A misspelt name would read as undefined, which is false, and skip the task while the case
/// passes. A dimension jig.yaml declares and the case does not list reads as undefined on purpose.
#[tokio::test]
async fn a_condition_naming_an_undeclared_dimension_fails_its_task() {
    let config: Config = yaml_serde::from_str(
        r"
consts: {}
dimensions:
  use_tls:
    type: bool
  shared_only:
    type: bool
",
    )
    .unwrap();

    let scenario: Scenario = yaml_serde::from_str(
        r"
dimensions:
  - use_tls
tasks:
  - id: misspelt
    if: dimensions.use_tsl
    steps: []
  - id: declared-elsewhere
    if: dimensions.shared_only
    steps: []
",
    )
    .unwrap();

    let runner = Runner::new(Arc::new(MockReactor::new()));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let dims =
        resolve_dimensions(&config.dimensions, &scenario.dimensions, &HashMap::new()).unwrap();
    let opts = RunOptions {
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
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config.clone()),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &opts,
            &dims,
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(!result.passed);
    assert_eq!(result.tasks_skipped, 1);
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    let failure = events.iter().find_map(|event| match event {
        Event::TaskFailed { task_id, error, .. } if task_id == "misspelt" => Some(error.clone()),
        _ => None,
    });
    let failure = failure.expect("the misspelt condition fails its task");
    assert!(
        failure
            .contains("'dimensions.use_tsl' is not a declared dimension. Did you mean 'use_tls'?"),
        "{failure}"
    );
    assert!(events.iter().any(
        |e| matches!(e, Event::TaskSkipped { task_id, .. } if task_id == "declared-elsewhere")
    ));
}

#[tokio::test]
async fn conditional_task_skipped_when_false() {
    let config: Config = yaml_serde::from_str(
        r"
consts: {}
dimensions:
  use_tls:
    type: bool
",
    )
    .unwrap();

    let scenario: Scenario = yaml_serde::from_str(
        r"
dimensions:
  - use_tls
tasks:
  - id: setup
    steps: []
  - id: install-certs
    needs: [setup]
    if: dimensions.use_tls
    steps: []
  - id: verify
    needs: [install-certs]
    steps: []
",
    )
    .unwrap();

    let reactor = MockReactor::new();
    let runner = Runner::new(Arc::new(reactor));
    let (tx, mut rx) = mpsc::unbounded_channel();

    let dims =
        resolve_dimensions(&config.dimensions, &scenario.dimensions, &HashMap::new()).unwrap();

    let opts = RunOptions {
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
    };

    let test_dir = Path::new("tests/fixtures/simple/tests/smoke");
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config.clone()),
            test_dir,
            &opts,
            &dims,
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    // install-certs should be skipped (use_tls=false by default)
    // BUT verify should still run (conditional skip doesn't cascade)
    assert!(result.passed);
    assert_eq!(result.tasks_passed, 2); // setup + verify
    assert_eq!(result.tasks_skipped, 1); // install-certs

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::TaskSkipped { task_id, .. } if task_id == "install-certs"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::TaskCompleted { task_id } if task_id == "verify"))
    );
}
