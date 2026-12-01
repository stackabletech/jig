//! The `delete:` step and its `recreated:` claim, against `MockReactor`.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

fn opts(timeout: Duration) -> RunOptions {
    RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout,
        poll_interval: Duration::from_millis(20),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    }
}

fn config() -> Config {
    yaml_serde::from_str("{}").expect("an empty config must parse")
}

/// A ConfigMap carrying the operator's label and, when `owner` is set, a controller reference to it.
fn config_map(name: &str, uid: &str, owner: Option<&str>) -> yaml_serde::Value {
    let owners = owner.map_or_else(String::new, |owner| {
        format!(
            "  ownerReferences:\n    - apiVersion: zookeeper.stackable.tech/v1alpha1\n      kind: \
             ZookeeperCluster\n      name: {owner}\n      uid: owner-uid\n      controller: true\n"
        )
    });
    yaml_serde::from_str(&format!(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: {name}\n  uid: {uid}\n  labels:\n    \
         app.kubernetes.io/instance: test-zk\n{owners}"
    ))
    .expect("the fixture must parse")
}

const OWNED_CONFIG_MAPS: &str = r"
tasks:
  - id: sweep
    steps:
      - delete:
          apiVersion: v1
          kind: ConfigMap
          metadata:
            labels:
              app.kubernetes.io/instance: test-zk
            ownerReferences:
              - kind: ZookeeperCluster
                name: test-zk
                controller: true
        recreated: 1s
";

async fn run(
    reactor: Arc<MockReactor>,
    scenario: &str,
    case_dir: &Path,
    timeout: Duration,
) -> (bool, Vec<Event>) {
    let scenario: Scenario = yaml_serde::from_str(scenario).expect("the scenario must parse");
    let runner = Runner::new(reactor);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config()),
            case_dir,
            &opts(timeout),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the scenario must run");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    (result.passed, events)
}

fn task_error(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("a task must have failed")
}

fn deleted(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Deleted { kind, names, .. } => Some(
                names
                    .iter()
                    .map(|name| format!("{kind}/{name}"))
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The labels select, and the ownerReferences narrow: the Service listener-operator derives from an
/// operator's Listener carries the operator's labels but has the Listener as its owner.
#[tokio::test]
async fn a_delete_takes_every_labelled_object_with_the_declared_owner() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "a",
        config_map("a", "uid-a", Some("test-zk")),
    );
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "b",
        config_map("b", "uid-b", Some("test-zk")),
    );
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "derived",
        config_map("derived", "uid-d", Some("other")),
    );
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "unowned",
        config_map("unowned", "uid-u", None),
    );
    for name in ["a", "b"] {
        reactor.recreate_after_delete(
            "v1",
            "ConfigMap",
            name,
            Duration::from_millis(50),
            config_map(name, &format!("new-{name}"), Some("test-zk")),
        );
    }

    let (passed, events) = run(
        reactor.clone(),
        OWNED_CONFIG_MAPS,
        Path::new("."),
        Duration::from_secs(5),
    )
    .await;

    assert!(passed, "{events:#?}");
    assert_eq!(deleted(&events), ["ConfigMap/a", "ConfigMap/b"]);
    let recreated: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            Event::Recreated { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(recreated, ["a", "b"]);
    assert!(
        reactor
            .teardown_log()
            .iter()
            .all(|entry| !entry.contains("derived") && !entry.contains("unowned")),
        "only the matching objects are deleted: {:?}",
        reactor.teardown_log()
    );
}

#[tokio::test]
async fn an_object_that_does_not_come_back_fails_the_step_naming_it() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "a",
        config_map("a", "uid-a", Some("test-zk")),
    );
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "b",
        config_map("b", "uid-b", Some("test-zk")),
    );
    reactor.recreate_after_delete(
        "v1",
        "ConfigMap",
        "a",
        Duration::from_millis(50),
        config_map("a", "new-a", Some("test-zk")),
    );

    let (passed, events) = run(
        reactor,
        OWNED_CONFIG_MAPS,
        Path::new("."),
        Duration::from_secs(5),
    )
    .await;

    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains("deleted ConfigMap not recreated within 1s"),
        "{error}"
    );
    assert!(error.contains("ConfigMap/b"), "{error}");
    assert!(
        !error.contains("ConfigMap/a"),
        "a came back, so it is not part of the failure: {error}"
    );
}

