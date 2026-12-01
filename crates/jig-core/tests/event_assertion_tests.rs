//! `jig.stackable.tech/assertion: any`: an Event that says something about an object, or with a
//! count of 0 none that does, in either view the API server serves Events in.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    manifest::{Claim, ManifestDocument, parse_manifest_documents},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

const WARNING_ABOUT_TRINO: &str = r"
apiVersion: v1
kind: Event
metadata:
  labels:
    jig.stackable.tech/assertion: any
involvedObject:
  kind: TrinoCluster
  name: trino
type: Warning
reason: ReconcileError
message: {$jig/contains: no-such-s3-connection}
";

const NO_WARNING_ABOUT_TRINO: &str = r#"
apiVersion: v1
kind: Event
metadata:
  labels:
    jig.stackable.tech/assertion: any
    jig.stackable.tech/count: "0"
involvedObject:
  kind: TrinoCluster
  name: trino
type: Warning
"#;

fn core_event(name: &str, object: &str, event_type: &str, reason: &str, message: &str) -> String {
    let (kind, object) = object.split_once('/').expect("Kind/name");
    format!(
        "apiVersion: v1\nkind: Event\nmetadata:\n  name: {name}\ninvolvedObject:\n  apiVersion: \
         trino.stackable.tech/v1alpha1\n  kind: {kind}\n  name: {object}\ntype: {event_type}\n\
         reason: {reason}\nmessage: {message:?}\ncount: 4\n"
    )
}

fn add_event(reactor: &MockReactor, api_version: &str, name: &str, event: &str) {
    reactor.set_resource(
        api_version,
        "Event",
        name,
        yaml_serde::from_str(event).expect("the fixture must parse"),
    );
}

fn add_core_event(
    reactor: &MockReactor,
    name: &str,
    object: &str,
    event_type: &str,
    reason: &str,
    message: &str,
) {
    add_event(
        reactor,
        "v1",
        name,
        &core_event(name, object, event_type, reason, message),
    );
}

/// A case directory holding `assert.yaml`, removed when dropped.
struct CaseDir(PathBuf);

impl CaseDir {
    fn new(test: &str, manifest: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("jig-event-assertion-{test}-{}", std::process::id()));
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
}

async fn run(reactor: Arc<MockReactor>, test: &str, manifest: &str, step: &str) -> Outcome {
    run_for(reactor, test, manifest, step, Duration::from_millis(300)).await
}

