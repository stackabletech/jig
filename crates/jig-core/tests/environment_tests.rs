//! A failure outside the test stops the run rather than recurring in every combination, and a
//! failed namespace with nothing in it is not kept.
use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, HelmStep, RunConfig, RunStep, Scenario, Step, Task, TeardownPolicy},
    events::{Event, MatrixEvent},
    executor::{CleanupMode, RunOptions, RunResult, Runner},
    matrix_runner::{MatrixOptions, MatrixResult, MatrixRunner},
    reactor::{KindRef, MockReactor},
};
use tokio::sync::mpsc;

const REFUSED: &str = "Error: looks like \"http://127.0.0.1:9\" is not a valid chart repository \
                       or cannot be reached: Get \"http://127.0.0.1:9/index.yaml\": dial tcp \
                       127.0.0.1:9: connect: connection refused";

fn opts(cleanup: CleanupMode) -> RunOptions {
    RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    }
}

fn config() -> Config {
    yaml_serde::from_str(
        "consts: {}\ndimensions:\n  variant:\n    values: [a, b, c]\n    default: a\n",
    )
    .expect("the config parses")
}

fn helm(repo: &str) -> Step {
    Step::Helm(HelmStep {
        release: "minio".to_string(),
        chart: "minio".to_string(),
        repo: Some(repo.to_string()),
        version: Some("5.0.0".to_string()),
        values: None,
        timeout: None,
    })
}

fn run(command: &str) -> Step {
    Step::Run(RunStep {
        command: jig_core::config::Command::Shell(command.to_string()),
        timeout: None,
        rejected: None,
        service_account: None,
        control: None,
        bind: Vec::new(),
    })
}

fn scenario(step: Step) -> Scenario {
    Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "install".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![step],
            if_condition: None,
            vars: HashMap::default(),
        }],
        known_defect: None,
    }
}

async fn run_one(
    reactor: &Arc<MockReactor>,
    step: Step,
    cleanup: CleanupMode,
) -> (RunResult, Vec<Event>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor.clone())
        .run_scenario(
            "env",
            &scenario(step),
            &RunConfig::from(config()),
            Path::new("."),
            &opts(cleanup),
            &HashMap::from([("variant".to_string(), "a".into())]),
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

async fn run_matrix(reactor: Arc<MockReactor>, step: Step) -> (MatrixResult, Vec<MatrixEvent>) {
    let combinations: Vec<_> = ["a", "b", "c"]
        .iter()
        .map(|v| HashMap::from([("variant".to_string(), (*v).into())]))
        .collect();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = MatrixRunner::run(
        "env",
        &scenario(step),
        &RunConfig::from(config()),
        Path::new("."),
        &opts(CleanupMode::OnSuccess),
        &MatrixOptions {
            parallel: 1,
            repeat: 1,
        },
        &combinations,
        &jig_core::facts::ClusterFacts::detect(&[]),
        reactor,
        tx,
    )
    .await
    .expect("the matrix runs");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    (result, events)
}

#[tokio::test]
async fn a_helm_step_that_cannot_connect_is_environmental() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result_for_prefix("helm upgrade", 1, "", REFUSED);

    let (result, events) = run_one(&reactor, helm("http://127.0.0.1:9"), CleanupMode::Always).await;

    let reason = result
        .environmental
        .expect("a refused connection is not the test's");
    assert_eq!(
        reason,
        "helm release 'minio' could not connect: dial tcp 127.0.0.1:9: connect: connection refused"
    );
    // The task's own failure reads as it does for any helm failure.
    assert!(events.iter().any(|e| matches!(
        e,
        Event::TaskFailed { error, .. } if error.starts_with("helm release 'minio' failed: Error: looks like")
    )));
}

/// An HTTP answer means the repository was reached, so what it said is about the test: here a
/// chart version that the repository does not have, which a dimension may well have chosen.
#[tokio::test]
async fn a_helm_answer_is_the_tests_failure() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result_for_prefix(
        "helm upgrade",
        1,
        "",
        "Error: chart \"minio\" version \"5.0.0\" not found in http://127.0.0.1:9 repository",
    );

    let (result, _) = run_one(&reactor, helm("http://127.0.0.1:9"), CleanupMode::Always).await;

    assert_eq!(result.environmental, None);
}

