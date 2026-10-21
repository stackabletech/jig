use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, Scenario},
    events::MatrixEvent,
    executor::{CleanupMode, RunOptions},
    matrix_runner::{MatrixOptions, MatrixRunner},
    reactor::MockReactor,
};

fn default_opts() -> RunOptions {
    RunOptions {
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

#[tokio::test]
async fn matrix_runner_streams_events_while_combinations_are_still_running() {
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
  - id: wait
    steps:
      - manifests: slow.yaml
",
    )
    .unwrap();

    let reactor = MockReactor::new();
    // Ready only after 400ms, so the first combination is still in flight when we assert.
    let ready: yaml_serde::Value = yaml_serde::from_str(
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
        HashMap::from([("use_tls".to_string(), yaml_serde::Value::Bool(true))]),
        HashMap::from([("use_tls".to_string(), yaml_serde::Value::Bool(false))]),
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

    let delay = first_scenario_event.expect("a scenario event must have been emitted");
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
",
    )
    .unwrap();

    let reactor = Arc::new(MockReactor::new());
    let matrix_opts = MatrixOptions { parallel: 1 };

    let combinations = vec![
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), yaml_serde::Value::Bool(true));
            m
        },
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), yaml_serde::Value::Bool(false));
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
  - id: zk
    steps:
      - manifests: zookeeper.yaml
",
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
            m.insert("use_tls".to_string(), yaml_serde::Value::Bool(true));
            m
        },
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), yaml_serde::Value::Bool(false));
            m
        },
    ];

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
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
        tx,
    )
    .await
    .unwrap();

    // `failed >= 1` alone passes when fail-fast does nothing at all: both combinations fail on
    // their own, so the count is met either way. What distinguishes the two is that the second
    // combination never ran.
    assert_eq!(
        (result.failed, result.skipped, result.total),
        (1, 1, 2),
        "the first combination fails and the second must be abandoned, not run"
    );

    let mut skipped_reasons = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let MatrixEvent::CombinationSkipped { index, reason } = event {
            skipped_reasons.push((index, reason));
        }
    }
    assert_eq!(
        skipped_reasons,
        vec![(1, "fail-fast".to_string())],
        "an abandoned combination must say so, or every consumer keyed on start and finish shows \
         it running forever"
    );
}
