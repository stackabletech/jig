use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::{Event, MatrixEvent},
    executor::{CleanupMode, RunOptions},
    matrix_runner::{MatrixOptions, MatrixRunner},
    reactor::MockReactor,
};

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
            &RunConfig::from(config.clone()),
            &test_dir,
            &opts,
            &MatrixOptions {
                parallel: 1,
                repeat: 1,
            },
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

/// A combination that panics is one failed combination. The rest still run and are counted, and
/// it gets a terminal event like any other.
#[tokio::test]
async fn a_combination_that_panics_fails_alone() {
    let config: Config =
        yaml_serde::from_str("consts: {}\ndimensions:\n  use_tls:\n    type: bool\n").unwrap();
    let scenario: Scenario = yaml_serde::from_str(
        "dimensions:\n  - use_tls\ntasks:\n  - id: t\n    steps:\n      - run: 'true'\n",
    )
    .unwrap();
    let reactor = MockReactor::new();
    reactor.set_command_result("true", 0, "", "");
    reactor.panic_on_next_namespace_creation();
    let combinations = vec![
        HashMap::from([("use_tls".to_string(), yaml_serde::Value::Bool(true))]),
        HashMap::from([("use_tls".to_string(), yaml_serde::Value::Bool(false))]),
    ];
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let result = MatrixRunner::run(
        "panics",
        &scenario,
        &RunConfig::from(config.clone()),
        Path::new("tests/fixtures/simple/tests/smoke"),
        &default_opts(),
        &MatrixOptions {
            parallel: 1,
            repeat: 1,
        },
        &combinations,
        &jig_core::facts::ClusterFacts::detect(&[]),
        Arc::new(reactor),
        tx,
    )
    .await
    .expect("one combination panicking must not fail the whole run");

    assert_eq!((result.passed, result.failed), (1, 1));
    let mut errored = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let MatrixEvent::CombinationErrored { index, error } = event {
            errored.push((index, error));
        }
    }
    assert_eq!(errored.len(), 1, "{errored:?}");
    assert_eq!(errored[0].0, 0);
    assert!(errored[0].1.contains("panicked"), "{errored:?}");
}

