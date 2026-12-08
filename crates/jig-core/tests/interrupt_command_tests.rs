//! What a `run:` step reports about a command that Ctrl+C terminated.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global, and setting it poisons every other test sharing the process.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, RunStep, Scenario, Step, Task},
    events::{Event, StepOutcome},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

/// The signal handler terminates the command, so it exits non-zero like one that failed, and only
/// the interrupt flag tells the two apart.
#[tokio::test]
async fn a_terminated_command_cancels_the_step() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("sleep 600", 143, "", "");
    reactor.interrupt_during_command("sleep 600");
    let runner = Runner::new(reactor);
    let (tx, mut rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "check".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Run(RunStep {
                command: jig_core::config::Command::Shell("sleep 600".to_string()),
                timeout: None,
                rejected: None,
                service_account: None,
                control: None,
                bind: Vec::new(),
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
        .unwrap();
    assert!(result.cancelled);

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        !events.iter().any(|e| matches!(e, Event::RunFailed { .. })),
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
    assert!(
        events.iter().any(|e| matches!(
            e,
            Event::TaskCancelled { reason, .. } if reason == "interrupted while running 'sleep 600'"
        )),
        "{events:#?}"
    );
}
