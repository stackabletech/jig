//! An assertion stops before its deadline when a pod's image does not exist, and for nothing else.
//!
//! The runtime's clock is paused, so the grace period passes as fast as the polls run. The task
//! deadline is real time, which makes it the bound on how long a test that must not stop early
//! polls.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, ManifestsStep, RunConfig, Scenario, Step, Task},
    events::Event,
    executor::{CleanupMode, MISSING_IMAGE_GRACE, RunOptions, Runner},
    reactor::{MockReactor, PodTrouble},
};
use tokio::sync::mpsc;

const NOT_FOUND: &str = "rpc error: code = NotFound desc = failed to pull and unpack image \
    \"oci.stackable.tech/sdp/opa:1.20.2-stackable26.7.0\": failed to resolve reference \
    \"oci.stackable.tech/sdp/opa:1.20.2-stackable26.7.0\": \
    oci.stackable.tech/sdp/opa:1.20.2-stackable26.7.0: not found";

fn trouble(reason: &str, message: &str) -> PodTrouble {
    PodTrouble {
        pod: "opa-server-default-abcde".to_string(),
        container: "opa".to_string(),
        reason: reason.to_string(),
        message: message.to_string(),
        exited: None,
    }
}

/// The `AssertionFailed` diff and the `TaskFailed` error of a run whose one assertion never
/// matches.
async fn run_unmatched(reactor: Arc<MockReactor>, timeout: Duration) -> (String, String) {
    run_unmatched_file(reactor, timeout, "zookeeper.yaml").await
}

/// As [`run_unmatched`], for the assertions in `file`. The diff is the last one reported.
async fn run_unmatched_file(
    reactor: Arc<MockReactor>,
    timeout: Duration,
    file: &str,
) -> (String, String) {
    let wrong: yaml_serde::Value =
        yaml_serde::from_str("status:\n  readyReplicas: 0").expect("the fixture must be valid");
    reactor.set_resource("apps/v1", "StatefulSet", "zookeeper-server-default", wrong);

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
            id: "zk".to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![Step::Manifests(ManifestsStep {
                path: file.to_string(),
                timeout: None,
                remains: None,
                rejected: None,
                service_account: None,
            })],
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
            &RunConfig::from(config.clone()),
            Path::new("tests/fixtures/simple/tests/smoke"),
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the fixture must be valid");

    let (mut diff, mut error) = (None, None);
    while let Ok(event) = rx.try_recv() {
        match event {
            Event::AssertionFailed { diff: d, .. } => diff = Some(d),
            Event::TaskFailed { error: e, .. } => error = Some(e),
            _ => {}
        }
    }
    (
        diff.expect("the assertion must have failed"),
        error.expect("the task must have failed"),
    )
}

#[tokio::test(start_paused = true)]
async fn an_image_the_registry_does_not_have_stops_the_wait_after_the_grace_period() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_unready_pods(&[trouble("ErrImagePull", NOT_FOUND)]);

    // A real-time deadline nothing reaches unless the early stop is missing.
    let started = std::time::Instant::now();
    let (diff, error) = run_unmatched(reactor, Duration::from_secs(30)).await;

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "waited for the deadline: {diff}"
    );
    assert!(diff.contains("readyReplicas: 0"), "{diff}");
    assert!(diff.contains("pods that are not ready"), "{diff}");
    let stopped = format!(
        "before the deadline: Pod/opa-server-default-abcde (opa) has failed for {}s to pull an \
         image its registry does not have",
        MISSING_IMAGE_GRACE.as_secs()
    );
    assert!(diff.contains(&stopped), "{diff}");
    assert!(
        error
            .lines()
            .next()
            .is_some_and(|line| line.contains(&stopped)),
        "the task's first line has to say it ended early: {error}"
    );
}

