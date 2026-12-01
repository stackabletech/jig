//! What a combination reports when Ctrl+C arrives after one of its tasks failed.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global, and setting it poisons every other test sharing the process.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::{Event, MatrixEvent},
    executor::{CleanupMode, RunOptions},
    matrix_runner::{MatrixOptions, MatrixRunner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

/// The failure is the verdict: the combination is failed rather than skipped as interrupted, and
/// the task the signal stopped still says it was cancelled.
#[tokio::test]
async fn a_combination_that_failed_before_the_interrupt_is_failed() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("exit 1", 1, "", "boom");
    let config: Config = yaml_serde::from_str("consts: {}\ndimensions: {}\n").unwrap();
    // `slow` waits on assertions that never match, so it is running when the signal arrives.
    let scenario: Scenario = yaml_serde::from_str(
        r"
tasks:
  - id: broken
    steps:
      - run: exit 1
  - id: slow
    steps:
      - manifests: three-asserts.yaml
",
    )
    .unwrap();
    let opts = RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(30),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    };
    let (tx, mut rx) = mpsc::unbounded_channel();

    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        jig_core::interrupt::mark_interrupted();
    });

    let result = MatrixRunner::run(
        "test",
        &scenario,
        &RunConfig::from(config.clone()),
        Path::new("tests/fixtures/simple/tests/smoke"),
        &opts,
        &MatrixOptions {
            parallel: 1,
            repeat: 1,
        },
        &[HashMap::new()],
        &jig_core::facts::ClusterFacts::detect(&[]),
        reactor,
        tx,
    )
    .await
    .unwrap();

    assert!(jig_core::interrupt::is_interrupted());
    assert_eq!((result.failed, result.skipped), (1, 0));
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, MatrixEvent::CombinationFinished { passed: false, .. })),
        "{events:#?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            MatrixEvent::Scenario {
                event: Event::TaskCancelled { task_id, .. },
                ..
            } if task_id == "slow"
        )),
        "{events:#?}"
    );
}
