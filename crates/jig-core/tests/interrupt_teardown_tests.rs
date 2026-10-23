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
    config::{Config, Scenario, Task},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

/// An interrupted scenario tears its own namespace down under `--cleanup on-success`.
///
/// The signal handler tears down only the namespaces registered when it looks, and one whose
/// creation was still in flight then is not among them.
#[tokio::test]
async fn an_interrupted_scenario_tears_down_under_on_success() {
    jig_core::interrupt::mark_interrupted();
    let reactor = Arc::new(MockReactor::new());
    let runner = Runner::new(reactor.clone());
    let (tx, _rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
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
    };
    let config = Config {
        consts: HashMap::new(),
        dimensions: HashMap::new(),
        presets: HashMap::new(),
        default_preset: None,
        namespace: jig_core::config::NamespaceConfig::default(),
        cluster_scoped: jig_core::config::ClusterScopedConfig::default(),
        unserved_kinds: jig_core::config::UnservedKindsConfig::default(),
        command_line: jig_core::config::CommandLineValues::default(),
    };
    let opts = RunOptions {
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::OnSuccess,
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
            &config,
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();

    assert!(result.cancelled);
    assert!(
        reactor
            .teardown_log()
            .contains(&"delete_namespace".to_string()),
        "{:?}",
        reactor.teardown_log()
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
