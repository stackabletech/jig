//! An interrupted combination keeps the verdict it would have without `known_defect:`.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global, and setting it poisons every other test sharing the process.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

/// `verify` fails, then Ctrl+C arrives while `later` runs: a failure before the signal, which
/// without the marker is a failed combination.
#[tokio::test]
async fn a_failure_before_the_interrupt_is_not_an_expected_failure() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("fail", 1, "", "connection accepted over plain HTTP");
    reactor.set_command_result("pass", 0, "", "");
    reactor.interrupt_during_command("pass");
    let scenario: Scenario = yaml_serde::from_str(
        "known_defect:
  ref: https://github.com/stackabletech/example/issues/1
  reason: fails
tasks:
  - id: verify
    steps:
      - run: fail
  - id: later
    steps:
      - run: pass",
    )
    .expect("the scenario parses");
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
    let (tx, _rx) = mpsc::unbounded_channel();

    let result = Runner::new(reactor)
        .run_scenario(
            "smoke",
            &scenario,
            &RunConfig::from(config),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the scenario runs");

    assert!(jig_core::interrupt::is_interrupted());
    assert!(!result.cancelled);
    assert!(!result.passed);
    assert_eq!(result.known_defect, None);
}