async fn run_for(
    reactor: Arc<MockReactor>,
    test: &str,
    manifest: &str,
    step: &str,
    timeout: Duration,
) -> Outcome {
    let case_dir = CaseDir::new(test, manifest);
    let scenario: Scenario = yaml_serde::from_str(&format!(
        "tasks:\n  - id: check\n    steps:\n      - manifests: assert.yaml\n{step}"
    ))
    .expect("the scenario must parse");
    let config: Config = yaml_serde::from_str("{}").expect("the config must parse");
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
            &RunConfig::from(config),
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
async fn one_matching_event_among_others_passes() {
    let reactor = Arc::new(MockReactor::new());
    add_core_event(
        &reactor,
        "trino.1",
        "TrinoCluster/trino",
        "Normal",
        "Applied",
        "applied",
    );
    add_core_event(
        &reactor,
        "trino.2",
        "TrinoCluster/trino",
        "Warning",
        "ReconcileError",
        "S3Connection no-such-s3-connection not found",
    );

    let outcome = run(reactor, "pass", WARNING_ABOUT_TRINO, "").await;

    assert!(outcome.passed, "{:?}", outcome.events);
    assert!(outcome.events.iter().any(|event| matches!(
        event,
        Event::AssertionMatched { kind, name, .. }
            if kind == "Event" && name == "*[about TrinoCluster/trino]"
    )));
}

/// The failure lists what was said about the object, so a reason or a message that is close is
/// visible.
#[tokio::test]
async fn no_matching_event_fails_listing_the_events_about_the_object() {
    let reactor = Arc::new(MockReactor::new());
    add_core_event(
        &reactor,
        "trino.1",
        "TrinoCluster/trino",
        "Warning",
        "ReconcileError",
        "S3Connection other not found",
    );
    add_core_event(
        &reactor,
        "hive.1",
        "HiveCluster/hive",
        "Warning",
        "ReconcileError",
        "no-such-s3-connection",
    );

    let outcome = run(reactor, "none-matches", WARNING_ABOUT_TRINO, "").await;

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(
        diff.contains(
            "Event/*[about TrinoCluster/trino], none of the 1 Events about TrinoCluster/trino \
             matches:\n  Warning TrinoCluster/trino ReconcileError: S3Connection other not found \
             (x4)"
        ),
        "{diff}"
    );
    assert!(!diff.contains("HiveCluster"), "{diff}");
}

#[tokio::test]
async fn no_event_about_the_object_says_so() {
    let reactor = Arc::new(MockReactor::new());

    let outcome = run(reactor, "nothing", WARNING_ABOUT_TRINO, "").await;

    assert!(!outcome.passed);
    assert!(
        outcome
            .failure_diff()
            .contains("no Event about TrinoCluster/trino at all"),
        "{}",
        outcome.failure_diff()
    );
}

#[tokio::test]
async fn a_count_of_zero_passes_with_only_other_events() {
    let reactor = Arc::new(MockReactor::new());
    add_core_event(
        &reactor,
        "trino.1",
        "TrinoCluster/trino",
        "Normal",
        "Applied",
        "applied",
    );
    add_core_event(
        &reactor,
        "hive.1",
        "HiveCluster/hive",
        "Warning",
        "ReconcileError",
        "broken",
    );

    let outcome = run(reactor, "zero-pass", NO_WARNING_ABOUT_TRINO, "").await;

    assert!(outcome.passed, "{:?}", outcome.events);
}

#[tokio::test]
async fn a_count_of_zero_fails_naming_the_event() {
    let reactor = Arc::new(MockReactor::new());
    add_core_event(
        &reactor,
        "trino.1",
        "TrinoCluster/trino",
        "Warning",
        "ReconcileError",
        "S3Connection no-such-s3-connection not found",
    );

    let outcome = run(reactor, "zero-fail", NO_WARNING_ABOUT_TRINO, "").await;

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(
        diff.contains(
            "Event/*[about TrinoCluster/trino], 0 expected, 1 found:\n  Warning \
             TrinoCluster/trino ReconcileError: S3Connection no-such-s3-connection not found (x4)"
        ),
        "{diff}"
    );
}

/// `remains:` on a count of 0 is the claim that the operator says nothing wrong for a while.
#[tokio::test]
async fn a_count_of_zero_held_breaks_on_a_later_event() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource_after(
        "v1",
        "Event",
        "trino.1",
        Duration::from_millis(100),
        yaml_serde::from_str(&core_event(
            "trino.1",
            "TrinoCluster/trino",
            "Warning",
            "ReconcileError",
            "broken",
        ))
        .expect("the fixture must parse"),
    );

    let outcome = run_for(
        reactor,
        "zero-held",
        NO_WARNING_ABOUT_TRINO,
        "        remains: 2s\n",
        Duration::from_secs(5),
    )
    .await;

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(diff.contains("held for"), "{diff}");
    assert!(diff.contains("0 expected, 1 found"), "{diff}");
}

/// The `events.k8s.io/v1` view names the object `regarding` and the text `note`, and the
/// assertion is matched in the view it names.
#[tokio::test]
async fn the_events_k8s_io_view_is_matched_by_its_own_fields() {
    let reactor = Arc::new(MockReactor::new());
    add_event(
        &reactor,
        "events.k8s.io/v1",
        "trino.1",
        "apiVersion: events.k8s.io/v1\nkind: Event\nmetadata:\n  name: trino.1\nregarding:\n  \
         kind: TrinoCluster\n  name: trino\ntype: Warning\nreason: ReconcileError\nnote: \
         S3Connection no-such-s3-connection not found\nseries:\n  count: 7\n",
    );
    let manifest = "apiVersion: events.k8s.io/v1\nkind: Event\nmetadata:\n  labels:\n    \
                    jig.stackable.tech/assertion: any\nregarding: {kind: TrinoCluster, name: \
                    trino}\nnote: {$jig/contains: other}\n";

    let outcome = run(reactor, "events-k8s-io", manifest, "").await;

    assert!(!outcome.passed);
    let diff = outcome.failure_diff();
    assert!(
        diff.contains(
            "  Warning TrinoCluster/trino ReconcileError: S3Connection no-such-s3-connection not \
             found (x7)"
        ),
        "{diff}"
    );
}

