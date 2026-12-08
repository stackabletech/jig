//! What a run reports about the task Ctrl+C arrived during.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global, and setting it poisons every other test sharing the process.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, ManifestsStep, RunConfig, Scenario, Step, Task},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
    report::{RunReport, RunSummary},
};
use tokio::sync::mpsc;

fn task(id: &str, needs: &[&str], steps: Vec<Step>) -> Task {
    Task {
        id: id.to_string(),
        needs: needs.iter().map(ToString::to_string).collect(),
        timeout: None,
        steps,
        if_condition: None,
        vars: HashMap::default(),
    }
}

/// A task the signal stops is cancelled, and nothing downstream of it failed.
///
/// The trap is that the interrupt makes the running step return an error, so the task looks like
/// any other task whose step failed: recorded as `failed`, its dependents skipped because a
/// dependency failed, and the combination pointing at it as the failed task.
#[tokio::test]
async fn the_task_running_when_interrupted_is_cancelled_rather_than_failed() {
    let reactor = MockReactor::new();
    let never_ready: yaml_serde::Value =
        yaml_serde::from_str("status:\n  readyReplicas: 0\n  replicas: 1").unwrap();
    reactor.set_resource(
        "apps/v1",
        "StatefulSet",
        "zookeeper-server-default",
        never_ready,
    );
    let runner = Runner::new(Arc::new(reactor));
    let (tx, mut rx) = mpsc::unbounded_channel();

    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![
            task(
                "install",
                &[],
                vec![Step::Manifests(ManifestsStep {
                    path: "zookeeper.yaml".to_string(),
                    timeout: None,
                    remains: None,
                    rejected: None,
                    service_account: None,
                })],
            ),
            task("check", &["install"], vec![]),
        ],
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

    // A deadline far beyond the interrupt, so the task can only end because of it.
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
    assert_eq!(result.tasks_failed, 0);

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        events.iter().any(|e| matches!(
            e,
            Event::TaskCancelled { task_id, .. } if task_id == "install"
        )),
        "the running task is cancelled: {events:#?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::TaskFailed { .. } | Event::TaskSkipped { .. })),
        "nothing failed, so nothing was skipped for a failed dependency: {events:#?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            Event::ScenarioCompleted {
                passed: false,
                cancelled: true,
                ..
            }
        )),
        "the scenario says it was cancelled: {events:#?}"
    );

    let mut report = RunReport::new("test", Path::new("tests"), false);
    report.plan(0, vec![]);
    for event in &events {
        report.observe(0, event);
    }
    report.skip(0, "interrupted".to_string());
    let summary = RunSummary::from_reports("4a4abc57", &[report], false, None, None);
    let combination = &summary.cases[0].combinations[0];
    assert_eq!(combination.failed_task, None);
    assert_eq!(combination.tasks.len(), 1, "{:#?}", combination.tasks);
    assert_eq!(combination.tasks[0].id, "install");
    assert_eq!(combination.tasks[0].outcome, "cancelled");
    assert_eq!(combination.tasks[0].error, None);
    assert!(
        combination.tasks[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("interrupted")),
        "{:#?}",
        combination.tasks[0]
    );
}
