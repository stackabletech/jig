//! `jig.stackable.tech/assertion: all`: every object of a kind carrying the other labels, against
//! `MockReactor`.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, MISSING_IMAGE_GRACE, RunOptions, Runner},
    reactor::{MockReactor, PodTrouble},
};
use tokio::sync::mpsc;

const EVERY_JOB: &str = r"
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: all
status:
  succeeded: 1
";

fn job(name: &str, succeeded: Option<u32>, labels: &[(&str, &str)]) -> yaml_serde::Value {
    let labels: String = labels.iter().fold(String::new(), |all, (key, value)| {
        all + &format!("    {key}: {value}\n")
    });
    let status = succeeded.map_or_else(
        || "status:\n  active: 1\n".to_string(),
        |n| format!("status:\n  succeeded: {n}\n"),
    );
    yaml_serde::from_str(&format!(
        "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: {name}\n  labels:\n    \
         stackable.tech/vendor: Stackable\n{labels}{status}"
    ))
    .expect("the fixture must parse")
}

fn add_job(reactor: &MockReactor, name: &str, succeeded: Option<u32>, labels: &[(&str, &str)]) {
    reactor.set_resource("batch/v1", "Job", name, job(name, succeeded, labels));
}

/// A case directory holding `assert.yaml`, removed when dropped.
struct CaseDir(PathBuf);

impl CaseDir {
    fn new(test: &str, manifest: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("jig-all-assertion-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the case directory must be creatable");
        std::fs::write(dir.join("assert.yaml"), manifest).expect("the manifest must be writable");
        Self(dir)
    }
}

impl Drop for CaseDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Outcome {
    passed: bool,
    events: Vec<Event>,
}

impl Outcome {
    fn failure_diff(&self) -> &str {
        self.events
            .iter()
            .find_map(|event| match event {
                Event::AssertionFailed { diff, .. } => Some(diff.as_str()),
                _ => None,
            })
            .expect("the assertion must have failed")
    }

    fn task_error(&self) -> &str {
        self.events
            .iter()
            .find_map(|event| match event {
                Event::TaskFailed { error, .. } => Some(error.as_str()),
                _ => None,
            })
            .expect("the task must have failed")
    }
}

async fn run(
    reactor: Arc<MockReactor>,
    test: &str,
    manifest: &str,
    step: &str,
    timeout: Duration,
) -> Outcome {
    run_with_config(reactor, test, manifest, step, timeout, "{}").await
}

async fn run_with_config(
    reactor: Arc<MockReactor>,
    test: &str,
    manifest: &str,
    step: &str,
    timeout: Duration,
    config: &str,
) -> Outcome {
    let case_dir = CaseDir::new(test, manifest);
    let scenario: Scenario = yaml_serde::from_str(&format!(
        "tasks:\n  - id: check\n    steps:\n      - manifests: assert.yaml\n{step}"
    ))
    .expect("the scenario must parse");
    let config: Config = yaml_serde::from_str(config).expect("the config must parse");
    let opts = RunOptions {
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
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor)
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config.clone()),
            &case_dir.0,
            &opts,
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
    Outcome {
        passed: result.passed,
        events,
    }
}

#[tokio::test]
async fn passes_when_every_object_matches() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "create-tables", Some(1), &[]);
    add_job(&reactor, "start-job", Some(1), &[]);

    let outcome = run(reactor, "pass", EVERY_JOB, "", Duration::from_secs(1)).await;

    assert!(outcome.passed, "{:?}", outcome.events);
    assert!(outcome.events.iter().any(|event| matches!(
        event,
        Event::AssertionMatched { kind, name, .. } if kind == "Job" && name == "*"
    )));
}

