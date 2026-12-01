//! Ctrl+C while a task has an operator stopped.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global, and setting it poisons every other test sharing the process.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::{MockReactor, Reactor},
};
use tokio::sync::mpsc;
use yaml_serde::Value;

fn yaml(text: &str) -> Value {
    yaml_serde::from_str(text).expect("valid YAML in the test")
}

/// The operator is started again, with only the patch: the signal handler's exit does not wait for
/// a rollout, and the namespace's teardown comes after.
#[tokio::test]
async fn an_interrupted_task_starts_the_operator_without_waiting_for_it() {
    let reactor = MockReactor::new();
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "s3connections.s3.stackable.tech",
        yaml(
            "metadata: {name: s3connections.s3.stackable.tech}
spec:
  group: s3.stackable.tech
  conversion:
    webhook:
      clientConfig:
        service: {namespace: stackable-operators, name: commons-operator}",
        ),
    );
    reactor.set_resource(
        "v1",
        "Service",
        "commons-operator",
        yaml("metadata: {name: commons-operator}\nspec: {selector: {app: commons}}"),
    );
    reactor.set_resource(
        "v1",
        "Pod",
        "commons-operator-pod",
        yaml(
            "metadata:
  name: commons-operator-pod
  labels: {app: commons}
  ownerReferences: [{kind: ReplicaSet, name: commons-rs, controller: true}]",
        ),
    );
    reactor.set_resource(
        "apps/v1",
        "ReplicaSet",
        "commons-rs",
        yaml(
            "metadata:
  name: commons-rs
  ownerReferences: [{kind: Deployment, name: commons-operator-deployment, controller: true}]",
        ),
    );
    // Never available, so a start that waited would wait out the cleanup timeout.
    reactor.set_resource(
        "apps/v1",
        "Deployment",
        "commons-operator-deployment",
        yaml(
            "metadata: {name: commons-operator-deployment, generation: 2}
spec: {replicas: 1, selector: {matchLabels: {app: commons}}}
status: {observedGeneration: 1}",
        ),
    );
    reactor.set_command_result("touch-something", 0, "", "");
    reactor.interrupt_during_command("touch-something");
    let reactor = Arc::new(reactor);
    {
        let reactor = reactor.clone();
        tokio::spawn(async move {
            loop {
                let deployment = reactor
                    .get("", "apps/v1", "Deployment", "commons-operator-deployment")
                    .await
                    .expect("the mock answers");
                if deployment["spec"]["replicas"].as_i64() == Some(0) {
                    reactor.remove_resource("v1", "Pod", "commons-operator-pod");
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
    }
    let scenario: Scenario = yaml_serde::from_str(
        "exclusive: true
tasks:
  - id: without-restarter
    steps:
      - operator: {stop: commons-operator}
      - run: touch-something
      - run: never-reached",
    )
    .expect("the mock answers");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let opts = RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(5),
        poll_interval: Duration::from_millis(20),
        max_timeout: None,
        cleanup_timeout: Duration::from_secs(5),
        dump: None,
    };

    let started = std::time::Instant::now();
    let result = Runner::new(reactor.clone())
        .run_scenario(
            "restarter",
            &scenario,
            &RunConfig::from(yaml_serde::from_str::<Config>("{}").expect("the mock answers")),
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the mock answers");

    assert!(result.cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "it did not wait"
    );
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(events.iter().any(|event| matches!(
        event,
        Event::OperatorStarted { restored_after: Some(outcome), waited: false, replicas: 1, .. }
            if outcome == "cancelled"
    )));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::TaskCancelled { .. }))
    );
    let deployment = reactor
        .get("", "apps/v1", "Deployment", "commons-operator-deployment")
        .await
        .expect("the mock answers");
    assert_eq!(deployment["spec"]["replicas"].as_i64(), Some(1));
    assert!(deployment["metadata"]["labels"]["jig.stackable.tech/stopped-by"].is_null());
}
