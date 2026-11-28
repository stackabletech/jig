//! `rejected:` on `manifests:` and `patch:`: the API server has to refuse the request, with the
//! declared text.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, Refusal, Scenario, Step},
    events::{Event, RejectionOutcome},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use rstest::rstest;
use tokio::sync::mpsc;

const CASE_DIR: &str = "tests/fixtures/rejected";
const INTERNAL: &str = "topics starting with __ are internal to Kafka";

fn opts() -> RunOptions {
    RunOptions {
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

async fn run(reactor: Arc<MockReactor>, scenario: &str) -> (bool, Vec<Event>) {
    let scenario: Scenario = yaml_serde::from_str(scenario).expect("the scenario must parse");
    let config: Config = yaml_serde::from_str("{}").expect("an empty config must parse");
    let runner = Runner::new(reactor);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &config,
            Path::new(CASE_DIR),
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

fn task_error(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("a task must have failed")
}

fn outcomes(events: &[Event]) -> Vec<RejectionOutcome> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::RejectionAnswered { outcome, .. } => Some(*outcome),
            _ => None,
        })
        .collect()
}

fn apply_scenario(rejected: &str) -> String {
    format!(
        "tasks:\n  - id: refuse\n    steps:\n      - manifests: internal-topic.yaml\n        \
         rejected: {rejected}\n"
    )
}

const PATCH_SCENARIO: &str = r"
tasks:
  - id: refuse
    steps:
      - patch: {apiVersion: kafka.stackable.tech/v1alpha1, kind: KafkaTopic, metadata: {name: orders}, spec: {topicName: renamed}}
        rejected: topicName is immutable
";

const REFUSAL: &str = "KafkaTopic.kafka.stackable.tech \"__consumer_offsets\" is invalid: \
                       spec.topicName: Invalid value: \"string\": topics starting with __ are \
                       internal to Kafka";

#[tokio::test]
async fn a_refusal_with_the_text_passes() {
    let reactor = Arc::new(MockReactor::new());
    reactor.refuse("KafkaTopic", "__consumer_offsets", 422, REFUSAL);

    let (passed, events) = run(reactor.clone(), &apply_scenario(INTERNAL)).await;

    assert!(passed, "{events:#?}");
    assert_eq!(outcomes(&events), [RejectionOutcome::Rejected]);
    assert!(
        reactor.applied_resources().is_empty(),
        "a refused object was never created"
    );
}

#[tokio::test]
async fn a_refusal_with_other_text_fails_showing_both() {
    let reactor = Arc::new(MockReactor::new());
    reactor.refuse(
        "KafkaTopic",
        "__consumer_offsets",
        500,
        "Internal error occurred: failed calling webhook \"kafkatopics.kafka.stackable.tech\": \
         connection refused",
    );

    let (passed, events) = run(reactor, &apply_scenario(INTERNAL)).await;

    assert!(!passed);
    assert_eq!(outcomes(&events), [RejectionOutcome::RejectedOtherwise]);
    let error = task_error(&events);
    assert!(
        error.starts_with(&format!(
            "KafkaTopic/__consumer_offsets was rejected, but not with \"{INTERNAL}\":\n500 Invalid: \
             Internal error occurred: failed calling webhook"
        )),
        "{error}"
    );
}

/// The object exists once it is accepted, so teardown has to know about it.
#[tokio::test]
async fn an_accepted_object_fails_the_step_and_is_torn_down() {
    let reactor = Arc::new(MockReactor::new());

    let (passed, events) = run(reactor.clone(), &apply_scenario(INTERNAL)).await;

    assert!(!passed);
    assert_eq!(outcomes(&events), [RejectionOutcome::Accepted]);
    assert_eq!(
        task_error(&events),
        format!(
            "KafkaTopic/__consumer_offsets was accepted, where a rejection with \"{INTERNAL}\" was \
             expected"
        )
    );
    assert!(
        reactor
            .teardown_log()
            .iter()
            .any(|entry| entry.contains("KafkaTopic") && entry.contains("__consumer_offsets")),
        "{:?}",
        reactor.teardown_log()
    );
}

#[tokio::test]
async fn a_regex_matches_one_whole_line_of_the_message() {
    let reactor = Arc::new(MockReactor::new());
    reactor.refuse(
        "KafkaTopic",
        "__consumer_offsets",
        422,
        &format!("admission webhook denied the request\n{REFUSAL}"),
    );

    let (passed, events) = run(
        reactor.clone(),
        &apply_scenario("{$jig/regex: 'admission webhook (denied|refused) the request'}"),
    )
    .await;
    assert!(passed, "{events:#?}");

    // Anchored at both ends, so a fragment of a line is not a match.
    let (passed, events) = run(reactor, &apply_scenario("{$jig/regex: 'webhook denied'}")).await;
    assert!(!passed);
    assert!(
        task_error(&events).contains("rejected, but not with a line matching 'webhook denied'"),
        "{}",
        task_error(&events)
    );
}

