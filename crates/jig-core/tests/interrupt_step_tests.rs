//! Whether a task starts another step once Ctrl+C has arrived.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global, and setting it poisons every other test sharing the process.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, RunStep, Scenario, Step, Task},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

fn run_step(command: &str) -> Step {
    Step::Run(RunStep {
        command: jig_core::config::Command::Shell(command.to_string()),
        timeout: None,
        rejected: None,
        service_account: None,
        control: None,
        bind: Vec::new(),
    })
}

/// A step that succeeds after the signal is the task's last.
///
/// The signal handler terminates the commands running when it arrives, so a command the next step
/// starts afterwards is never terminated and holds the run until its deadline.
#[tokio::test]
async fn no_step_starts_after_the_interrupt() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("first", 0, "", "");
    reactor.set_command_result("second", 0, "", "");
    reactor.interrupt_during_command("first");
    let runner = Runner::new(reactor.clone());
    let (tx, mut rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "two-steps".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![run_step("first"), run_step("second")],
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
    assert_eq!(reactor.command_attempts("second"), 0);
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        events.iter().any(|e| matches!(
            e,
            Event::TaskCancelled { task_id, .. } if task_id == "two-steps"
        )),
        "{events:#?}"
    );
}