#[tokio::test]
async fn a_templated_repository_is_never_environmental() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result_for_prefix("helm upgrade", 1, "", REFUSED);

    let (result, _) = run_one(
        &reactor,
        helm("http://127.0.0.1:9/{{ dimensions.variant }}"),
        CleanupMode::Always,
    )
    .await;

    assert_eq!(result.environmental, None);
}

#[tokio::test]
async fn a_failed_namespace_with_nothing_in_it_is_deleted() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("false", 1, "", "");

    let (result, events) = run_one(&reactor, run("false"), CleanupMode::OnSuccess).await;

    assert!(!result.passed);
    let empty = events
        .iter()
        .position(|e| matches!(e, Event::NamespaceEmpty));
    let cleanup = events
        .iter()
        .position(|e| matches!(e, Event::CleanupStarted));
    assert!(
        empty.is_some() && empty < cleanup,
        "NamespaceEmpty must announce the teardown: {events:?}"
    );
    assert_eq!(reactor.deleted_namespaces().len(), 1);
}

/// Something a command created counts, although jig never saw it applied.
#[tokio::test]
async fn a_failed_namespace_holding_an_object_is_kept() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("false", 1, "", "");
    reactor.add_object(&KindRef::new("v1", "Pod"), "made-by-a-command", &[]);

    let (_, events) = run_one(&reactor, run("false"), CleanupMode::OnSuccess).await;

    assert!(!events.iter().any(|e| matches!(e, Event::NamespaceEmpty)));
    assert!(!events.iter().any(|e| matches!(e, Event::CleanupStarted)));
    assert!(reactor.deleted_namespaces().is_empty());
}

#[tokio::test]
async fn a_namespace_that_cannot_be_listed_is_kept() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("false", 1, "", "");
    reactor.fail_namespace_contents("failed to list PodMetrics in ns: service unavailable");

    let (_, events) = run_one(&reactor, run("false"), CleanupMode::OnSuccess).await;

    assert!(!events.iter().any(|e| matches!(e, Event::CleanupStarted)));
    assert!(reactor.deleted_namespaces().is_empty());
}

#[tokio::test]
async fn cleanup_never_keeps_an_empty_namespace() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("false", 1, "", "");

    let (_, events) = run_one(&reactor, run("false"), CleanupMode::Never).await;

    assert!(!events.iter().any(|e| matches!(e, Event::NamespaceEmpty)));
    assert!(reactor.deleted_namespaces().is_empty());
}

#[tokio::test]
async fn an_environmental_failure_starts_no_further_combination() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result_for_prefix("helm upgrade", 1, "", REFUSED);

    let (result, events) = run_matrix(reactor, helm("http://127.0.0.1:9")).await;

    assert_eq!(
        (result.failed, result.skipped, result.total),
        (1, 2, 3),
        "the first combination fails and the other two never start"
    );
    assert!(
        result
            .stopped
            .as_deref()
            .is_some_and(|r| r.contains("connection refused")),
        "{:?}",
        result.stopped
    );
    let stops: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            MatrixEvent::Stopped { index, .. } => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(stops, vec![0], "the reason is said once");
    let skips: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            MatrixEvent::CombinationSkipped { index, reason } => Some((*index, reason.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(skips, vec![(1, "run stopped"), (2, "run stopped")]);
}

/// A failure jig cannot tell apart from the test's own, with the cluster answering, runs every
/// combination as before.
#[tokio::test]
async fn a_test_failure_on_a_reachable_cluster_does_not_stop_the_run() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("false", 1, "", "");

    let (result, events) = run_matrix(reactor, run("false")).await;

    assert_eq!((result.failed, result.skipped), (3, 0));
    assert_eq!(result.stopped, None);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, MatrixEvent::Stopped { .. }))
    );
}

#[tokio::test]
async fn an_unreachable_cluster_stops_the_run() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("false", 1, "", "");
    reactor.make_unreachable();

    let (result, _) = run_matrix(reactor, run("false")).await;

    assert_eq!((result.failed, result.skipped), (1, 2));
    assert!(
        result
            .stopped
            .as_deref()
            .is_some_and(|r| r.contains("does not answer")),
        "{:?}",
        result.stopped
    );
}

const REPO: Option<&str> = Some("https://charts.example.invalid");

