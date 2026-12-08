//! A step waiting on the cluster stops before its deadline when a Job in the namespace fails
//! while it waits, or when the Job an assertion waits for had failed before it. Not for a Job that
//! is only retrying, nor for another Job that had failed before.
//!
//! The runtime's clock is paused, so the Job's changes and the polls pass as fast as they run. The
//! task deadline is real time, which makes it the bound on how long a test that must not stop
//! early polls.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{CheckStep, Config, ManifestsStep, RunConfig, Scenario, Step, Task},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

const BACKOFF_LIMIT: &str = "Job has reached the specified backoff limit";

fn job(status: &str) -> yaml_serde::Value {
    yaml_serde::from_str(&format!(
        "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: client\n  uid: 1b2c\nstatus:\n{status}"
    ))
    .expect("the fixture must be valid")
}

fn failed_job() -> yaml_serde::Value {
    job(&format!(
        "  failed: 1\n  conditions:\n    - type: FailureTarget\n      status: \"True\"\n    \
         - type: Failed\n      status: \"True\"\n      reason: BackoffLimitExceeded\n      \
         message: {BACKOFF_LIMIT}\n"
    ))
}

/// A pod of the Job failed, and the Job will start another.
fn retrying_job() -> yaml_serde::Value {
    job("  failed: 2\n  active: 1\n")
}

/// Sets the Job to `value` once the runtime's clock has passed `after`, which is after the step's
/// first look at the Jobs.
fn set_job_after(reactor: &Arc<MockReactor>, after: Duration, value: yaml_serde::Value) {
    let reactor = Arc::clone(reactor);
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        reactor.set_resource("batch/v1", "Job", "client", value);
    });
}

fn manifests(file: &str) -> Step {
    Step::Manifests(ManifestsStep {
        path: file.to_string(),
        timeout: None,
        remains: None,
        rejected: None,
        service_account: None,
    })
}

fn check(command: &str) -> Step {
    Step::Check(CheckStep {
        command: jig_core::config::Command::Shell(command.to_string()),
        timeout: None,
        remains: None,
        rejected: None,
        service_account: None,
        control: None,
        bind: Vec::new(),
    })
}

/// How a run of the one task holding `step` ended.
#[derive(Default)]
struct Ended {
    /// The last `AssertionFailed` diff or `CheckFailed` error.
    step_failure: Option<String>,
    task_error: Option<String>,
}

async fn run(reactor: Arc<MockReactor>, timeout: Duration, step: Step) -> Ended {
    let runner = Runner::new(reactor);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let opts = RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout,
        poll_interval: Duration::from_secs(1),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    };
    let scenario = Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: "client".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![step],
            if_condition: None,
            vars: HashMap::default(),
        }],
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

    runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the fixture must be valid");

    let mut ended = Ended::default();
    while let Ok(event) = rx.try_recv() {
        match event {
            Event::AssertionFailed { diff, .. } => ended.step_failure = Some(diff),
            Event::CheckFailed { error, .. } => ended.step_failure = Some(error),
            Event::TaskFailed { error, .. } => ended.task_error = Some(error),
            _ => {}
        }
    }
    ended
}

#[tokio::test(start_paused = true)]
async fn a_job_failing_while_an_assertion_waits_stops_the_wait() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("batch/v1", "Job", "client", retrying_job());
    set_job_after(&reactor, Duration::from_secs(5), failed_job());

    // A real-time deadline nothing reaches unless the early stop is missing.
    let started = std::time::Instant::now();
    let ended = run(
        reactor,
        Duration::from_secs(30),
        manifests("job-succeeded.yaml"),
    )
    .await;

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "waited for the deadline"
    );
    let diff = ended.step_failure.expect("the assertion must have failed");
    let stopped = format!(
        "before the deadline: Job/client has failed: BackoffLimitExceeded: {BACKOFF_LIMIT}"
    );
    assert!(diff.contains(&stopped), "{diff}");
    assert!(
        diff.contains("succeeded"),
        "the diff is still there: {diff}"
    );
    let error = ended.task_error.expect("the task must have failed");
    assert!(
        error
            .lines()
            .next()
            .is_some_and(|line| line.contains(&stopped)),
        "the task's first line has to say it ended early: {error}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_job_failing_while_a_check_waits_stops_the_check() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("kubectl wait job/client", 1, "", "timed out waiting");
    set_job_after(&reactor, Duration::from_secs(5), failed_job());

    let started = std::time::Instant::now();
    let ended = run(
        reactor,
        Duration::from_secs(30),
        check("kubectl wait job/client"),
    )
    .await;

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "waited for the deadline"
    );
    let error = ended.step_failure.expect("the check must have failed");
    let mut lines = error.lines();
    assert!(
        lines.next().is_some_and(|line| line
            .contains("before the deadline: Job/client has failed: BackoffLimitExceeded")),
        "{error}"
    );
    assert_eq!(
        lines.next(),
        Some("exited with code 1: timed out waiting"),
        "{error}"
    );
}

/// Failed pods alone are not the Job giving up: only its `Failed` condition is.
#[tokio::test(start_paused = true)]
async fn a_job_that_succeeds_on_a_retry_is_waited_for() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("batch/v1", "Job", "client", retrying_job());
    set_job_after(
        &reactor,
        Duration::from_secs(20),
        job(
            "  failed: 2\n  succeeded: 1\n  conditions:\n    - type: Complete\n      status: \"True\"\n",
        ),
    );

    let ended = run(
        reactor,
        Duration::from_secs(30),
        manifests("job-succeeded.yaml"),
    )
    .await;

    assert_eq!(ended.step_failure, None);
    assert_eq!(ended.task_error, None);
}