#[tokio::test]
async fn a_refused_patch_with_the_text_passes() {
    let reactor = Arc::new(MockReactor::new());
    reactor.refuse(
        "KafkaTopic",
        "orders",
        422,
        "KafkaTopic.kafka.stackable.tech \"orders\" is invalid: spec.topicName: Invalid value: \
         \"string\": topicName is immutable",
    );

    let (passed, events) = run(reactor, PATCH_SCENARIO).await;

    assert!(passed, "{events:#?}");
    assert_eq!(outcomes(&events), [RejectionOutcome::Rejected]);
}

#[tokio::test]
async fn an_accepted_patch_fails_the_step() {
    let reactor = Arc::new(MockReactor::new());

    let (passed, events) = run(reactor.clone(), PATCH_SCENARIO).await;

    assert!(!passed);
    assert_eq!(
        task_error(&events),
        "KafkaTopic/orders was accepted, where a rejection with \"topicName is immutable\" was \
         expected"
    );
    assert_eq!(reactor.patched_resources().len(), 1);
}

/// Only the API server's `Status` is a verdict. A kind the cluster does not serve gets no answer, so
/// it must not read as a refusal, not even one with other text.
#[tokio::test]
async fn an_unserved_kind_is_no_refusal() {
    let reactor = Arc::new(MockReactor::new());
    reactor.mark_not_served("KafkaTopic");

    let (passed, events) = run(reactor.clone(), &apply_scenario(INTERNAL)).await;

    assert!(!passed);
    assert!(outcomes(&events).is_empty(), "{events:#?}");
    let error = task_error(&events);
    assert!(!error.contains("rejected"), "{error}");
    assert!(reactor.applied_resources().is_empty());
}

#[tokio::test]
async fn a_patch_without_an_answer_is_no_refusal() {
    let reactor = Arc::new(MockReactor::new());
    reactor.hang_patches();

    let (passed, events) = run(reactor, PATCH_SCENARIO).await;

    assert!(!passed);
    assert!(outcomes(&events).is_empty(), "{events:#?}");
    let error = task_error(&events);
    assert!(!error.contains("rejected"), "{error}");
}

#[test]
fn the_text_and_the_pattern_parse() {
    let scenario: Scenario = yaml_serde::from_str(&apply_scenario(INTERNAL)).unwrap();
    let Step::Manifests(step) = &scenario.tasks[0].steps[0] else {
        panic!("expected a manifests step");
    };
    assert!(matches!(&step.rejected, Some(Refusal::Text(text)) if text == INTERNAL));

    let scenario: Scenario = yaml_serde::from_str(&apply_scenario("{$jig/regex: 'a|b'}")).unwrap();
    let Step::Manifests(step) = &scenario.tasks[0].steps[0] else {
        panic!("expected a manifests step");
    };
    let refusal = step.rejected.as_ref().expect("rejected must be set");
    assert_eq!(refusal.describe(), "a line matching 'a|b'");
    assert_eq!(refusal.declared(), "{$jig/regex: 'a|b'}");
    assert!(refusal.found_in("x\nb\ny"));
    assert!(!refusal.found_in("ab"));
}

#[rstest]
#[case::on_helm(
    "helm: {release: r, chart: ./c}\n        rejected: no",
    "'rejected' goes on a 'manifests' or 'patch' step"
)]
#[case::on_delete(
    "delete: {apiVersion: v1, kind: ConfigMap, metadata: {name: x}}\n        rejected: no",
    "'rejected' goes on a 'manifests' or 'patch' step"
)]
#[case::with_remains(
    "manifests: a.yaml\n        remains: 5s\n        rejected: no",
    "'remains' and 'rejected' contradict each other"
)]
#[case::empty("manifests: a.yaml\n        rejected: '  '", "an empty one")]
#[case::a_bad_pattern(
    "manifests: a.yaml\n        rejected: {$jig/regex: '('}",
    "does not compile"
)]
#[case::another_directive(
    "manifests: a.yaml\n        rejected: {$jig/notEmpty: true}",
    "'rejected' takes a string or {$jig/regex: '<pattern>'}"
)]
#[case::a_number("manifests: a.yaml\n        rejected: 3", "'rejected' takes a string")]
fn a_malformed_rejected_is_a_parse_error(#[case] step: &str, #[case] expected: &str) {
    let yaml = format!("tasks:\n  - id: t\n    steps:\n      - {step}\n");
    let err = yaml_serde::from_str::<Scenario>(&yaml)
        .unwrap_err()
        .to_string();
    assert!(err.contains(expected), "expected {expected:?} in: {err}");
}