#[tokio::test]
async fn fails_when_one_object_does_not_match() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "create-tables", Some(1), &[]);
    add_job(&reactor, "start-job", None, &[]);

    let outcome = run(
        reactor,
        "partial",
        EVERY_JOB,
        "",
        Duration::from_millis(200),
    )
    .await;

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(
        diff.contains("Assertion failed: Job/*, 1 of 2 do not match"),
        "{diff}"
    );
    assert!(diff.contains("Job/start-job\n"), "{diff}");
    assert!(diff.contains("succeeded: <missing>"), "{diff}");
    assert!(!diff.contains("Job/create-tables"), "{diff}");
    let error = outcome.task_error();
    assert!(error.contains("Job/*: 1 of 2 do not match"), "{error}");
}

/// The poll goes on until every object matches, so a Job finishing late is not a failure.
#[tokio::test]
async fn waits_for_the_last_object_to_match() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "create-tables", Some(1), &[]);
    add_job(&reactor, "start-job", None, &[]);
    let later = Arc::clone(&reactor);
    let finish = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        add_job(&later, "start-job", Some(1), &[]);
    });

    let outcome = run(reactor, "late", EVERY_JOB, "", Duration::from_secs(2)).await;
    finish.await.expect("the late Job must be added");

    assert!(outcome.passed, "{:?}", outcome.events);
}

#[tokio::test]
async fn fails_when_nothing_is_selected() {
    let reactor = Arc::new(MockReactor::new());

    let outcome = run(reactor, "none", EVERY_JOB, "", Duration::from_millis(100)).await;

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(
        diff.contains("no Job in the namespace, and an 'all' assertion needs at least one"),
        "{diff}"
    );
}

#[tokio::test]
async fn the_other_labels_narrow_the_selection() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "airflow-setup", Some(1), &[("app", "airflow")]);
    // Selected by nothing in the assertion, so its state does not matter.
    add_job(&reactor, "trino-setup", None, &[("app", "trino")]);
    let manifest = r"
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: all
    app: airflow
status:
  succeeded: 1
";

    let outcome = run(reactor, "narrow", manifest, "", Duration::from_secs(1)).await;

    assert!(outcome.passed, "{:?}", outcome.events);
    assert!(outcome.events.iter().any(|event| matches!(
        event,
        Event::AssertionMatched { name, .. } if name == "*[app=airflow]"
    )));
}

#[tokio::test]
async fn a_selection_matching_nothing_names_its_labels() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "trino-setup", Some(1), &[("app", "trino")]);
    let manifest = r"
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: all
    app: airflow
";

    let outcome = run(
        reactor,
        "narrow-none",
        manifest,
        "",
        Duration::from_millis(100),
    )
    .await;

    let diff = outcome.failure_diff();
    assert!(
        diff.contains("no Job in the namespace carries app=airflow"),
        "{diff}"
    );
}

/// The first few failing objects get a diff, the next ones a name, the rest a count, so a demo
/// with forty broken objects does not bury the failure report.
#[tokio::test]
async fn many_failures_are_bounded() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "fine", Some(1), &[]);
    for n in 0..20 {
        add_job(&reactor, &format!("broken-{n:02}"), None, &[]);
    }

    let outcome = run(reactor, "many", EVERY_JOB, "", Duration::from_millis(200)).await;

    let diff = outcome.failure_diff();
    assert!(diff.contains("20 of 21 do not match"), "{diff}");
    for shown in ["broken-00", "broken-01", "broken-02"] {
        assert!(diff.contains(&format!("Job/{shown}\n")), "{diff}");
    }
    assert_eq!(diff.matches("succeeded: <missing>").count(), 3, "{diff}");
    assert!(
        diff.contains("and 17 more that do not match: Job/broken-03, "),
        "{diff}"
    );
    assert!(diff.contains("Job/broken-12 and 7 others"), "{diff}");
    assert!(!diff.contains("Job/broken-13"), "{diff}");
    let error = outcome.task_error();
    assert!(error.contains("and 14 more"), "{error}");
}

