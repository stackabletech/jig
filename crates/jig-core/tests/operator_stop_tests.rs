//! `operator: {stop: X}` / `{start: X}`: which Deployment a name leads to, the stop and the start,
//! the start at the end of the task under every outcome, and `jig cleanup` after a killed run.
//!
//! The interrupt has its own test binary, `interrupt_operator_tests.rs`, because its flag is
//! process-global.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    cleanup::{Progress, Target, find, remove},
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, RunOptions, RunResult, Runner},
    reactor::{MockReactor, Reactor},
};
use tokio::sync::mpsc;
use yaml_serde::Value;

const DEPLOYMENT: &str = "commons-operator-deployment";
const STOPPED_BY: &str = "jig.stackable.tech/stopped-by";
const REPLICAS: &str = "jig.stackable.tech/replicas";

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
        cleanup_timeout: Duration::from_secs(2),
        dump: None,
    }
}

fn config() -> RunConfig {
    RunConfig::from(yaml_serde::from_str::<Config>("{}").expect("an empty jig.yaml parses"))
}

fn scenario(text: &str) -> Scenario {
    yaml_serde::from_str(text).expect("the scenario parses")
}

fn parse_error(text: &str) -> String {
    yaml_serde::from_str::<Scenario>(text)
        .expect_err("the scenario does not parse")
        .to_string()
}

/// commons-operator as an SDP install leaves it: a CRD whose conversion webhook names its Service,
/// the Service's pod, owned by a ReplicaSet, owned by a Deployment of one available replica.
fn commons_operator() -> Arc<MockReactor> {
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
    operator_pod(
        &reactor,
        "ReplicaSet",
        "commons-operator-deployment-7d8478df9c",
    );
    reactor.set_resource(
        "apps/v1",
        "ReplicaSet",
        "commons-operator-deployment-7d8478df9c",
        yaml(
            "metadata:
  name: commons-operator-deployment-7d8478df9c
  ownerReferences: [{kind: Deployment, name: commons-operator-deployment, controller: true}]",
        ),
    );
    reactor.set_resource(
        "apps/v1",
        "Deployment",
        DEPLOYMENT,
        yaml(
            "metadata:
  name: commons-operator-deployment
  namespace: stackable-operators
  generation: 1
  resourceVersion: \"4711\"
spec:
  replicas: 1
  selector: {matchLabels: {app: commons}}
status: {observedGeneration: 1, availableReplicas: 1, updatedReplicas: 1}",
        ),
    );
    Arc::new(reactor)
}

fn operator_pod(reactor: &MockReactor, owner_kind: &str, owner: &str) {
    reactor.set_resource(
        "v1",
        "Pod",
        "commons-operator-pod",
        yaml(&format!(
            "metadata:
  name: commons-operator-pod
  labels: {{app: commons}}
  ownerReferences: [{{kind: {owner_kind}, name: {owner}, controller: true}}]
status: {{phase: Running}}"
        )),
    );
}

