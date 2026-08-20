use jig_core::config::{Config, Scenario};
use jig_core::events::MatrixEvent;
use jig_core::executor::{CleanupMode, RunOptions};
use jig_core::matrix_runner::{MatrixOptions, MatrixRunner};
use jig_core::reactor::MockReactor;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn default_opts() -> RunOptions {
    RunOptions {
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_secs(60),
    }
}

#[tokio::test]
async fn matrix_runner_streams_events_while_combinations_are_still_running() {
    let config: Config = serde_yaml::from_str(
        r#"
consts: {}
dimensions:
  use_tls:
    type: bool
"#,
    )
    .unwrap();

    let scenario: Scenario = serde_yaml::from_str(
        r#"
dimensions:
  - use_tls
tasks:
  - id: wait
    steps:
      - manifests: slow.yaml
"#,
    )
    .unwrap();

    let reactor = MockReactor::new();
    // Ready only after 400ms, so the first combination is still in flight when we assert.
    let ready: serde_yaml::Value = serde_yaml::from_str(
        "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: slow\nstatus:\n  readyReplicas: 1",
    )
    .unwrap();
    reactor.set_resource_after(
        "apps/v1",
        "StatefulSet",
        "slow",
        Duration::from_millis(400),
        ready,
    );

    let combinations = vec![
        HashMap::from([("use_tls".to_string(), serde_yaml::Value::Bool(true))]),
        HashMap::from([("use_tls".to_string(), serde_yaml::Value::Bool(false))]),
    ];

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let opts = default_opts();
    let test_dir = Path::new("tests/fixtures/simple/tests/smoke").to_path_buf();

    let handle = tokio::spawn(async move {
        MatrixRunner::run(
            "slow-case",
            &scenario,
            &config,
            &test_dir,
            &opts,
            &MatrixOptions { parallel: 1 },
            &combinations,
            &jig_core::facts::ClusterFacts::detect(&[]),
            Arc::new(reactor),
            tx,
        )
        .await
    });

    // The first combination takes ~400ms waiting for its resource. Its scenario events must
    // arrive while it is still running, not once it has finished: the old renderer drained the
    // channel only after run_scenario returned.
    //
    // Timing is the only thing that separates the two — the event *order* is identical either
    // way, so asserting on ordering would pass against the buffered version.
    let started = std::time::Instant::now();
    let mut first_scenario_event = None;
    while let Some(event) = rx.recv().await {
        if matches!(event, MatrixEvent::Scenario { .. }) {
            first_scenario_event = Some(started.elapsed());
            break;
        }
    }

    let delay = first_scenario_event.expect("a scenario event should have been emitted");
    assert!(
        delay < Duration::from_millis(200),
        "first scenario event arrived after {delay:?}; the combination takes ~400ms, so this was \
         drained at the end rather than streamed"
    );

    let result = handle.await.unwrap().unwrap();
    assert_eq!(result.total, 2);
}

#[tokio::test]
async fn matrix_runner_runs_all_combinations() {
    let config: Config = serde_yaml::from_str(
        r#"
consts: {}
dimensions:
  use_tls:
    type: bool
"#,
    )
    .unwrap();

    let scenario: Scenario = serde_yaml::from_str(
        r#"
dimensions:
  - use_tls
tasks:
  - id: setup
    steps: []
"#,
    )
    .unwrap();

    let reactor = Arc::new(MockReactor::new());
    let matrix_opts = MatrixOptions { parallel: 1 };

    let combinations = vec![
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), serde_yaml::Value::Bool(true));
            m
        },
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), serde_yaml::Value::Bool(false));
            m
        },
    ];

    let result = MatrixRunner::run(
        "test",
        &scenario,
        &config,
        Path::new("tests/fixtures/simple/tests/smoke"),
        &default_opts(),
        &matrix_opts,
        &combinations,
        &jig_core::facts::ClusterFacts::detect(&[]),
        reactor,
        tokio::sync::mpsc::unbounded_channel().0,
    )
    .await
    .unwrap();

    assert_eq!(result.passed, 2);
    assert_eq!(result.failed, 0);
    assert_eq!(result.total, 2);
}

#[tokio::test]
async fn matrix_runner_fail_fast_stops_early() {
    let config: Config = serde_yaml::from_str(
        r#"
consts: {}
dimensions:
  use_tls:
    type: bool
"#,
    )
    .unwrap();

    let scenario: Scenario = serde_yaml::from_str(
        r#"
dimensions:
  - use_tls
tasks:
  - id: zk
    steps:
      - manifests: zookeeper.yaml
"#,
    )
    .unwrap();

    let reactor = Arc::new(MockReactor::new());

    let mut opts = default_opts();
    opts.fail_fast = true;
    opts.timeout = Duration::from_millis(200);

    let matrix_opts = MatrixOptions { parallel: 1 };

    let combinations = vec![
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), serde_yaml::Value::Bool(true));
            m
        },
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), serde_yaml::Value::Bool(false));
            m
        },
    ];

    let result = MatrixRunner::run(
        "test",
        &scenario,
        &config,
        Path::new("tests/fixtures/simple/tests/smoke"),
        &opts,
        &matrix_opts,
        &combinations,
        &jig_core::facts::ClusterFacts::detect(&[]),
        reactor,
        tokio::sync::mpsc::unbounded_channel().0,
    )
    .await
    .unwrap();

    assert!(result.failed >= 1);
    assert_eq!(result.total, 2);
}
