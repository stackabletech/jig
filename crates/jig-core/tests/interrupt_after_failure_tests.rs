//! What a `manifests:` step reports when Ctrl+C arrives after one of its assertions failed.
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

/// A failure reported before the signal stays the step's verdict and its task's: both are failed,
/// not cancelled, so the scenario is failed, and the assertions after the interrupted one are not
/// polled.
#[tokio::test]
async fn a_failure_before_the_interrupt_keeps_the_step_failed() {
    let reactor = MockReactor::new();
    reactor.interrupt_during_get("StatefulSet", "never-ready-b");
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
            // Short, so the first assertion fails at it and the second is polled once afterwards.
            timeout: Some(Duration::from_millis(200)),
            steps: vec![Step::Manifests(ManifestsStep {
                path: "three-asserts.yaml".to_string(),
                timeout: None,
                remains: None,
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
    assert!(!result.cancelled && !result.passed);
    assert_eq!(result.tasks_failed, 1);

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    let polled = events
        .iter()
        .filter(|e| matches!(e, Event::AssertionPolling { .. }))
        .count();
    assert_eq!(polled, 2, "{events:#?}");
    let failed: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::AssertionFailed { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(failed, ["never-ready-a"], "{events:#?}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::TaskFailed { task_id, .. } if task_id == "install")),
        "{events:#?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            Event::StepFinished {
                outcome: StepOutcome::Failed,
                ..
            }
        )),
        "{events:#?}"
    );
}