#[test]
fn an_any_assertion_parses_with_what_it_is_about() {
    let documents =
        parse_manifest_documents(NO_WARNING_ABOUT_TRINO).expect("the document must parse");
    let [ManifestDocument::Assert(spec)] = documents.as_slice() else {
        panic!("one assertion expected: {documents:?}");
    };
    assert_eq!(
        spec.claim,
        Claim::Any {
            none: true,
            about: Some("TrinoCluster/trino".to_string())
        }
    );
}

#[rstest::rstest]
#[case::other_kind(
    "apiVersion: v1\nkind: Pod\nmetadata:\n  labels: {jig.stackable.tech/assertion: any}\nstatus: {phase: Running}\n",
    "an 'any' assertion reads Events, and this one declares kind Pod"
)]
#[case::named(
    "apiVersion: v1\nkind: Event\nmetadata:\n  name: trino.1\n  labels: {jig.stackable.tech/assertion: any}\ntype: Warning\n",
    "declares metadata.name"
)]
#[case::labelled(
    "apiVersion: v1\nkind: Event\nmetadata:\n  labels: {jig.stackable.tech/assertion: any, app: trino}\ntype: Warning\n",
    "Events carry no labels, but this one declares label \"app\""
)]
#[case::count_of_one(
    "apiVersion: v1\nkind: Event\nmetadata:\n  labels: {jig.stackable.tech/assertion: any, jig.stackable.tech/count: \"1\"}\ntype: Warning\n",
    "folds a repeated Event into one object"
)]
#[case::nothing_declared(
    "apiVersion: v1\nkind: Event\nmetadata:\n  labels: {jig.stackable.tech/assertion: any}\n",
    "declares nothing beside metadata"
)]
#[case::other_views_field(
    "apiVersion: v1\nkind: Event\nmetadata:\n  labels: {jig.stackable.tech/assertion: any, jig.stackable.tech/count: \"0\"}\nregarding: {kind: TrinoCluster, name: trino}\n",
    "'regarding' is a field of Events as events.k8s.io/v1"
)]
#[case::other_views_field_the_other_way(
    "apiVersion: events.k8s.io/v1\nkind: Event\nmetadata:\n  labels: {jig.stackable.tech/assertion: any}\nmessage: {$jig/contains: trino}\n",
    "'message' is a field of Events as v1"
)]
#[case::mistyped_field(
    "apiVersion: v1\nkind: Event\nmetadata:\n  labels: {jig.stackable.tech/assertion: any, jig.stackable.tech/count: \"0\"}\nreasn: Boom\n",
    "an Event as v1 has no field 'reasn'"
)]
#[case::mistyped_object_field(
    "apiVersion: v1\nkind: Event\nmetadata:\n  labels: {jig.stackable.tech/assertion: any, jig.stackable.tech/count: \"0\"}\ninvolvedObject: {kind: TrinoCluster, nmae: trino}\n",
    "an object reference has no field 'nmae'"
)]
#[case::other_api_version(
    "apiVersion: events.k8s.io/v1beta1\nkind: Event\nmetadata:\n  labels: {jig.stackable.tech/assertion: any}\ntype: Warning\n",
    "reads Events as apiVersion v1 or events.k8s.io/v1"
)]
fn an_any_assertion_that_cannot_say_which_event_is_refused(
    #[case] manifest: &str,
    #[case] expected: &str,
) {
    let error = format!(
        "{:#}",
        parse_manifest_documents(manifest).expect_err("the document must not parse")
    );
    assert!(error.contains(expected), "{error}");
}

/// Newest last, as the failure report's Warning Events are, whatever order the API lists them in.
#[tokio::test]
async fn the_events_are_listed_newest_last() {
    let reactor = Arc::new(MockReactor::new());
    for (name, reason, at) in [
        ("trino.a", "Later", "2026-11-29T10:05:00Z"),
        ("trino.b", "Earlier", "2026-11-29T10:00:00Z"),
    ] {
        let event = core_event(name, "TrinoCluster/trino", "Normal", reason, "said")
            + &format!("lastTimestamp: \"{at}\"\n");
        add_event(&reactor, "v1", name, &event);
    }

    let outcome = run(reactor, "newest-last", WARNING_ABOUT_TRINO, "").await;

    let diff = outcome.failure_diff();
    let earlier = diff.find("Earlier").expect("listed");
    let later = diff.find("Later").expect("listed");
    assert!(earlier < later, "{diff}");
}
