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
        pause_on_failure: None,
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

/// Recorded before stackablectl runs, so a jig killed during or after the install still names
/// its operators to `jig cleanup`.
#[tokio::test]
async fn the_install_is_recorded_on_the_operators_namespace_before_it_runs() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    reactor.set_command_result(INSTALL_26_7, 1, "", "killed");

    let (result, events) = run(&reactor, &scenario("true"), CleanupMode::Never).await;

    assert!(!result.passed, "{events:#?}");
    let recorded = reactor.applied_resources().into_iter().find(|object| {
        object["kind"].as_str() == Some("Namespace")
            && object["metadata"]["name"].as_str() == Some("stackable-operators")
    });
    let Some(recorded) = recorded else {
        panic!("no record in {:?}", reactor.applied_resources());
    };
    assert_eq!(
        recorded["metadata"]["labels"]["jig.stackable.tech/installed-by"].as_str(),
        Some("testrun")
    );
    assert_eq!(
        recorded["metadata"]["annotations"]["jig.stackable.tech/operators"].as_str(),
        Some("zookeeper")
    );
}

/// The namespace is gone when the uninstall fails, so the report must not call it kept.
#[tokio::test]
async fn a_failed_uninstall_says_the_namespace_is_gone() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    reactor.set_command_result(UNINSTALL, 1, "", "no such release");
    reactor.set_command_result("true", 0, "", "");

    let (_, events) = run(&reactor, &scenario("true"), CleanupMode::Always).await;

    let failed = events.iter().find_map(|event| match event {
        Event::CleanupFailed {
            error,
            namespace_gone,
            ..
        } => Some((error.as_str(), *namespace_gone)),
        _ => None,
    });
    let Some((error, namespace_gone)) = failed else {
        panic!("no CleanupFailed in {events:#?}");
    };
    assert!(error.contains("the namespace is gone"), "{error}");
    assert!(namespace_gone);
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

const DESCRIBE_DEV: &str = "stackablectl release describe 'dev' -o json --no-cache";
const UPGRADE_DEV: &str = "stackablectl release upgrade 'dev' --no-cache";

/// What `stackablectl release upgrade dev` leaves: the 26.7 pod gone after `swap`, and one logging
/// `0.0.0-dev` in its place.
fn upgrade_to_dev(reactor: &MockReactor, swap: Duration) {
    reactor.set_command_result(
        DESCRIBE_DEV,
        0,
        r#"{"products":{"zookeeper":{"operatorVersion":"0.0.0-dev"}}}"#,
        "",
    );
    reactor.set_command_result(UPGRADE_DEV, 0, "", "");
    reactor.change_resource_after(
        "v1",
        "Pod",
        "zk-op-1",
        swap,
        yaml("metadata: {name: zk-op-1, labels: {app: zk-op}}\nstatus: {phase: Succeeded}"),
    );
    reactor.set_resource_after(
        "v1",
        "Pod",
        "zk-op-2",
        swap,
        yaml(
            "metadata: {name: zk-op-2, labels: {app: zk-op}}
spec: {containers: [{name: zookeeper-operator, image: zookeeper-operator}]}
status:
  phase: Running
  containerStatuses: [{name: zookeeper-operator, image: zookeeper-operator}]",
        ),
    );
    reactor.set_log(
        "zk-op-2",
        "zookeeper-operator",
        "INFO Starting built_info.pkg_version=\"0.0.0-dev\" built_info.git_version=\"e1c8707\"\n",
    );
}

#[tokio::test]
async fn an_operators_step_upgrades_and_sets_the_version_for_what_comes_after_it() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    upgrade_to_dev(&reactor, Duration::from_millis(800));
    reactor.pass_unknown_commands();
    let scenario: Scenario = yaml_serde::from_str(
        "exclusive: true
operators: {release: \"26.7\", install: [zookeeper]}
tasks:
  - id: before
    steps:
      - run: echo before {{ operators.version }}
  - id: upgrade
    needs: [before]
    steps:
      - operators: {release: dev}
      - run: echo in the step's task {{ operators.version }}
  - id: after
    needs: [upgrade]
    steps:
      - run: echo after {{ operators.version }}",
    )
    .expect("the scenario parses");

    let (result, events) = run(&reactor, &scenario, CleanupMode::Always).await;

    assert!(result.passed, "{events:#?}");
    let commands = reactor.commands();
    for command in [
        "echo before 26.7.0",
        UPGRADE_DEV,
        "echo in the step's task 0.0.0-dev",
        "echo after 0.0.0-dev",
    ] {
        assert!(
            commands.iter().any(|c| c == command),
            "{command} in {commands:?}"
        );
    }
    assert!(events.iter().any(|event| matches!(
        event,
        Event::OperatorsReady { task_id, release, .. } if task_id == "upgrade" && release == "dev"
    )));
}

#[test]
fn an_operators_step_in_a_case_that_installs_none_does_not_parse() {
    let error = yaml_serde::from_str::<Scenario>(
        "tasks: [{id: upgrade, steps: [{operators: {release: dev}}]}]",
    )
    .expect_err("there is nothing to upgrade")
    .to_string();

    assert!(
        error.contains(
            "task 'upgrade' has an 'operators:' step, which moves the operators the case installed"
        ),
        "{error}"
    );
}

