//! What a task reports when Ctrl+C arrives while its `vars:` binding is still being read.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global, and setting it poisons every other test sharing the process.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

/// A binding the signal stopped waiting for is a cancellation, not the task's failure.
#[tokio::test]
async fn a_var_still_unreadable_at_the_interrupt_cancels_the_task() {
    let reactor = MockReactor::new();
    reactor.interrupt_during_get("ConfigMap", "missing");
    let runner = Runner::new(Arc::new(reactor));
    let (tx, mut rx) = mpsc::unbounded_channel();

    let config: Config = yaml_serde::from_str("consts: {}\ndimensions: {}\n").unwrap();
    let scenario: Scenario = yaml_serde::from_str(
        r"
tasks:
  - id: read
    vars:
      value:
        apiVersion: v1
        kind: ConfigMap
        name: missing
        field: data.value
    steps:
      - run: echo {{ vars.value }}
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

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config.clone()),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(result.cancelled, "{events:#?}");
    assert_eq!(result.tasks_failed, 0, "{events:#?}");
    assert!(
        events.iter().any(|e| matches!(
            e,
            Event::TaskCancelled { task_id, reason }
                if task_id == "read" && reason.contains("var 'value'")
        )),
        "{events:#?}"
    );
}