#[tokio::test]
async fn an_object_that_does_not_come_back_is_reported_with_what_the_namespace_says() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "a",
        config_map("a", "uid-a", Some("test-zk")),
    );
    reactor.set_unready_pods(&[jig_core::reactor::PodTrouble {
        pod: "test-zk-server-default-0".to_string(),
        container: "zookeeper".to_string(),
        reason: "CrashLoopBackOff".to_string(),
        message: "back-off 40s restarting failed container".to_string(),
        exited: None,
    }]);

    let (passed, events) = run(
        reactor,
        OWNED_CONFIG_MAPS,
        Path::new("."),
        Duration::from_secs(5),
    )
    .await;

    assert!(!passed);
    let error = task_error(&events);
    let Some((_, complaints)) = error.split_once("pods that are not ready:") else {
        panic!("the namespace's complaints must follow the failure: {error}");
    };
    assert!(
        complaints.contains("test-zk-server-default-0"),
        "{complaints}"
    );
}

/// Recreated means recreated as the target describes it. An object back without its controller
/// reference would not be garbage collected with its owner.
#[tokio::test]
async fn an_object_back_without_its_owner_is_not_recreated() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "a",
        config_map("a", "uid-a", Some("test-zk")),
    );
    reactor.recreate_after_delete(
        "v1",
        "ConfigMap",
        "a",
        Duration::from_millis(50),
        config_map("a", "new-a", None),
    );

    let (passed, events) = run(
        reactor,
        OWNED_CONFIG_MAPS,
        Path::new("."),
        Duration::from_secs(5),
    )
    .await;

    assert!(!passed);
    let error = task_error(&events);
    assert!(error.contains("back with a new uid"), "{error}");
    assert!(error.contains("ownerReferences"), "{error}");
}

/// The check that an object came back is about the new UID, so an object still there under the
/// old one has not been recreated, however long it stays.
#[tokio::test]
async fn an_object_still_there_under_its_old_uid_is_not_recreated() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "a",
        config_map("a", "uid-a", Some("test-zk")),
    );
    reactor.recreate_after_delete(
        "v1",
        "ConfigMap",
        "a",
        Duration::from_millis(50),
        config_map("a", "uid-a", Some("test-zk")),
    );

    let (passed, events) = run(
        reactor,
        OWNED_CONFIG_MAPS,
        Path::new("."),
        Duration::from_secs(5),
    )
    .await;

    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains("ConfigMap/a is still the object that was deleted (uid uid-a)"),
        "{error}"
    );
}

#[tokio::test]
async fn a_delete_that_matches_nothing_fails() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "derived",
        config_map("derived", "uid-d", Some("other")),
    );

    let (passed, events) = run(
        reactor.clone(),
        OWNED_CONFIG_MAPS,
        Path::new("."),
        Duration::from_secs(5),
    )
    .await;

    assert!(!passed);
    let error = task_error(&events);
    assert!(error.contains("matched nothing"), "{error}");
    assert!(
        error.contains("ConfigMap/derived does not match"),
        "a labelled object the owner filter passed over is named, since a typo in the owner \
         looks exactly like this: {error}"
    );
    assert!(deleted(&events).is_empty());
}

/// A task deadline shorter than the window ends the wait before the claim could fail, and the
/// message has to say which of the two ran out.
#[tokio::test]
async fn a_task_deadline_inside_the_window_is_named_as_such() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "a",
        config_map("a", "uid-a", Some("test-zk")),
    );
    let scenario = OWNED_CONFIG_MAPS.replace("recreated: 1s", "recreated: 1m");

    let (passed, events) = run(
        reactor,
        &scenario,
        Path::new("."),
        Duration::from_millis(300),
    )
    .await;

    assert!(!passed);
    let error = task_error(&events);
    assert!(error.contains("the task deadline passed"), "{error}");
}

