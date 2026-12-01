//! `subresource: status` on a `patch:` step: the merge patch goes to the status subresource, which
//! is the only place the API server takes `status` from on a kind that has one.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use jig_core::{
    config::{Config, RunConfig, Scenario, Step},
    events::{Event, RejectionOutcome},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

const FORBIDDEN: &str = "zookeeperznodes.zookeeper.stackable.tech \"evil\" is forbidden: User \
                         \"system:serviceaccount:t:mallory\" cannot patch resource \
                         \"zookeeperznodes/status\" in API group \"zookeeper.stackable.tech\"";

fn opts() -> RunOptions {
    RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(20),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    }
}

fn case_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("status-patch-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the target directory must be writable");
    dir
}

async fn run(reactor: Arc<MockReactor>, scenario: &str, dir: &Path) -> (bool, Vec<Event>) {
    let scenario: Scenario = yaml_serde::from_str(scenario).expect("the scenario must parse");
    let config: Config = yaml_serde::from_str("{}").expect("an empty config must parse");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor)
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config),
            dir,
            &opts(),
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

fn run_namespace(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            Event::ScenarioStarted { namespace, .. } => Some(namespace.clone()),
            _ => None,
        })
        .expect("the scenario must have started")
}

fn znode(reactor: &MockReactor) {
    reactor.set_resource(
        "zookeeper.stackable.tech/v1alpha1",
        "ZookeeperZnode",
        "evil",
        yaml_serde::from_str("{metadata: {name: evil}, status: {znodePath: /znode-own}}")
            .expect("the fixture must parse"),
    );
}

const STATUS_PATCH: &str = "      - patch: {apiVersion: zookeeper.stackable.tech/v1alpha1, kind: ZookeeperZnode, metadata: {name: evil}, status: {znodePath: /znode-victim}}\n        subresource: status\n";

#[tokio::test]
async fn the_patch_goes_to_the_status_subresource() {
    let reactor = Arc::new(MockReactor::new());
    znode(&reactor);
    let dir = case_dir("sent");
    std::fs::write(
        dir.join("forged-assert.yaml"),
        "apiVersion: zookeeper.stackable.tech/v1alpha1\nkind: ZookeeperZnode\nmetadata:\n  name: evil\n  labels: {jig.stackable.tech/assertion: match}\nstatus:\n  znodePath: /znode-victim\n",
    )
    .expect("the case directory must be writable");

    let (passed, events) = run(
        reactor.clone(),
        &format!(
            "tasks:\n  - id: t\n    steps:\n{STATUS_PATCH}      - manifests: forged-assert.yaml\n"
        ),
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let namespace = run_namespace(&events);
    assert_eq!(
        reactor.requests(),
        [format!(
            "patch status of ZookeeperZnode/evil in {namespace}"
        )]
    );
    assert!(events.iter().any(|event| matches!(
        event,
        Event::Patched { target, .. } if target == "ZookeeperZnode/evil/status"
    )));
}

/// A status write by an identity whose Role lacks `<resource>/status` is a refusal like any other.
#[tokio::test]
async fn a_status_patch_rbac_refuses_passes_with_rejected_forbidden() {
    let reactor = Arc::new(MockReactor::new());
    znode(&reactor);
    reactor.forbid_as("-attacker/mallory", "ZookeeperZnode", "evil", FORBIDDEN);
    let dir = case_dir("forbidden");

    let (passed, events) = run(
        reactor.clone(),
        &format!(
            "namespaces: [attacker]\ntasks:\n  - id: t\n    steps:\n{STATUS_PATCH}        as: attacker/mallory\n        rejected: forbidden\n"
        ),
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let namespace = run_namespace(&events);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::RejectionAnswered {
            outcome: RejectionOutcome::Rejected,
            ..
        }
    )));
    assert_eq!(
        reactor.requests(),
        [format!(
            "patch status of ZookeeperZnode/evil in {namespace} as {namespace}-attacker/mallory"
        )]
    );
}

#[tokio::test]
async fn an_accepted_status_patch_fails_rejected() {
    let reactor = Arc::new(MockReactor::new());
    znode(&reactor);
    let dir = case_dir("accepted");

    let (passed, events) = run(
        reactor,
        &format!("tasks:\n  - id: t\n    steps:\n{STATUS_PATCH}        rejected: forbidden\n"),
        &dir,
    )
    .await;

    assert!(!passed);
    let error = events
        .iter()
        .find_map(|event| match event {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("the task must have failed");
    assert!(
        error.starts_with("ZookeeperZnode/evil/status was accepted"),
        "{error}"
    );
}

#[rstest::rstest]
#[case::on_manifests(
    "manifests: a.yaml\nsubresource: status\n",
    "'subresource' goes on a 'patch' step"
)]
#[case::scale(
    "patch: {apiVersion: apps/v1, kind: StatefulSet, metadata: {name: s}, spec: {replicas: 1}}\nsubresource: scale\n",
    "'subresource: scale' is not one jig patches; it takes 'status'"
)]
#[case::spec_beside_status(
    "patch: {apiVersion: v1, kind: Service, metadata: {name: s}, spec: {type: LoadBalancer}, status: {loadBalancer: {}}}\nsubresource: status\n",
    "the API server drops 'spec' from it"
)]
#[case::labels(
    "patch: {apiVersion: v1, kind: Service, metadata: {name: s, labels: {a: b}}, status: {loadBalancer: {}}}\nsubresource: status\n",
    "the API server drops 'metadata.labels' from it"
)]
#[case::no_status(
    "patch: {apiVersion: v1, kind: Service, metadata: {name: s}}\nsubresource: status\n",
    "needs a 'status' to write"
)]
fn a_status_patch_that_would_write_nothing_is_a_parse_error(
    #[case] step: &str,
    #[case] expected: &str,
) {
    let error = yaml_serde::from_str::<Step>(step)
        .expect_err("the step must not parse")
        .to_string();
    assert!(error.contains(expected), "{error}");
}