/// The end-of-run table shows a task's first line only, and with several assertions in the file
/// that line would otherwise be the count of them.
#[tokio::test(start_paused = true)]
async fn several_assertions_stopped_early_lead_with_the_missing_image() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_unready_pods(&[trouble("ErrImagePull", NOT_FOUND)]);

    let (_, error) =
        run_unmatched_file(reactor, Duration::from_secs(30), "three-asserts.yaml").await;

    let mut lines = error.lines();
    assert!(
        lines.next().is_some_and(|line| line
            .contains("before the deadline: Pod/opa-server-default-abcde (opa) has failed")),
        "{error}"
    );
    assert_eq!(
        lines.next(),
        Some("3 assertions in three-asserts.yaml never matched:"),
        "{error}"
    );
    assert_eq!(
        error.matches("before the deadline").count(),
        1,
        "said once: {error}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_pull_the_registry_did_not_answer_waits_for_the_deadline() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_unready_pods(&[
        trouble(
            "ImagePullBackOff",
            "Back-off pulling image \"registry.invalid/foo:1\": ErrImagePull: failed to pull and \
             unpack image \"registry.invalid/foo:1\": failed to resolve reference \
             \"registry.invalid/foo:1\": failed to do request: Head \
             \"https://registry.invalid/v2/foo/manifests/1\": dial tcp: lookup registry.invalid: \
             no such host",
        ),
        trouble(
            "CrashLoopBackOff",
            "back-off 5m0s restarting failed container: file not found",
        ),
    ]);

    // Paused, the runtime's clock passes the grace period many times over within this.
    let (diff, error) = run_unmatched(reactor, Duration::from_millis(300)).await;

    assert!(!diff.contains("before the deadline"), "{diff}");
    assert!(!error.contains("before the deadline"), "{error}");
}

/// A container seen pulling again restarts its grace period, so a tag that comes and goes, or a
/// pull that succeeds and is retried, does not add up to a missing image.
#[tokio::test(start_paused = true)]
async fn a_missing_image_that_clears_in_between_restarts_the_grace_period() {
    let reactor = Arc::new(MockReactor::new());
    let flapping = Arc::clone(&reactor);
    let toggle = tokio::spawn(async move {
        loop {
            flapping.set_unready_pods(&[trouble("ErrImagePull", NOT_FOUND)]);
            tokio::time::sleep(MISSING_IMAGE_GRACE - Duration::from_secs(10)).await;
            flapping.set_unready_pods(&[]);
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });

    let (diff, _) = run_unmatched(reactor, Duration::from_millis(300)).await;
    toggle.abort();

    assert!(!diff.contains("before the deadline"), "{diff}");
}

#[test]
fn only_the_registry_saying_the_image_does_not_exist_counts() {
    let missing = [
        trouble("ErrImagePull", NOT_FOUND),
        trouble(
            "ImagePullBackOff",
            &format!("Back-off pulling image \"x\": ErrImagePull: {NOT_FOUND}"),
        ),
        trouble(
            "ErrImagePull",
            "initializing source docker://example.org/foo:1: reading manifest 1 in \
             example.org/foo: manifest unknown",
        ),
    ];
    for pod in &missing {
        assert!(pod.image_does_not_exist(), "{pod}");
    }

    let transient = [
        trouble(
            "ErrImagePull",
            "failed to pull and unpack image \"x\": failed to resolve reference \"x\": failed to \
             do request: Head \"https://example.org/v2/x/manifests/1\": EOF",
        ),
        trouble(
            "ErrImagePull",
            "failed to resolve reference \"x\": failed to authorize: failed to fetch anonymous \
             token: unexpected status: 401 Unauthorized",
        ),
        trouble(
            "ErrImagePull",
            "failed to resolve reference \"x\": unexpected status from HEAD request: 429 Too \
             Many Requests",
        ),
        trouble(
            "ImagePullBackOff",
            "dial tcp: lookup host.k3d.internal: no such host",
        ),
        // The right words under a reason that is not a pull.
        trouble("CrashLoopBackOff", NOT_FOUND),
        trouble("CreateContainerConfigError", "secret \"creds\" not found"),
    ];
    for pod in &transient {
        assert!(!pod.image_does_not_exist(), "{pod}");
    }
}
