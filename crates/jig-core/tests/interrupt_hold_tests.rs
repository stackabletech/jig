//! What a `manifests:` step reports about a `remains:` hold that Ctrl+C stopped.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global, and setting it poisons every other test sharing the process.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, ManifestsStep, RunConfig, Scenario, Step, Task},
    events::{Event, StepOutcome},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

/// A hold the signal stopped proved nothing either way, so the step is cancelled and no
/// assertion is reported as failed.
#[tokio::test]
async fn an_interrupted_hold_cancels_the_step() {
    let reactor = MockReactor::new();
    let ready: yaml_serde::Value = yaml_serde::from_str(
        "apiVersion: apps/v1\nkind: StatefulSet\nmetadata:\n  name: zookeeper-server-default\nstatus:\n  readyReplicas: 1\n  replicas: 1",
    )
    .unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", ready);
    let runner = Runner::new(Arc::new(reactor));
    let (tx, mut rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "install".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Manifests(ManifestsStep {
                path: "zookeeper.yaml".to_string(),
                timeout: None,
                remains: Some(Duration::from_mins(1)),
                rejected: None,
                service_account: None,
            })],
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
    // A deadline far beyond the interrupt, so the hold can only end because of it.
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

    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        jig_core::interrupt::mark_interrupted();
    });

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
    assert!(result.cancelled);

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        events.iter().any(|e| matches!(e, Event::Holding { .. })),
        "the hold must have started: {events:#?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::AssertionFailed { .. })),
        "{events:#?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            Event::StepFinished {
                outcome: StepOutcome::Cancelled,
                ..
            }
        )),
        "{events:#?}"
    );
    let reason = events.iter().find_map(|e| match e {
        Event::TaskCancelled { reason, .. } => Some(reason.as_str()),
        _ => None,
    });
    assert_eq!(
        reason,
        Some("interrupted while holding 1 assertion(s) in zookeeper.yaml")
    );
}
