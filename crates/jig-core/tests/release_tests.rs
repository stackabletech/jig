//! `operators:` on a case: the SDP release it starts on, installed with stackablectl and removed
//! once the namespace is gone.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, RunOptions, RunResult, Runner},
    reactor::{KindRef, MockReactor},
};
use tokio::sync::mpsc;
use yaml_serde::Value;

const CRDS: &str = "apiextensions.k8s.io/v1";
const DESCRIBE_26_7: &str = "stackablectl release describe '26.7' -o json --no-cache";
const INSTALL_26_7: &str = "stackablectl release install '26.7' -i 'zookeeper' --no-cache";
const UNINSTALL: &str = "stackablectl operator uninstall 'zookeeper' --no-cache";

fn yaml(text: &str) -> Value {
    yaml_serde::from_str(text).expect("valid YAML in the test")
}

fn opts(cleanup: CleanupMode) -> RunOptions {
    RunOptions {
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(20),
        max_timeout: None,
        cleanup_timeout: Duration::from_secs(10),
        dump: None,
    }
}

fn config() -> RunConfig {
    RunConfig::from(yaml_serde::from_str::<Config>("{}").expect("an empty jig.yaml parses"))
}

/// A case starting on 26.7 with the ZooKeeper operator, whose one task runs `task_command`.
fn scenario(task_command: &str) -> Scenario {
    yaml_serde::from_str(&format!(
        "exclusive: true
operators:
  release: \"26.7\"
  install: [zookeeper]
  timeout: 2s
tasks:
  - id: work
    steps:
      - run: '{task_command}'"
    ))
    .expect("the scenario parses")
}

/// stackablectl's answer for 26.7, and the ZooKeeper operator it installs: its CRD, appearing
/// once the install has had time to run, the Service the CRD's webhook names, and a pod logging
/// `pkg_version`.
fn cluster_with_26_7(reactor: &MockReactor) {
    reactor.set_command_result(
        DESCRIBE_26_7,
        0,
        r#"{"products":{"zookeeper":{"operatorVersion":"26.7.0"}}}"#,
        "",
    );
    reactor.set_command_result(INSTALL_26_7, 0, "Installed release \"26.7\"", "");
    reactor.set_command_result(UNINSTALL, 0, "", "");
    reactor.set_resource_after(
        CRDS,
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
        "Service",
        "zookeeper-operator",
        yaml("metadata: {name: zookeeper-operator}\nspec: {selector: {app: zk-op}}"),
    );
    operator_pod(reactor, "zk-op-1");
    reactor.set_log(
        "zk-op-1",
        "zookeeper-operator",
        "INFO Starting built_info.pkg_version=\"26.7.0\" built_info.git_version=\"26.7.0\"\n",
    );
}

fn operator_pod(reactor: &MockReactor, name: &str) {
    reactor.set_resource(
        "v1",
        "Pod",
        name,
        yaml(&format!(
            "metadata: {{name: {name}, labels: {{app: zk-op}}}}
spec: {{containers: [{{name: zookeeper-operator, image: zookeeper-operator}}]}}
status:
  phase: Running
  containerStatuses: [{{name: zookeeper-operator, image: zookeeper-operator}}]"
        )),
    );
}

async fn run(
    reactor: &Arc<MockReactor>,
    scenario: &Scenario,
    cleanup: CleanupMode,
) -> (RunResult, Vec<Event>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor.clone())
        .run_scenario(
            "upgrade",
            scenario,
            &config(),
            Path::new("."),
            &opts(cleanup),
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
    (result, events)
}

fn task_failure<'a>(events: &'a [Event], task: &str) -> Option<&'a str> {
    events.iter().find_map(|event| match event {
        Event::TaskFailed { task_id, error } if task_id == task => Some(error.as_str()),
        _ => None,
    })
}

