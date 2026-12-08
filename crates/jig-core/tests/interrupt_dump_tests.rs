//! Whether a failed scenario is dumped once Ctrl+C has arrived.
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

fn task(id: &str, command: &str) -> Task {
    Task {
        id: id.to_string(),
        needs: vec![],
        timeout: None,
        steps: vec![Step::Run(RunStep {
            command: jig_core::config::Command::Shell(command.to_string()),
            timeout: None,
            rejected: None,
            service_account: None,
            control: None,
            bind: Vec::new(),
        })],
        if_condition: None,
        vars: HashMap::default(),
    }
}

/// A dump can take a minute, and holds up an exit someone asked for.
#[tokio::test]
async fn an_interrupted_scenario_is_not_dumped_even_after_a_failure() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("exit 1", 1, "", "boom");
    reactor.set_command_result("wait", 0, "", "");
    reactor.interrupt_during_command("wait");
    let runner = Runner::new(reactor.clone());
    let (tx, mut rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![task("fails", "exit 1"), task("interrupted", "wait")],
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
    let dir = std::env::temp_dir().join(format!("jig-dump-interrupted-{}", std::process::id()));
    let opts = RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_secs(5),
        dump: Some(jig_core::dump::StateDump::new(dir.clone())),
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

    // The failure came before the signal, so it is the verdict, and the dump is still skipped.
    assert!(!result.cancelled && !result.passed);
    assert_eq!(result.tasks_failed, 1, "the first task did fail");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::StateDumpStarted { .. })),
        "{events:?}"
    );
    assert!(!dir.exists());
}