#[tokio::test]
async fn remains_holds_every_object() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "create-tables", Some(1), &[]);
    add_job(&reactor, "start-job", Some(1), &[]);
    let later = Arc::clone(&reactor);
    let regress = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        add_job(&later, "start-job", None, &[]);
    });

    let outcome = run(
        reactor,
        "hold",
        EVERY_JOB,
        "        remains: 1s\n",
        Duration::from_secs(3),
    )
    .await;
    regress.await.expect("the regression must be applied");

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(diff.contains("then stopped matching"), "{diff}");
    assert!(diff.contains("Job/start-job"), "{diff}");
}

/// The selection is listed again on every check of the hold, so an object that appears during it
/// has to match as well.
#[tokio::test]
async fn remains_holds_an_object_created_during_the_hold() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "create-tables", Some(1), &[]);
    let later = Arc::clone(&reactor);
    let create = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        add_job(&later, "start-job", None, &[]);
    });

    let outcome = run(
        reactor,
        "hold-new",
        EVERY_JOB,
        "        remains: 1s\n",
        Duration::from_secs(3),
    )
    .await;
    create.await.expect("the late Job must be added");

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(diff.contains("then stopped matching"), "{diff}");
    assert!(diff.contains("1 of 2 do not match"), "{diff}");
    assert!(diff.contains("Job/start-job\n"), "{diff}");
}

#[tokio::test]
async fn remains_breaks_when_the_selection_empties() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "airflow-setup", Some(1), &[("app", "airflow")]);
    let later = Arc::clone(&reactor);
    let relabel = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        add_job(&later, "airflow-setup", Some(1), &[("app", "trino")]);
    });
    let manifest = r"
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: all
    app: airflow
status:
  succeeded: 1
";

    let outcome = run(
        reactor,
        "hold-empty",
        manifest,
        "        remains: 1s\n",
        Duration::from_secs(3),
    )
    .await;
    relabel.await.expect("the Job must be relabelled");

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(diff.contains("then stopped matching"), "{diff}");
    assert!(
        diff.contains("no Job in the namespace carries app=airflow"),
        "{diff}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_missing_image_stops_the_wait_early() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "start-job", None, &[]);
    reactor.set_unready_pods(&[PodTrouble {
        pod: "start-job-abcde".to_string(),
        container: "main".to_string(),
        reason: "ErrImagePull".to_string(),
        message: "rpc error: code = NotFound desc = failed to pull and unpack image: not found"
            .to_string(),
        exited: None,
    }]);

    let started = std::time::Instant::now();
    let outcome = run(reactor, "image", EVERY_JOB, "", Duration::from_secs(30)).await;

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "waited for the deadline"
    );
    let diff = outcome.failure_diff();
    assert!(
        diff.contains(&format!(
            "Pod/start-job-abcde (main) has failed for {}s to pull an image",
            MISSING_IMAGE_GRACE.as_secs()
        )),
        "{diff}"
    );
    assert!(diff.contains("Job/start-job"), "{diff}");
}

const THREE_JOBS: &str = r#"
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: all
    jig.stackable.tech/count: "3"
status:
  succeeded: 1
"#;

#[tokio::test]
async fn a_count_passes_on_exactly_that_many() {
    let reactor = Arc::new(MockReactor::new());
    for name in ["a", "b", "c"] {
        add_job(&reactor, name, Some(1), &[]);
    }

    let outcome = run(reactor, "count", THREE_JOBS, "", Duration::from_secs(1)).await;

    assert!(outcome.passed, "{:?}", outcome.events);
}

/// The StatefulSet case: the objects there are all fine, and the rest do not exist yet.
#[tokio::test]
async fn a_count_fails_on_too_few_that_all_match() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "a", Some(1), &[]);

    let outcome = run(
        reactor,
        "count-few",
        THREE_JOBS,
        "",
        Duration::from_millis(200),
    )
    .await;

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(
        diff.contains("Assertion failed: Job/*, 3 expected, 1 found: Job/a\n"),
        "{diff}"
    );
    let error = outcome.task_error();
    assert!(error.contains("Job/*: 3 expected, 1 found"), "{error}");
}