#[test]
fn a_case_level_operators_becomes_a_task_every_task_without_needs_needs() {
    let scenario: Scenario = yaml_serde::from_str(
        "exclusive: true
operators: {release: \"26.7\", install: [zookeeper]}
tasks:
  - {id: first, steps: []}
  - {id: second, needs: [first], steps: []}",
    )
    .expect("the scenario parses");

    let ids: Vec<&str> = scenario.tasks.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(ids, ["install-operators", "first", "second"]);
    assert_eq!(scenario.tasks[1].needs, ["install-operators"]);
    assert_eq!(scenario.tasks[2].needs, ["first"]);
    assert_eq!(scenario.tasks[0].timeout, Some(Duration::from_mins(10)));
    assert!(scenario.installs_operators());
}

#[test]
fn a_task_cannot_take_the_name_of_the_install_task() {
    let error = yaml_serde::from_str::<Scenario>(
        "exclusive: true
operators: {release: \"26.7\", install: [zookeeper]}
tasks: [{id: install-operators, steps: []}]",
    )
    .expect_err("the name is taken")
    .to_string();

    assert!(
        error.contains("task id 'install-operators' is taken"),
        "{error}"
    );
}

#[tokio::test]
async fn the_release_is_installed_before_the_first_task_and_removed_after_the_namespace() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    reactor.set_command_result("true", 0, "", "");

    let (result, events) = run(&reactor, &scenario("true"), CleanupMode::Always).await;

    assert!(result.passed, "{events:#?}");
    assert!(result.kept_operators.is_empty());
    let commands = reactor.commands();
    for command in [DESCRIBE_26_7, INSTALL_26_7, "true", UNINSTALL] {
        assert!(
            commands.iter().any(|c| c == command),
            "{command} in {commands:?}"
        );
    }
    assert!(events.iter().any(|event| matches!(
        event,
        Event::OperatorsReady { task_id, release, versions, .. }
            if task_id == "install-operators"
                && release == "26.7"
                && versions.get("zookeeper").map(String::as_str) == Some("26.7.0")
    )));
    // The test's namespace first, so the pods can unmount, then the CRDs and the operators'
    // namespace.
    let log = reactor.teardown_log();
    let namespace = log
        .iter()
        .position(|entry| entry == "delete_namespace")
        .expect("the namespace is deleted");
    let crd = log
        .iter()
        .position(|entry| entry.contains("CustomResourceDefinition/zookeeperclusters"))
        .expect("the CRD is deleted");
    assert!(namespace < crd, "{log:?}");
    assert_eq!(
        reactor.deleted_namespaces().last().map(String::as_str),
        Some("stackable-operators")
    );
    assert!(
        reactor
            .live_objects(&KindRef::new(CRDS, "CustomResourceDefinition"))
            .is_empty()
    );
}

#[tokio::test]
async fn the_operators_stay_with_a_failed_combinations_namespace() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    reactor.set_command_result("false", 1, "", "");

    let (result, _) = run(&reactor, &scenario("false"), CleanupMode::OnSuccess).await;

    assert!(!result.passed);
    assert_eq!(result.kept_operators, ["zookeeper"]);
    assert!(!reactor.commands().iter().any(|c| c == UNINSTALL));
}

#[tokio::test]
async fn an_install_refuses_a_cluster_that_has_stackable_crds_and_removes_nothing() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    reactor.set_resource(
        CRDS,
        "CustomResourceDefinition",
        "secretclasses.secrets.stackable.tech",
        yaml("metadata: {name: secretclasses.secrets.stackable.tech}\nspec: {group: secrets.stackable.tech}"),
    );

    let (result, events) = run(&reactor, &scenario("true"), CleanupMode::Always).await;

    assert!(!result.passed);
    let error = task_failure(&events, "install-operators").expect("the install fails");
    assert!(
        error.contains("Stackable CRDs already (secretclasses.secrets.stackable.tech)"),
        "{error}"
    );
    let commands = reactor.commands();
    assert!(!commands.iter().any(|c| c == INSTALL_26_7), "{commands:?}");
    assert!(!commands.iter().any(|c| c == UNINSTALL), "{commands:?}");
    assert!(result.kept_operators.is_empty());
}

#[tokio::test]
async fn an_operator_that_never_runs_the_release_fails_the_install_naming_what_it_runs() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    reactor.set_log(
        "zk-op-1",
        "zookeeper-operator",
        "INFO Starting built_info.pkg_version=\"26.3.0\"\n",
    );

    let (result, events) = run(&reactor, &scenario("true"), CleanupMode::Always).await;

    assert!(!result.passed);
    let error = task_failure(&events, "install-operators").expect("the install fails");
    assert!(
        error.contains("zookeeper-operator: 26.3.0, waiting for 26.7.0"),
        "{error}"
    );
}