#[rstest::rstest]
#[case::unresolvable(
    "Error: looks like \"https://charts.example.invalid\" is not a valid chart repository or cannot \
     be reached: Get \"https://charts.example.invalid/index.yaml\": dial tcp: lookup \
     charts.example.invalid: no such host",
    REPO,
    "minio",
    Some("dial tcp: lookup charts.example.invalid: no such host")
)]
#[case::oci_tls(
    "Error: failed to do request: Head \"https://registry.example/v2/minio/manifests/5.0.0\": \
     net/http: TLS handshake timeout",
    None,
    "oci://registry.example/minio",
    Some("net/http: TLS handshake timeout")
)]
#[case::not_found(
    "Error: looks like \"https://charts.example.invalid\" is not a valid chart repository or cannot \
     be reached: failed to fetch https://charts.example.invalid/index.yaml : 404 Not Found",
    REPO,
    "minio",
    None
)]
// The API server could not call a webhook: the cluster answered, and the webhook is usually the
// operator under test not being up yet.
#[case::webhook_local_chart(
    "Error: INSTALLATION FAILED: 1 error occurred:\n\t* Internal error occurred: failed calling \
     webhook \"validate.example.com\": failed to call webhook: Post \
     \"https://127.0.0.1:9/validate?timeout=10s\": dial tcp 127.0.0.1:9: connect: connection refused",
    None,
    "./chart",
    None
)]
#[case::webhook_same_host_as_repo(
    "Error: INSTALLATION FAILED: failed calling webhook \"validate.example.com\": Post \
     \"https://127.0.0.1:9/validate\": dial tcp 127.0.0.1:9: connect: connection refused",
    Some("http://127.0.0.1:9"),
    "minio",
    None
)]
#[case::another_host(
    "Error: Kubernetes cluster unreachable: Get \"https://10.0.0.1:6443/version\": dial tcp \
     10.0.0.1:6443: connect: connection refused",
    REPO,
    "minio",
    None
)]
fn helm_names_a_chart_source_it_could_not_reach(
    #[case] stderr: &str,
    #[case] repo: Option<&str>,
    #[case] chart: &str,
    #[case] expected: Option<&str>,
) {
    assert_eq!(
        jig_core::environment::helm_connection_failure(stderr, repo, chart),
        expected
    );
}

#[rstest::rstest]
#[case::passed(false, false, true, 0)]
#[case::red(false, false, false, 1)]
#[case::stopped_after_a_failure(false, true, false, jig_core::environment::EXIT_STOPPED)]
#[case::interrupted_after_a_stop(true, true, false, 130)]
#[case::interrupted_while_passing(true, false, true, 130)]
fn an_interrupt_wins_over_a_stop_and_a_stop_over_failures(
    #[case] interrupted: bool,
    #[case] stopped: bool,
    #[case] all_passed: bool,
    #[case] code: i32,
) {
    assert_eq!(
        jig_core::environment::run_exit_code(interrupted, stopped, all_passed),
        code
    );
}

const DISCOVERY: &str = "Discovery failed for some groups, 1 failing: unable to retrieve the \
                         complete list of server APIs: broken.example.com/v1alpha1";

/// An API group failing discovery holds every namespace on the cluster, so each later combination
/// would fail its teardown the same way.
#[test]
fn a_namespace_held_by_a_failing_api_group_stops_a_must_succeed_run() {
    let reason = jig_core::environment::held_by_discovery_failure(
        TeardownPolicy::MustSucceed,
        "jig-env-1",
        Some(DISCOVERY),
    )
    .expect("the run stops");
    assert!(reason.contains("jig-env-1"), "{reason}");
    assert!(reason.contains("broken.example.com/v1alpha1"), "{reason}");
}

/// Under `best_effort` a later combination's tasks still give a valid result.
#[test]
fn a_namespace_held_by_a_failing_api_group_does_not_stop_a_best_effort_run() {
    assert_eq!(
        jig_core::environment::held_by_discovery_failure(
            TeardownPolicy::BestEffort,
            "jig-env-1",
            Some(DISCOVERY),
        ),
        None
    );
}

#[test]
fn a_namespace_held_by_anything_else_does_not_stop_the_run() {
    assert_eq!(
        jig_core::environment::held_by_discovery_failure(
            TeardownPolicy::MustSucceed,
            "jig-env-1",
            None
        ),
        None
    );
}