#[tokio::test]
async fn a_delete_by_name_deletes_that_object() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "a",
        config_map("a", "uid-a", Some("test-zk")),
    );
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "b",
        config_map("b", "uid-b", Some("test-zk")),
    );

    let (passed, events) = run(
        reactor.clone(),
        "tasks:\n  - id: t\n    steps:\n      - delete: {apiVersion: v1, kind: ConfigMap, \
         metadata: {name: a}}\n",
        Path::new("."),
        Duration::from_secs(5),
    )
    .await;

    assert!(passed, "{events:#?}");
    assert_eq!(deleted(&events), ["ConfigMap/a"]);
}

#[tokio::test]
async fn a_cluster_scoped_kind_is_refused() {
    let reactor = Arc::new(MockReactor::new());
    reactor.mark_cluster_scoped("ClusterRole");

    let (passed, events) = run(
        reactor.clone(),
        "tasks:\n  - id: t\n    steps:\n      - delete: {apiVersion: rbac.authorization.k8s.io/v1, \
         kind: ClusterRole, metadata: {name: a}}\n",
        Path::new("."),
        Duration::from_secs(5),
    )
    .await;

    assert!(!passed);
    assert!(task_error(&events).contains("cluster-scoped"));
    assert!(
        reactor
            .teardown_log()
            .iter()
            .all(|e| !e.contains("ClusterRole"))
    );
}

/// Deleting an object jig applied leaves it in the record teardown works from, so whatever came
/// back under its name is still removed in its place.
#[tokio::test]
async fn teardown_still_removes_an_applied_object_a_delete_step_took() {
    let case_dir = std::env::temp_dir().join(format!("jig-delete-test-{}", std::process::id()));
    std::fs::create_dir_all(&case_dir).expect("the case directory must be creatable");
    std::fs::write(
        case_dir.join("cm.yaml"),
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: a\ndata:\n  k: v\n",
    )
    .expect("the manifest must be writable");

    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("v1", "ConfigMap", "a", config_map("a", "uid-a", None));
    reactor.recreate_after_delete(
        "v1",
        "ConfigMap",
        "a",
        Duration::from_millis(50),
        config_map("a", "new-a", None),
    );

    let (passed, events) = run(
        reactor.clone(),
        "tasks:\n  - id: t\n    steps:\n      - manifests: cm.yaml\n      - delete: {apiVersion: \
         v1, kind: ConfigMap, metadata: {name: a}}\n        recreated: 1s\n",
        &case_dir,
        Duration::from_secs(5),
    )
    .await;
    let _ = std::fs::remove_dir_all(&case_dir);

    assert!(passed, "{events:#?}");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::CleanupCompleted { .. })),
        "teardown must not fail on an object that went: {events:#?}"
    );
    let log = reactor.teardown_log();
    let step_delete = log.iter().position(|e| e == "delete ConfigMap/a");
    let teardown_delete = log.iter().rposition(|e| e == "delete ConfigMap/a");
    assert!(
        step_delete.is_some() && step_delete != teardown_delete,
        "the step deletes it once and teardown again: {log:?}"
    );
}

#[tokio::test]
async fn a_named_object_that_is_absent_is_reported_as_such() {
    let reactor = Arc::new(MockReactor::new());

    let (passed, events) = run(
        reactor,
        "tasks:\n  - id: t\n    steps:\n      - delete: {apiVersion: v1, kind: ConfigMap, \
         metadata: {name: a}}\n",
        Path::new("."),
        Duration::from_secs(5),
    )
    .await;

    assert!(!passed);
    assert!(task_error(&events).contains("so there is nothing to delete"));
}