/// The panic is seen while its neighbour is still running, so fail-fast stops the next combination
/// starting and the panicked one is reported at once rather than when the neighbour finishes.
#[tokio::test]
async fn a_panic_stops_a_fail_fast_run_without_waiting_for_its_neighbour() {
    let config: Config = yaml_serde::from_str(
        "consts: {}\ndimensions:\n  version:\n    values: [a, b, c]\n    default: a\n",
    )
    .unwrap();
    let scenario: Scenario = yaml_serde::from_str(
        "dimensions:\n  - version\ntasks:\n  - id: t\n    steps:\n      - run: wait\n",
    )
    .unwrap();
    let reactor = MockReactor::new();
    // Whichever combination does not panic runs until its 2s deadline.
    reactor.hang_command("wait");
    reactor.panic_on_next_namespace_creation();
    let combinations: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(|v| HashMap::from([("version".to_string(), yaml_serde::Value::from(v))]))
        .collect();
    let mut opts = default_opts();
    opts.fail_fast = true;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let started = std::time::Instant::now();
    let run = tokio::spawn(async move {
        MatrixRunner::run(
            "panics",
            &scenario,
            &RunConfig::from(config.clone()),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &opts,
            &MatrixOptions {
                parallel: 2,
                repeat: 1,
            },
            &combinations,
            &jig_core::facts::ClusterFacts::detect(&[]),
            Arc::new(reactor),
            tx,
        )
        .await
    });

    let mut errored_after = None;
    let mut skipped = Vec::new();
    while let Some(event) = rx.recv().await {
        match event {
            MatrixEvent::CombinationErrored { .. } => {
                errored_after.get_or_insert_with(|| started.elapsed());
            }
            MatrixEvent::CombinationSkipped { index, reason } => skipped.push((index, reason)),
            _ => {}
        }
    }
    let result = run.await.unwrap().unwrap();

    let errored_after = errored_after.expect("the panic must be reported");
    assert!(
        errored_after < Duration::from_secs(1),
        "reported after {errored_after:?}, as late as the neighbour's 2s deadline"
    );
    assert_eq!(skipped, [(2, "fail-fast".to_string())]);
    assert_eq!((result.failed, result.skipped), (2, 1));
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
    let matrix_opts = MatrixOptions {
        parallel: 1,
        repeat: 1,
    };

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
        &RunConfig::from(config.clone()),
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

    let matrix_opts = MatrixOptions {
        parallel: 1,
        repeat: 1,
    };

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
        &RunConfig::from(config.clone()),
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

/// A combination's duration is the test's, as a run of one combination reports it, so the time its
/// teardown takes is not in it.
#[tokio::test]
async fn a_combination_lasts_as_long_as_its_test_without_teardown() {
    let config: Config = yaml_serde::from_str("consts: {}\n").unwrap();
    let scenario: Scenario =
        yaml_serde::from_str("tasks:\n  - id: t\n    steps:\n      - run: 'true'\n").unwrap();
    let reactor = MockReactor::new();
    reactor.set_command_result("true", 0, "", "");
    // Gone after six checks at the 50ms poll interval, so teardown outlasts the test.
    reactor.keep_namespace_terminating_for(6);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    MatrixRunner::run(
        "teardown",
        &scenario,
        &RunConfig::from(config.clone()),
        Path::new("tests/fixtures/simple/tests/smoke"),
        &default_opts(),
        &MatrixOptions {
            parallel: 1,
            repeat: 1,
        },
        &[HashMap::new()],
        &jig_core::facts::ClusterFacts::detect(&[]),
        Arc::new(reactor),
        tx,
    )
    .await
    .unwrap();

    let (mut test, mut cleanup, mut combination) = (None, None, None);
    while let Ok(event) = rx.try_recv() {
        match event {
            MatrixEvent::Scenario {
                event: Event::ScenarioCompleted { elapsed, .. },
                ..
            } => test = Some(elapsed),
            MatrixEvent::Scenario {
                event: Event::CleanupCompleted { elapsed },
                ..
            } => cleanup = Some(elapsed),
            MatrixEvent::CombinationFinished { elapsed, .. } => combination = Some(elapsed),
            _ => {}
        }
    }
    let cleanup = cleanup.expect("teardown must have completed");
    assert!(cleanup >= Duration::from_millis(200), "{cleanup:?}");
    assert_eq!(combination, test);
}

/// Every combination runs once per round, each attempt in a namespace of its own, so a run cut
/// short has covered every combination it could at least once.
#[tokio::test]
async fn repeat_runs_every_combination_once_per_round_in_its_own_namespace() {
    let config: Config = yaml_serde::from_str(
        "consts: {}\ndimensions:\n  version:\n    values: [a, b]\n    default: a\n",
    )
    .unwrap();
    let scenario: Scenario = yaml_serde::from_str(
        "dimensions:\n  - version\ntasks:\n  - id: t\n    steps:\n      - run: 'true'\n",
    )
    .unwrap();
    let reactor = MockReactor::new();
    reactor.set_command_result("true", 0, "", "");
    let combinations: Vec<_> = ["a", "b"]
        .into_iter()
        .map(|v| HashMap::from([("version".to_string(), yaml_serde::Value::from(v))]))
        .collect();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let result = MatrixRunner::run(
        "repeated",
        &scenario,
        &RunConfig::from(config.clone()),
        Path::new("tests/fixtures/simple/tests/smoke"),
        &default_opts(),
        &MatrixOptions {
            parallel: 2,
            repeat: 3,
        },
        &combinations,
        &jig_core::facts::ClusterFacts::detect(&[]),
        Arc::new(reactor),
        tx,
    )
    .await
    .unwrap();

    assert_eq!((result.total, result.passed), (6, 6));
    let mut planned = None;
    let mut namespaces = std::collections::BTreeSet::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            MatrixEvent::Planned {
                combinations,
                attempts,
                repeat,
                ..
            } => planned = Some((combinations, attempts, repeat)),
            MatrixEvent::Scenario {
                event: Event::ScenarioStarted { namespace, .. },
                ..
            } => {
                namespaces.insert(namespace);
            }
            _ => {}
        }
    }
    let (planned, attempts, repeat) = planned.expect("Planned is emitted first");
    let values: Vec<&str> = planned.iter().map(|dims| dims[0].1.as_str()).collect();
    assert_eq!(values, ["a", "b", "a", "b", "a", "b"]);
    assert_eq!(attempts, [1, 1, 2, 2, 3, 3]);
    assert_eq!(repeat, 3);
    assert_eq!(namespaces.len(), 6, "{namespaces:?}");
}