#[tokio::test]
async fn a_count_fails_on_too_many() {
    let reactor = Arc::new(MockReactor::new());
    for name in ["a", "b", "c", "d"] {
        add_job(&reactor, name, Some(1), &[]);
    }

    let outcome = run(
        reactor,
        "count-many",
        THREE_JOBS,
        "",
        Duration::from_millis(200),
    )
    .await;

    let diff = outcome.failure_diff();
    assert!(
        diff.contains("3 expected, 4 found: Job/a, Job/b, Job/c, Job/d"),
        "{diff}"
    );
}

/// Pods of a StatefulSet appear one at a time, so the poll waits for the last one.
#[tokio::test]
async fn a_count_waits_for_the_last_object_to_appear() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "a", Some(1), &[]);
    add_job(&reactor, "b", Some(1), &[]);
    let later = Arc::clone(&reactor);
    let create = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        add_job(&later, "c", Some(1), &[]);
    });

    let outcome = run(
        reactor,
        "count-late",
        THREE_JOBS,
        "",
        Duration::from_secs(2),
    )
    .await;
    create.await.expect("the late Job must be added");

    assert!(outcome.passed, "{:?}", outcome.events);
}

#[tokio::test]
async fn a_count_can_be_templated() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "a", Some(1), &[]);
    add_job(&reactor, "b", Some(1), &[]);
    let manifest = r#"
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: all
    jig.stackable.tech/count: "{{ consts.replicas }}"
status:
  succeeded: 1
"#;

    let outcome = run_with_config(
        reactor,
        "count-template",
        manifest,
        "",
        Duration::from_millis(200),
        "consts:\n  replicas: 3\n",
    )
    .await;

    let diff = outcome.failure_diff();
    assert!(diff.contains("3 expected, 2 found"), "{diff}");
}

#[tokio::test]
async fn remains_holds_the_count() {
    let reactor = Arc::new(MockReactor::new());
    for name in ["a", "b", "c"] {
        add_job(&reactor, name, Some(1), &[]);
    }
    let later = Arc::clone(&reactor);
    let create = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        add_job(&later, "d", Some(1), &[]);
    });

    let outcome = run(
        reactor,
        "count-hold",
        THREE_JOBS,
        "        remains: 1s\n",
        Duration::from_secs(3),
    )
    .await;
    create.await.expect("the extra Job must be added");

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(diff.contains("then stopped matching"), "{diff}");
    assert!(diff.contains("3 expected, 4 found"), "{diff}");
}

/// Each selected object is matched as a `match` assertion would be, so a positional list is whole.
#[tokio::test]
async fn a_positional_list_is_matched_whole_on_every_object() {
    let reactor = Arc::new(MockReactor::new());
    let with_finalizers = |name: &str, finalizers: &str| {
        yaml_serde::from_str(&format!(
            "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: {name}\n  finalizers: {finalizers}\n"
        ))
        .expect("the fixture must parse")
    };
    reactor.set_resource("batch/v1", "Job", "a", with_finalizers("a", "[x]"));
    reactor.set_resource("batch/v1", "Job", "b", with_finalizers("b", "[x, y]"));
    let manifest = "apiVersion: batch/v1\nkind: Job\nmetadata:\n  labels:\n    \
                    jig.stackable.tech/assertion: all\n  finalizers: [x]\n";

    let outcome = run(
        reactor,
        "whole-list",
        manifest,
        "",
        Duration::from_millis(200),
    )
    .await;

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(diff.contains("1 of 2 do not match"), "{diff}");
    assert!(diff.contains("Job/b\n"), "{diff}");
    assert!(diff.contains("finalizers[1]: y"), "{diff}");
}

const NO_SETUP_JOB: &str = r#"
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: all
    jig.stackable.tech/count: "0"
    app: setup
"#;

