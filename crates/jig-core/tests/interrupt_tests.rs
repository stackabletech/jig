//! What a run reports once Ctrl+C has arrived.
//!
//! Its own test binary, and deliberately one test in it. The interrupt flag is process-global —
//! that is the point of it, a signal handler has nowhere else to put the news — so a test that
//! sets it poisons every other test sharing the process. Cargo gives each `tests/*.rs` file its
//! own binary, which is the isolation this needs.

use jig_core::config::{Config, Scenario, Task};
use jig_core::executor::{CleanupMode, RunOptions, Runner};
use jig_core::reactor::MockReactor;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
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
    };

    let opts = RunOptions {
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
    };

    jig_core::interrupt::mark_interrupted();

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

    assert!(result.cancelled, "the run stopped because of the signal");
    assert!(!result.passed, "an abandoned run did not pass");
}
