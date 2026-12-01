//! Removing the operators of a case's `operators:` once Ctrl+C has arrived.
//!
//! Its own test binary, with one test, for the reason `interrupt_tests.rs` gives: the interrupt
//! flag is process-global.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;
use yaml_serde::Value;

const DESCRIBE: &str = "stackablectl release describe '26.7' -o json --no-cache";
const INSTALL: &str = "stackablectl release install '26.7' -i 'zookeeper' --no-cache";
const UNINSTALL: &str = "stackablectl operator uninstall 'zookeeper' --no-cache";

fn yaml(text: &str) -> Value {
    yaml_serde::from_str(text).expect("valid YAML in the test")
}

/// The mock ends a test's command started after the interrupt, as the real reactor does, so an
/// uninstall run as one fails and leaves the operators, their CRDs and a kept Lease.
#[tokio::test]
async fn teardown_after_the_interrupt_still_uninstalls_the_operators() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(
        DESCRIBE,
        0,
        r#"{"products":{"zookeeper":{"operatorVersion":"26.7.0"}}}"#,
        "",
    );
    reactor.set_command_result(INSTALL, 0, "", "");
    reactor.set_command_result(UNINSTALL, 0, "", "");
    reactor.set_command_result("sleep 600", 0, "", "");
    reactor.interrupt_during_command("sleep 600");
    reactor.set_resource(
        "v1",
        "Service",
        "zookeeper-operator",
        yaml("metadata: {name: zookeeper-operator}\nspec: {selector: {app: zk-op}}"),
    );
    // Absent until the install has had time to run, since the install refuses a cluster with one.
    reactor.set_resource_after(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "zookeeperclusters.zookeeper.stackable.tech",
        Duration::from_millis(300),
        yaml(
            "metadata: {name: zookeeperclusters.zookeeper.stackable.tech}
spec:
  group: zookeeper.stackable.tech
  conversion:
    webhook:
      clientConfig:
        service: {namespace: stackable-operators, name: zookeeper-operator}",
        ),
    );
    reactor.set_resource(
        "v1",
        "Pod",
        "zk-op-1",
        yaml(
            "metadata: {name: zk-op-1, labels: {app: zk-op}}
spec: {containers: [{name: zookeeper-operator, image: zookeeper-operator}]}
status:
  phase: Running
  containerStatuses: [{name: zookeeper-operator, image: zookeeper-operator}]",
        ),
    );
    reactor.set_log(
        "zk-op-1",
        "zookeeper-operator",
        "INFO Starting built_info.pkg_version=\"26.7.0\"\n",
    );

    let scenario: Scenario = yaml_serde::from_str(
        "exclusive: true
operators: {release: \"26.7\", install: [zookeeper], timeout: 2s}
tasks:
  - id: work
    steps:
      - run: 'sleep 600'",
    )
    .expect("the scenario parses");
    let config = RunConfig::from(yaml_serde::from_str::<Config>("{}").expect("parses"));
    let opts = RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::OnSuccess,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(20),
        max_timeout: None,
        cleanup_timeout: Duration::from_secs(10),
        dump: None,
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor.clone())
        .run_scenario(
            "upgrade",
            &scenario,
            &config,
            Path::new("."),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the scenario runs");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }

    assert!(jig_core::interrupt::is_interrupted());
    assert!(result.kept_operators.is_empty(), "{events:#?}");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::CleanupCompleted { .. })),
        "{events:#?}"
    );
    assert_eq!(
        reactor.deleted_namespaces().last().map(String::as_str),
        Some("stackable-operators")
    );
}