#[tokio::test]
async fn a_count_of_zero_passes_on_nothing_selected() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "other", Some(1), &[("app", "other")]);

    let outcome = run(reactor, "zero", NO_SETUP_JOB, "", Duration::from_secs(1)).await;

    assert!(outcome.passed, "{:?}", outcome.events);
}

/// Deletion takes time, so the poll waits for the last object to go, as `absent` does.
#[tokio::test]
async fn a_count_of_zero_waits_for_the_last_object_to_go() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "setup", Some(1), &[("app", "setup")]);
    let later = Arc::clone(&reactor);
    let remove = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        later.remove_resource("batch/v1", "Job", "setup");
    });

    let outcome = run(
        reactor,
        "zero-late",
        NO_SETUP_JOB,
        "",
        Duration::from_secs(2),
    )
    .await;
    remove.await.expect("the Job must be removed");

    assert!(outcome.passed, "{:?}", outcome.events);
}

/// A terminating object is still there, as `kubectl get` and a named `absent` see it.
#[tokio::test]
async fn a_count_of_zero_names_what_is_left_and_whether_it_is_terminating() {
    let reactor = Arc::new(MockReactor::new());
    add_job(&reactor, "setup-a", Some(1), &[("app", "setup")]);
    let mut terminating = job("setup-b", Some(1), &[("app", "setup")]);
    terminating["metadata"]["deletionTimestamp"] = "2026-11-29T10:00:30Z".into();
    reactor.set_resource("batch/v1", "Job", "setup-b", terminating);

    let outcome = run(
        reactor,
        "zero-left",
        NO_SETUP_JOB,
        "",
        Duration::from_millis(200),
    )
    .await;

    assert!(!outcome.passed);
    assert_eq!(
        outcome.failure_diff(),
        "Assertion failed: Job/*[app=setup], 0 expected, 2 found:\n  \
         Job/setup-a\n  \
         Job/setup-b (terminating, deletionTimestamp 2026-11-29T10:00:30Z)\n"
    );
    let error = outcome.task_error();
    assert!(
        error.contains("Job/*[app=setup]: 0 expected, 2 found: Job/setup-a, Job/setup-b"),
        "{error}"
    );
}

/// The claim "the operator does not recreate it": an object appearing breaks the hold.
#[tokio::test]
async fn remains_holds_a_count_of_zero() {
    let reactor = Arc::new(MockReactor::new());
    let later = Arc::clone(&reactor);
    let create = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        add_job(&later, "setup", None, &[("app", "setup")]);
    });

    let outcome = run(
        reactor,
        "zero-hold",
        NO_SETUP_JOB,
        "        remains: 1s\n",
        Duration::from_secs(3),
    )
    .await;
    create.await.expect("the Job must be added");

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(diff.contains("then stopped matching"), "{diff}");
    assert!(
        diff.contains("0 expected, 1 found:\n  Job/setup\n"),
        "{diff}"
    );
}

/// A list the API server refuses is not an empty one.
#[tokio::test]
async fn a_count_of_zero_fails_on_a_refused_list() {
    let reactor = Arc::new(MockReactor::new());
    reactor.forbid_list("Job");

    let outcome = run(
        reactor,
        "zero-forbidden",
        NO_SETUP_JOB,
        "",
        Duration::from_millis(200),
    )
    .await;

    assert!(!outcome.passed);
    let error = outcome.task_error();
    assert!(error.contains("Job is forbidden"), "{error}");
}

/// A kind the cluster does not serve has no objects to list, which is not the same as none left.
#[tokio::test]
async fn a_count_of_zero_fails_on_an_unserved_kind() {
    let reactor = Arc::new(MockReactor::new());
    reactor.mark_not_served("Job");

    let outcome = run(
        reactor,
        "zero-unserved",
        NO_SETUP_JOB,
        "",
        Duration::from_millis(200),
    )
    .await;

    assert!(!outcome.passed);
    let error = outcome.task_error();
    assert!(
        error.contains("failed to discover API resource for batch/v1/Job"),
        "{error}"
    );
}