#[test]
fn an_operators_step_cannot_install() {
    let error = yaml_serde::from_str::<Scenario>(
        "exclusive: true
operators: {release: \"26.7\", install: [zookeeper]}
tasks: [{id: upgrade, steps: [{operators: {release: dev, install: [kafka]}}]}]",
    )
    .expect_err("the step only moves what is installed")
    .to_string();

    assert!(
        error.contains("'install' goes on the case's 'operators:'"),
        "{error}"
    );
}

fn warning(object: &str, reason: &str, age: Duration) -> jig_core::reactor::ClusterEvent {
    jig_core::reactor::ClusterEvent {
        event_type: "Warning".to_string(),
        reason: reason.to_string(),
        object: object.to_string(),
        message: format!("{reason} happened"),
        count: 1,
        age: Some(age),
    }
}

fn upgrade_case() -> Scenario {
    yaml_serde::from_str(
        "exclusive: true
operators: {release: \"26.7\", install: [zookeeper]}
tasks:
  - id: before
    steps: []
  - id: upgrade
    needs: [before]
    steps:
      - operators: {release: dev}
  - id: resume
    needs: [upgrade]
    steps: []
  - id: unrelated
    needs: [before]
    steps: []",
    )
    .expect("the scenario parses")
}

/// operator-rs reports a failed reconcile as an Event on the object, while the object's status can
/// still say what the old operator wrote.
#[tokio::test]
async fn a_warning_about_a_stackable_object_after_the_upgrade_fails_the_tasks_that_need_it() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    upgrade_to_dev(&reactor, Duration::from_millis(800));
    reactor.set_discoverable_kinds(&[KindRef::new(
        "zookeeper.stackable.tech/v1alpha1",
        "ZookeeperCluster",
    )]);
    reactor.set_warning_events(&[
        warning(
            "ZookeeperCluster/simple-zk",
            "ReconcileError",
            Duration::ZERO,
        ),
        // From before the upgrade, and about a pod rolling to the new image: neither counts.
        warning(
            "ZookeeperCluster/simple-zk",
            "Stale",
            Duration::from_hours(1),
        ),
        warning("Pod/simple-zk-server-0", "Unhealthy", Duration::ZERO),
    ]);

    let (result, events) = run(&reactor, &upgrade_case(), CleanupMode::Always).await;

    assert!(!result.passed);
    let error = task_failure(&events, "upgrade").expect("the upgrade's own task fails");
    assert!(
        error.contains(
            "the operators reported a Warning Event about a Stackable object after task \
             'upgrade' changed them"
        ),
        "{error}"
    );
    assert!(
        error.contains("ZookeeperCluster/simple-zk ReconcileError"),
        "{error}"
    );
    assert!(!error.contains("Stale"), "{error}");
    assert!(!error.contains("Unhealthy"), "{error}");
    // Before the upgrade, and beside it, a Warning is the test's own business.
    assert!(task_failure(&events, "before").is_none());
    assert!(task_failure(&events, "unrelated").is_none());
}

/// A case's `namespaces:` hold stacklets the new operators reconcile as much as the run's own.
#[tokio::test]
async fn a_warning_in_one_of_the_cases_namespaces_fails_it_too() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    upgrade_to_dev(&reactor, Duration::from_millis(800));
    reactor.set_discoverable_kinds(&[KindRef::new(
        "zookeeper.stackable.tech/v1alpha1",
        "ZookeeperCluster",
    )]);
    reactor.set_warning_events_in(
        "-tenant",
        &[warning(
            "ZookeeperCluster/tenant-zk",
            "ReconcileError",
            Duration::ZERO,
        )],
    );
    let scenario: Scenario = yaml_serde::from_str(
        "exclusive: true
operators: {release: \"26.7\", install: [zookeeper]}
namespaces: [tenant]
tasks:
  - id: upgrade
    steps:
      - operators: {release: dev}",
    )
    .expect("the scenario parses");

    let (result, events) = run(&reactor, &scenario, CleanupMode::Always).await;

    assert!(!result.passed, "{events:#?}");
    let error = task_failure(&events, "upgrade").expect("the upgrade's task fails");
    assert!(
        error.contains("ZookeeperCluster/tenant-zk ReconcileError"),
        "{error}"
    );
    assert!(error.contains("-tenant)"), "{error}");
}

#[tokio::test]
async fn warnings_from_before_the_upgrade_or_about_other_objects_do_not_fail_it() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    upgrade_to_dev(&reactor, Duration::from_millis(800));
    reactor.set_discoverable_kinds(&[KindRef::new(
        "zookeeper.stackable.tech/v1alpha1",
        "ZookeeperCluster",
    )]);
    reactor.set_warning_events(&[
        warning(
            "ZookeeperCluster/simple-zk",
            "Stale",
            Duration::from_hours(1),
        ),
        warning("Pod/simple-zk-server-0", "Unhealthy", Duration::ZERO),
    ]);

    let (result, events) = run(&reactor, &upgrade_case(), CleanupMode::Always).await;

    assert!(result.passed, "{events:#?}");
}

