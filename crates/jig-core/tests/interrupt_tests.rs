//! What a run reports once Ctrl+C has arrived.
//!
//! Its own test binary, and deliberately one test in it. The interrupt flag is process-global
//! (that is the point of it, a signal handler has nowhere else to put the news) so a test that
//! sets it poisons every other test sharing the process. Cargo gives each `tests/*.rs` file its
//! own binary, which is the isolation this needs.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario, Task},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

/// A scenario abandoned mid-flight is not a scenario that passed.
///
/// The trap is that interrupting stops tasks from running rather than making them fail, so a
/// `passed` derived from "nothing failed" reports a green run that executed nothing.
#[tokio::test]
async fn an_interrupted_scenario_is_cancelled_rather_than_passed() {
    let runner = Runner::new(Arc::new(MockReactor::new()));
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
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    };

    jig_core::interrupt::mark_interrupted();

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

    assert!(result.cancelled, "the run stopped because of the signal");
    assert!(!result.passed, "an abandoned run did not pass");
}