/// Removes the operator's pod once its Deployment is at 0 replicas, as the ReplicaSet controller
/// would.
fn pods_go_when_stopped(reactor: &Arc<MockReactor>) {
    let reactor = reactor.clone();
    tokio::spawn(async move {
        loop {
            if replicas(&reactor).await == Some(0) {
                reactor.remove_resource("v1", "Pod", "commons-operator-pod");
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
}

async fn deployment(reactor: &MockReactor) -> Value {
    reactor
        .get("stackable-operators", "apps/v1", "Deployment", DEPLOYMENT)
        .await
        .expect("the Deployment is there")
}

async fn replicas(reactor: &MockReactor) -> Option<i64> {
    deployment(reactor)
        .await
        .get("spec")?
        .get("replicas")?
        .as_i64()
}

async fn marker(reactor: &MockReactor, section: &str, key: &str) -> Option<String> {
    deployment(reactor)
        .await
        .get("metadata")?
        .get(section)?
        .get(key)?
        .as_str()
        .map(str::to_string)
}

async fn run(
    reactor: &Arc<MockReactor>,
    scenario: &Scenario,
    cleanup: CleanupMode,
) -> (RunResult, Vec<Event>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor.clone())
        .run_scenario(
            "restarter",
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

fn task_failure(events: &[Event]) -> Option<String> {
    events.iter().find_map(|event| match event {
        Event::TaskFailed { error, .. } => Some(error.clone()),
        _ => None,
    })
}

/// `(restored_after, replicas, changed, waited)` of each start.
fn starts(events: &[Event]) -> Vec<(Option<String>, i64, Option<i64>, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::OperatorStarted {
                restored_after,
                replicas,
                changed,
                waited,
                ..
            } => Some((restored_after.clone(), *replicas, *changed, *waited)),
            _ => None,
        })
        .collect()
}

async fn assert_restored(reactor: &MockReactor) {
    assert_eq!(replicas(reactor).await, Some(1));
    assert_eq!(marker(reactor, "labels", STOPPED_BY).await, None);
    assert_eq!(marker(reactor, "annotations", REPLICAS).await, None);
}

const STOP_THEN_START: &str = "exclusive: true
tasks:
  - id: without-restarter
    steps:
      - operator: {stop: commons-operator}
      - operator: {start: commons-operator}";

#[tokio::test]
async fn a_stop_scales_the_deployment_to_0_and_records_the_count_in_one_patch() {
    let reactor = commons_operator();
    pods_go_when_stopped(&reactor);

    let (result, events) = run(&reactor, &scenario(STOP_THEN_START), CleanupMode::Always).await;

    assert!(result.passed, "{:?}", task_failure(&events));
    let stop = &reactor.patched_resources()[0];
    assert_eq!(
        stop,
        &yaml(
            "apiVersion: apps/v1
kind: Deployment
metadata:
  labels: {jig.stackable.tech/stopped-by: testrun}
  annotations: {jig.stackable.tech/replicas: \"1\"}
  name: commons-operator-deployment
  resourceVersion: \"4711\"
spec: {replicas: 0}"
        ),
        "the count, the marker and the scale-down go in one request, conditional on what was read",
    );
    assert!(events.iter().any(|event| matches!(
        event,
        Event::OperatorStopped { operator, namespace, deployment, replicas: 1, .. }
            if operator == "commons-operator"
                && namespace == "stackable-operators"
                && deployment == DEPLOYMENT
    )));
    assert_eq!(starts(&events), [(None, 1, None, true)]);
    assert_restored(&reactor).await;
}

#[tokio::test]
async fn a_task_that_passes_starts_what_it_left_stopped() {
    let reactor = commons_operator();
    pods_go_when_stopped(&reactor);
    let scenario = scenario(
        "exclusive: true
tasks:
  - id: without-restarter
    steps:
      - operator: {stop: commons-operator}",
    );

    let (result, events) = run(&reactor, &scenario, CleanupMode::Always).await;

    assert!(result.passed, "{:?}", task_failure(&events));
    assert_eq!(
        starts(&events),
        [(Some("passed".to_string()), 1, None, true)]
    );
    assert_restored(&reactor).await;
}

/// The namespace is kept, and the operator still runs again: a kept namespace is for looking at,
/// and the cluster is for every case after it.
#[tokio::test]
async fn a_task_that_fails_starts_the_operator_even_when_the_namespace_is_kept() {
    let reactor = commons_operator();
    pods_go_when_stopped(&reactor);
    reactor.set_command_result("false", 1, "", "");
    let scenario = scenario(
        "exclusive: true
tasks:
  - id: without-restarter
    steps:
      - operator: {stop: commons-operator}
      - run: 'false'
  - id: after
    needs: [without-restarter]
    steps:
      - run: 'true'",
    );

    let (result, events) = run(&reactor, &scenario, CleanupMode::Never).await;

    assert!(!result.passed);
    assert!(
        reactor.deleted_namespaces().is_empty(),
        "the namespace is kept"
    );
    assert_eq!(
        starts(&events),
        [(Some("failed".to_string()), 1, None, true)]
    );
    let started = events
        .iter()
        .position(|event| matches!(event, Event::OperatorStarted { .. }))
        .expect("the mock answers");
    let failed = events
        .iter()
        .position(|event| matches!(event, Event::TaskFailed { .. }))
        .expect("the mock answers");
    assert!(
        started < failed,
        "the start is reported under the failed task"
    );
    assert!(result.environmental.is_none(), "the start itself worked");
    assert_restored(&reactor).await;
}

/// The pods never go, so the stop waits out the task's deadline, and the patch it sent is still
/// undone.
#[tokio::test]
async fn a_task_past_its_deadline_starts_the_operator() {
    let reactor = commons_operator();
    let scenario = scenario(
        "exclusive: true
tasks:
  - id: without-restarter
    timeout: 1s
    steps:
      - operator: {stop: commons-operator}",
    );

    let (result, events) = run(&reactor, &scenario, CleanupMode::Always).await;

    assert!(!result.passed);
    let failure = task_failure(&events).expect("the mock answers");
    assert!(
        failure.contains("pod commons-operator-pod is still there"),
        "{failure}"
    );
    assert_eq!(
        starts(&events),
        [(Some("failed".to_string()), 1, None, true)]
    );
    assert_restored(&reactor).await;
}

/// Without the count there is nothing to restore to, and every later combination would run
/// without the operator, so the run stops.
#[tokio::test]
async fn a_start_that_fails_at_the_end_of_the_task_stops_the_run() {
    let reactor = commons_operator();
    pods_go_when_stopped(&reactor);
    let scenario = scenario(
        "exclusive: true
tasks:
  - id: without-restarter
    steps:
      - operator: {stop: commons-operator}
      - patch:
          apiVersion: apps/v1
          kind: Deployment
          metadata:
            name: commons-operator-deployment
            annotations: {jig.stackable.tech/replicas: null}",
    );

    let (result, events) = run(&reactor, &scenario, CleanupMode::Always).await;

    assert!(!result.passed);
    let reason = result.environmental.expect("the run stops");
    assert!(
        reason.contains("could not start commons-operator again after the task passed"),
        "{reason}"
    );
    assert!(reason.contains("jig cleanup --run testrun"), "{reason}");
    assert!(starts(&events).is_empty());
    assert_eq!(replicas(&reactor).await, Some(0));
}

#[tokio::test]
async fn a_count_something_else_changed_while_stopped_is_left_as_it_is() {
    let reactor = commons_operator();
    pods_go_when_stopped(&reactor);
    let scenario = scenario(
        "exclusive: true
tasks:
  - id: without-restarter
    steps:
      - operator: {stop: commons-operator}
      - patch:
          apiVersion: apps/v1
          kind: Deployment
          metadata: {name: commons-operator-deployment}
          spec: {replicas: 2}
          status: {availableReplicas: 2, updatedReplicas: 2}",
    );

    let (result, events) = run(&reactor, &scenario, CleanupMode::Always).await;

    assert!(result.passed, "{:?}", task_failure(&events));
    assert_eq!(
        starts(&events),
        [(Some("passed".to_string()), 1, Some(2), true)]
    );
    assert_eq!(replicas(&reactor).await, Some(2));
    assert_eq!(marker(&reactor, "labels", STOPPED_BY).await, None);
}

#[tokio::test]
async fn an_operator_another_run_stopped_is_refused_and_left_to_that_run() {
    let reactor = commons_operator();
    reactor
        .patch(
            "stackable-operators",
            &yaml(
                "apiVersion: apps/v1
kind: Deployment
metadata:
  name: commons-operator-deployment
  labels: {jig.stackable.tech/stopped-by: otherrun}
  annotations: {jig.stackable.tech/replicas: \"1\"}
spec: {replicas: 0}",
            ),
        )
        .await
        .expect("the mock answers");

    let (result, events) = run(&reactor, &scenario(STOP_THEN_START), CleanupMode::Always).await;

    assert!(!result.passed);
    let failure = task_failure(&events).expect("the mock answers");
    assert!(
        failure.contains("already stopped by run otherrun") && failure.contains("--run otherrun"),
        "{failure}"
    );
    assert!(starts(&events).is_empty());
    assert_eq!(
        marker(&reactor, "labels", STOPPED_BY).await.as_deref(),
        Some("otherrun")
    );
    assert_eq!(replicas(&reactor).await, Some(0));
}

#[tokio::test]
async fn a_name_no_conversion_webhook_leads_to_is_refused_naming_the_ones_that_do() {
    let reactor = commons_operator();
    let scenario = scenario(
        "exclusive: true
tasks:
  - id: t
    steps:
      - operator: {stop: commons-operator-deployment}",
    );

    let (result, events) = run(&reactor, &scenario, CleanupMode::Always).await;

    assert!(!result.passed);
    let failure = task_failure(&events).expect("the mock answers");
    assert!(
        failure.contains("names a Service called commons-operator-deployment")
            && failure.contains("Operators it can stop: commons-operator"),
        "{failure}"
    );
    assert!(reactor.patched_resources().is_empty());
}

#[tokio::test]
async fn pods_not_run_by_a_deployment_are_refused() {
    let reactor = commons_operator();
    operator_pod(&reactor, "DaemonSet", "commons-operator");

    let (result, events) = run(&reactor, &scenario(STOP_THEN_START), CleanupMode::Always).await;

    assert!(!result.passed);
    let failure = task_failure(&events).expect("the mock answers");
    assert!(
        failure.contains("is not owned by a ReplicaSet"),
        "{failure}"
    );
    assert!(reactor.patched_resources().is_empty());
}

#[tokio::test]
async fn a_service_without_a_selector_is_an_operator_run_outside_the_cluster() {
    let reactor = commons_operator();
    reactor.set_resource(
        "v1",
        "Service",
        "commons-operator",
        yaml("metadata: {name: commons-operator}\nspec: {}"),
    );

    let (result, events) = run(&reactor, &scenario(STOP_THEN_START), CleanupMode::Always).await;

    assert!(!result.passed);
    let failure = task_failure(&events).expect("the mock answers");
    assert!(
        failure.contains("is not running in the cluster"),
        "{failure}"
    );
}

#[test]
fn a_case_that_stops_an_operator_has_to_be_exclusive() {
    let error = parse_error(
        "tasks:
  - id: t
    steps:
      - operator: {stop: commons-operator}",
    );
    assert!(error.contains("needs 'exclusive: true'"), "{error}");
}

#[test]
fn a_start_needs_a_stop_earlier_in_the_same_task() {
    let error = parse_error(
        "exclusive: true
tasks:
  - id: stop
    steps:
      - operator: {stop: commons-operator}
  - id: start
    needs: [stop]
    steps:
      - operator: {start: commons-operator}",
    );
    assert!(
        error.contains("task 'start' starts commons-operator, which no earlier step"),
        "{error}"
    );
}

#[test]
fn a_second_stop_without_a_start_between_is_refused() {
    let error = parse_error(
        "exclusive: true
tasks:
  - id: t
    steps:
      - operator: {stop: commons-operator}
      - operator: {stop: commons-operator}",
    );
    assert!(error.contains("stops commons-operator twice"), "{error}");
}

#[test]
fn an_operator_step_takes_neither_remains_nor_rejected_nor_both_actions() {
    for (step, expected) in [
        (
            "{operator: {stop: commons-operator}, remains: 10s}",
            "'remains' is not valid on an 'operator' step",
        ),
        (
            "{operator: {stop: commons-operator}, rejected: forbidden}",
            "'rejected' goes on",
        ),
        (
            "{operator: {stop: commons-operator, start: commons-operator}}",
            "exactly one of 'stop' or 'start'",
        ),
        (
            "{operator: {scale: commons-operator}}",
            "'stop: <operator>' or 'start: <operator>'",
        ),
    ] {
        let error = parse_error(&format!(
            "exclusive: true\ntasks:\n  - id: t\n    steps:\n      - {step}"
        ));
        assert!(error.contains(expected), "{step}: {error}");
    }
}

/// What a killed jig leaves: the Deployment at 0, with the run's marker and the count.
async fn left_stopped_by(reactor: &MockReactor, run: &str) {
    reactor
        .patch(
            "stackable-operators",
            &yaml(&format!(
                "apiVersion: apps/v1
kind: Deployment
metadata:
  name: commons-operator-deployment
  labels: {{jig.stackable.tech/stopped-by: {run}}}
  annotations: {{jig.stackable.tech/replicas: \"1\"}}
spec: {{replicas: 0}}"
            )),
        )
        .await
        .expect("the mock answers");
}

#[tokio::test]
async fn cleanup_starts_an_operator_a_killed_run_left_stopped() {
    let reactor = commons_operator();
    left_stopped_by(&reactor, "killedrun").await;

    let found = find(reactor.as_ref(), &Target::Run("killedrun".to_string()))
        .await
        .expect("the mock answers");
    assert_eq!(found.stopped.len(), 1);
    assert_eq!(found.stopped[0].namespace, "stackable-operators");
    assert_eq!(found.stopped[0].replicas, Some(1));
    assert!(!found.is_empty());

    let progress = std::sync::Mutex::new(Vec::new());
    let failed = remove(
        reactor.as_ref(),
        &found,
        Duration::from_secs(1),
        Duration::from_millis(10),
        &|p| {
            progress
                .lock()
                .expect("the lock must not be poisoned")
                .push(format!("{p:?}"));
        },
    )
    .await;

    assert_eq!(
        failed,
        0,
        "{:?}",
        progress.lock().expect("the mock answers")
    );
    assert!(matches!(
        progress.lock().expect("the mock answers").first().map(String::as_str),
        Some(p) if p.starts_with("OperatorStarted")
    ));
    assert_restored(&reactor).await;
}

#[tokio::test]
async fn cleanup_of_another_run_leaves_the_stopped_operator_alone() {
    let reactor = commons_operator();
    left_stopped_by(&reactor, "killedrun").await;

    let found = find(reactor.as_ref(), &Target::Run("otherrun".to_string()))
        .await
        .expect("the mock answers");

    assert!(found.stopped.is_empty());
    let found = find(reactor.as_ref(), &Target::All)
        .await
        .expect("the mock answers");
    assert_eq!(found.stopped.len(), 1, "--all finds every run's");
}

#[tokio::test]
async fn cleanup_counts_an_operator_it_cannot_start() {
    let reactor = commons_operator();
    left_stopped_by(&reactor, "killedrun").await;
    reactor
        .patch(
            "stackable-operators",
            &yaml(
                "apiVersion: apps/v1
kind: Deployment
metadata:
  name: commons-operator-deployment
  annotations: {jig.stackable.tech/replicas: lots}",
            ),
        )
        .await
        .expect("the mock answers");
    let found = find(reactor.as_ref(), &Target::Run("killedrun".to_string()))
        .await
        .expect("the mock answers");

    let progress = std::sync::Mutex::new(Vec::new());
    let failed = remove(
        reactor.as_ref(),
        &found,
        Duration::from_secs(1),
        Duration::from_millis(10),
        &|p| {
            if let Progress::OperatorStartFailed { error, .. } = p {
                progress.lock().expect("the mock answers").push(error);
            }
        },
    )
    .await;

    assert_eq!(failed, 1);
    let errors = progress.lock().expect("the mock answers");
    assert!(errors[0].contains("without a readable"), "{errors:?}");
}

#[tokio::test]
async fn an_exit_that_cannot_wait_starts_only_its_own_runs_operators() {
    let reactor = commons_operator();
    left_stopped_by(&reactor, "otherrun").await;

    let restored = jig_core::operator_stop::restore_run(reactor.as_ref(), "testrun")
        .await
        .expect("the mock answers");
    assert!(restored.is_empty(), "{restored:?}");
    assert_eq!(replicas(&reactor).await, Some(0));

    let restored = jig_core::operator_stop::restore_run(reactor.as_ref(), "otherrun")
        .await
        .expect("the mock answers");
    assert_eq!(restored.len(), 1);
    assert!(restored[0].1.is_ok(), "{restored:?}");
    assert_restored(&reactor).await;
}

/// An operator of SDP 25.11 or older serves no conversion webhook, so its Deployment is found by
/// the Helm release stackablectl named after it.
#[tokio::test]
async fn an_operator_serving_no_webhook_is_found_by_its_helm_release() {
    let reactor = MockReactor::new();
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "s3connections.s3.stackable.tech",
        yaml("metadata: {name: s3connections.s3.stackable.tech}\nspec: {group: s3.stackable.tech}"),
    );
    operator_pod(
        &reactor,
        "ReplicaSet",
        "commons-operator-deployment-7d8478df9c",
    );
    reactor.set_resource(
        "apps/v1",
        "Deployment",
        DEPLOYMENT,
        yaml(
            "metadata:
  name: commons-operator-deployment
  namespace: stackable-operators
  labels: {app.kubernetes.io/instance: commons-operator}
  generation: 1
  resourceVersion: \"4711\"
spec:
  replicas: 1
  selector: {matchLabels: {app: commons}}
status: {observedGeneration: 1, availableReplicas: 1, updatedReplicas: 1}",
        ),
    );
    let reactor = Arc::new(reactor);
    pods_go_when_stopped(&reactor);

    let (result, events) = run(&reactor, &scenario(STOP_THEN_START), CleanupMode::Always).await;

    assert!(result.passed, "{:?}", task_failure(&events));
    assert!(events.iter().any(|event| matches!(
        event,
        Event::OperatorStopped { deployment, .. } if deployment == DEPLOYMENT
    )));
    assert_restored(&reactor).await;
}