/// A test can make a Job fail on purpose and go on waiting for other things.
#[tokio::test(start_paused = true)]
async fn a_job_that_had_failed_before_the_step_does_not_stop_another_assertion() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("batch/v1", "Job", "client", failed_job());

    let ended = run(reactor, Duration::from_millis(300), manifests("slow.yaml")).await;

    let diff = ended.step_failure.expect("the assertion must have failed");
    assert!(!diff.contains("before the deadline"), "{diff}");
}

/// A step before outran the Job, and its failure is final.
#[tokio::test(start_paused = true)]
async fn an_assertion_on_a_job_that_had_failed_before_the_step_stops() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("batch/v1", "Job", "client", failed_job());

    let started = std::time::Instant::now();
    let ended = run(
        reactor,
        Duration::from_secs(30),
        manifests("job-succeeded.yaml"),
    )
    .await;

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "waited for the deadline"
    );
    let diff = ended.step_failure.expect("the assertion must have failed");
    assert!(
        diff.contains("before the deadline: Job/client has failed: BackoffLimitExceeded"),
        "{diff}"
    );
}

/// Failed before the step, but a check names no object jig could tell it from any other Job.
#[tokio::test(start_paused = true)]
async fn a_check_after_a_job_had_failed_waits_for_its_deadline() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("batch/v1", "Job", "client", failed_job());
    reactor.set_command_result("kubectl wait job/client", 1, "", "timed out waiting");

    let ended = run(
        reactor,
        Duration::from_millis(300),
        check("kubectl wait job/client"),
    )
    .await;

    let error = ended.step_failure.expect("the check must have failed");
    assert!(!error.contains("before the deadline"), "{error}");
}

/// The early stop looks once more, so waiting for the failure itself passes.
#[tokio::test(start_paused = true)]
async fn an_assertion_the_failed_job_satisfies_matches() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("batch/v1", "Job", "client", retrying_job());
    set_job_after(&reactor, Duration::from_secs(5), failed_job());

    let ended = run(
        reactor,
        Duration::from_secs(30),
        manifests("job-failed.yaml"),
    )
    .await;

    assert_eq!(ended.step_failure, None);
    assert_eq!(ended.task_error, None);
}

/// A step claiming the Job fails waits for the rest of its claims after it does, in whichever order
/// the file declares them.
#[rstest::rstest]
#[case::job_first("job-failed-then-phase.yaml")]
#[case::job_last("phase-then-job-failed.yaml")]
#[tokio::test(start_paused = true)]
async fn a_job_the_step_asserts_failed_stops_no_wait(#[case] file: &str) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("batch/v1", "Job", "client", retrying_job());
    set_job_after(&reactor, Duration::from_secs(5), failed_job());
    let later = Arc::clone(&reactor);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        later.set_resource(
            "v1",
            "ConfigMap",
            "application",
            yaml_serde::from_str(
                "{apiVersion: v1, kind: ConfigMap, metadata: {name: application}, data: {phase: Failed}}",
            )
            .expect("the fixture must parse"),
        );
    });

    let ended = run(reactor, Duration::from_secs(30), manifests(file)).await;

    assert_eq!(ended.step_failure, None);
    assert_eq!(ended.task_error, None);
}

/// Naming the Job is not enough: an assertion expecting it to succeed still stops at its failure.
#[tokio::test(start_paused = true)]
async fn a_job_the_step_asserts_succeeded_still_stops_the_wait() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("batch/v1", "Job", "client", retrying_job());
    set_job_after(&reactor, Duration::from_secs(5), failed_job());

    let started = std::time::Instant::now();
    let ended = run(
        reactor,
        Duration::from_secs(30),
        manifests("phase-then-job-succeeded.yaml"),
    )
    .await;

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "waited for the deadline"
    );
    let error = ended.task_error.expect("the task must have failed");
    assert!(
        error.contains("before the deadline: Job/client has failed: BackoffLimitExceeded"),
        "{error}"
    );
}

/// The claim covers only the Job it names: another Job failing still ends the wait.
#[tokio::test(start_paused = true)]
async fn another_job_failing_still_stops_a_step_that_asserts_one_failed() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("batch/v1", "Job", "client", retrying_job());
    set_job_after(&reactor, Duration::from_secs(5), failed_job());
    let later = Arc::clone(&reactor);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(8)).await;
        let mut other = failed_job();
        other["metadata"]["name"] = "other".into();
        other["metadata"]["uid"] = "3d4e".into();
        later.set_resource("batch/v1", "Job", "other", other);
    });

    let started = std::time::Instant::now();
    let ended = run(
        reactor,
        Duration::from_secs(30),
        manifests("job-failed-then-phase.yaml"),
    )
    .await;

    assert!(
        started.elapsed() < Duration::from_secs(15),
        "waited for the deadline"
    );
    let error = ended.task_error.expect("the task must have failed");
    assert!(
        error.contains("before the deadline: Job/other has failed: BackoffLimitExceeded"),
        "{error}"
    );
}
