//! Teardown once Ctrl+C has arrived.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global. Every test here sets it before doing anything, so sharing it is harmless.

use std::{
    collections::HashMap,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use jig_core::{
    config::{Config, RunConfig, Scenario, Task},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

/// The signal handler tears nothing down, so the run path is the only one that removes an
/// interrupted scenario's namespace.
#[tokio::test]
async fn an_interrupted_scenario_tears_down_under_on_success() {
    assert!(interrupted_teardown(CleanupMode::OnSuccess).await);
}

#[tokio::test]
async fn an_interrupted_scenario_keeps_its_namespace_under_never() {
    assert!(!interrupted_teardown(CleanupMode::Never).await);
}

/// Whether the run path deleted the namespace of a scenario interrupted before its first task.
async fn interrupted_teardown(cleanup: CleanupMode) -> bool {
    jig_core::interrupt::mark_interrupted();
    let reactor = Arc::new(MockReactor::new());
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "never-runs".to_string(),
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
        cleanup,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(5),
        max_timeout: None,
        cleanup_timeout: Duration::from_secs(5),
        dump: None,
    };

    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config.clone()),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("an interrupted scenario still returns a result");

    assert!(result.cancelled);
    reactor
        .teardown_log()
        .contains(&"delete_namespace".to_string())
}

/// The signal handler exits a fixed grace after the cleanup timeout has passed since the signal,
/// so a teardown that started later still has to end by then, or the exit cuts off its
/// `helm uninstall`.
#[tokio::test]
async fn a_teardown_after_the_interrupt_ends_by_the_cleanup_timeout_since_the_signal() {
    jig_core::interrupt::mark_interrupted();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let cleanup_timeout = Duration::from_secs(5);

    let deadline = jig_core::interrupt::teardown_deadline(cleanup_timeout);

    assert!(
        deadline + Duration::from_millis(100) < Instant::now() + cleanup_timeout,
        "the deadline is counted from now, not from the signal"
    );
}

/// Teardown waits out a terminating namespace after the interrupt, where a test's wait would stop.
#[tokio::test]
async fn teardown_waits_for_the_namespace_through_the_interrupt() {
    jig_core::interrupt::mark_interrupted();
    let reactor = MockReactor::new();
    reactor.keep_namespace_terminating_for(3);

    jig_core::teardown::ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        Instant::now() + Duration::from_secs(5),
        Duration::from_millis(5),
        jig_core::teardown::DISCOVERY_FAILURE_GRACE,
        &|_| {},
    )
    .await
    .unwrap();

    assert!(
        jig_core::reactor::Reactor::namespace_status(&reactor, "jig-test")
            .await
            .unwrap()
            .is_none()
    );
}