/// The old operator reconciles until its pod is gone, and a new one can start before the others it
/// calls, so a Warning while the operators change is no sign of a broken reconcile.
#[tokio::test]
async fn a_warning_while_the_operators_change_does_not_fail_it() {
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    upgrade_to_dev(&reactor, Duration::from_millis(1500));
    reactor.set_discoverable_kinds(&[KindRef::new(
        "zookeeper.stackable.tech/v1alpha1",
        "ZookeeperCluster",
    )]);
    reactor.set_warning_events(&[warning(
        "ZookeeperCluster/simple-zk",
        "ReconcileError",
        Duration::from_millis(700),
    )]);

    let (result, events) = run(&reactor, &upgrade_case(), CleanupMode::Always).await;

    assert!(result.passed, "{events:#?}");
}

/// commons-operator creates its restarter webhook itself, so the Helm uninstall leaves it calling a
/// Service that is gone.
#[tokio::test]
async fn teardown_deletes_the_webhooks_calling_the_operators_and_no_other() {
    const ADMISSION: &str = "admissionregistration.k8s.io/v1";
    let reactor = Arc::new(MockReactor::new());
    cluster_with_26_7(&reactor);
    reactor.set_command_result("true", 0, "", "");
    reactor.set_resource(
        ADMISSION,
        "MutatingWebhookConfiguration",
        "restarter-sts-enricher.stackable.tech",
        yaml(
            "metadata: {name: restarter-sts-enricher.stackable.tech}
webhooks:
  - name: restarter-sts-enricher.stackable.tech
    clientConfig: {service: {namespace: stackable-operators, name: commons-operator}}",
        ),
    );
    reactor.set_resource(
        ADMISSION,
        "ValidatingWebhookConfiguration",
        "someone-elses",
        yaml(
            "metadata: {name: someone-elses}
webhooks:
  - name: someone-elses.example.com
    clientConfig: {service: {namespace: cert-manager, name: cert-manager-webhook}}",
        ),
    );

    let (result, events) = run(&reactor, &scenario("true"), CleanupMode::Always).await;

    assert!(result.passed, "{events:#?}");
    let log = reactor.teardown_log();
    assert!(
        log.iter()
            .any(|entry| entry.contains("restarter-sts-enricher.stackable.tech")),
        "{log:?}"
    );
    assert!(
        !log.iter().any(|entry| entry.contains("someone-elses")),
        "{log:?}"
    );
}

#[test]
fn a_run_with_an_operators_case_is_refused_without_an_executable_stackablectl_on_path() {
    use std::os::unix::fs::PermissionsExt;

    use jig_core::release::stackablectl_refusal;

    let dir = std::env::temp_dir().join(format!("jig-stackablectl-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create the PATH directory");
    let path = std::env::join_paths([Path::new("/nonexistent"), &dir]).expect("a valid PATH");
    let installing = vec!["upgrade".to_string()];

    assert_eq!(stackablectl_refusal(&[], None), None);
    let refusal = stackablectl_refusal(&installing, Some(&path)).expect("no stackablectl");
    assert!(refusal.contains("case upgrade installs"), "{refusal}");
    assert!(stackablectl_refusal(&installing, None).is_some());

    let binary = dir.join("stackablectl");
    std::fs::write(&binary, "").expect("write stackablectl");
    assert!(
        stackablectl_refusal(&installing, Some(&path)).is_some(),
        "a file that is not executable is no stackablectl"
    );
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
        .expect("make stackablectl executable");
    assert_eq!(stackablectl_refusal(&installing, Some(&path)), None);

    std::fs::remove_dir_all(&dir).expect("remove the PATH directory");
}

#[tokio::test]
async fn a_release_description_the_operators_step_cannot_read_fails_the_step_naming_the_command_and_its_release_file()
 {
    let reactor = Arc::new(MockReactor::new());
    let describe = "stackablectl release describe '26.11' -o json --no-cache --release-file \
                    './releases.yaml'";
    reactor.set_command_result(
        describe,
        0,
        "The current stackablectl version (1.5.2) is out-of-date.\n\
         {\"products\":{\"zookeeper\":{\"operatorVersion\":\"26.11.0\"}}}",
        "",
    );
    reactor.pass_unknown_commands();
    let scenario: Scenario = yaml_serde::from_str(
        "exclusive: true
operators:
  release: \"26.11\"
  install: [zookeeper]
  release_file: releases.yaml
  timeout: 2s
tasks:
  - id: work
    steps:
      - run: 'true'",
    )
    .expect("the scenario parses");

    let (result, events) = run(&reactor, &scenario, CleanupMode::Always).await;

    assert!(!result.passed, "{events:#?}");
    assert_eq!(result.environmental, None, "{events:#?}");
    let error = task_failure(&events, "install-operators").expect("the install fails");
    assert!(
        error.contains(&format!("`{describe}` did not print a JSON object")),
        "{error}"
    );
    assert!(
        error.contains("\n    The current stackablectl version (1.5.2) is out-of-date.\n"),
        "{error}"
    );
}
