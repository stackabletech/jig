//! `rejected:`: the API server has to refuse a `manifests:` or `patch:` request, and a `run:` or
//! `check:` command has to exit non-zero, each with the declared text.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, Refusal, RunConfig, Scenario, Step},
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

async fn run(reactor: Arc<MockReactor>, scenario: &str) -> (bool, Vec<Event>) {
    let scenario: Scenario = yaml_serde::from_str(scenario).expect("the scenario must parse");
    let config: Config = yaml_serde::from_str("{}").expect("an empty config must parse");
    let runner = Runner::new(reactor);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config.clone()),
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
    "'rejected' goes on a 'manifests', 'patch', 'run' or 'check' step"
)]
#[case::on_delete(
    "delete: {apiVersion: v1, kind: ConfigMap, metadata: {name: x}}\n        rejected: no",
    "'rejected' goes on a 'manifests', 'patch', 'run' or 'check' step"
)]
#[case::with_remains(
    "manifests: a.yaml\n        remains: 5s\n        rejected: no",
    "'remains' and 'rejected' contradict each other"
)]
#[case::check_with_remains(
    "check: 'true'\n        remains: 5s\n        rejected: no",
    "'remains' and 'rejected' contradict each other"
)]
#[case::empty("manifests: a.yaml\n        rejected: '  '", "an empty one")]
#[case::a_bad_pattern(
    "manifests: a.yaml\n        rejected: {$jig/regex: '('}",
    "does not compile"
)]
#[case::a_catch_all_pattern(
    "manifests: a.yaml\n        rejected: {$jig/regex: '.*'}",
    "matches an empty line"
)]
#[case::a_pattern_with_an_empty_alternative(
    "patch: {apiVersion: v1, kind: ConfigMap, metadata: {name: a}}\n        rejected: {$jig/regex: 'immutable|'}",
    "matches an empty line"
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

const DENIED: &str = "OPA denied the request";
const AS_ALICE: &str = "./as_user.sh alice -ls /bob";

fn command_scenario(kind: &str, rejected: &str) -> String {
    format!(
        "tasks:\n  - id: refuse\n    steps:\n      - {kind}: {AS_ALICE}\n        timeout: 1s\n        \
         rejected: {rejected}\n"
    )
}

fn failure_output(events: &[Event]) -> (String, String) {
    events
        .iter()
        .find_map(|event| match event {
            Event::RunFailed { stdout, stderr, .. } | Event::CheckFailed { stdout, stderr, .. } => {
                Some((stdout.clone(), stderr.clone()))
            }
            _ => None,
        })
        .expect("a command must have failed")
}

fn answers(events: &[Event]) -> Vec<Option<String>> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::RejectionAnswered { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

#[rstest]
#[case::run("run")]
#[case::check("check")]
#[tokio::test]
async fn a_command_failing_with_the_text_passes(#[case] kind: &str) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(
        AS_ALICE,
        1,
        "",
        &format!(
            "ls: Permission denied\norg.apache.hadoop.security.AccessControlException: {DENIED}\n"
        ),
    );

    let (passed, events) = run(reactor.clone(), &command_scenario(kind, DENIED)).await;

    assert!(passed, "{events:#?}");
    assert_eq!(outcomes(&events), [RejectionOutcome::Rejected]);
    assert_eq!(
        answers(&events),
        [Some(format!(
            "org.apache.hadoop.security.AccessControlException: {DENIED}"
        ))]
    );
    assert_eq!(reactor.command_attempts(AS_ALICE), 1);
}

/// What the command printed on stdout counts as much as stderr: a client that reports its
/// refusal there is no less refused.
#[tokio::test]
async fn the_text_may_be_on_stdout() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(AS_ALICE, 2, &format!("{DENIED}\n"), "exiting\n");

    let (passed, events) = run(reactor, &command_scenario("run", DENIED)).await;

    assert!(passed, "{events:#?}");
}

#[tokio::test]
async fn a_run_failing_without_the_text_fails_with_its_output() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(
        AS_ALICE,
        1,
        "",
        "ls: Call to hdfs:8020 failed: Connection refused\n",
    );

    let (passed, events) = run(reactor.clone(), &command_scenario("run", DENIED)).await;

    assert!(!passed);
    assert_eq!(outcomes(&events), [RejectionOutcome::RejectedOtherwise]);
    assert_eq!(
        task_error(&events),
        format!(
            "command '{AS_ALICE}' failed, but not with \"{DENIED}\": exited with code 1: ls: Call \
             to hdfs:8020 failed: Connection refused"
        )
    );
    assert!(failure_output(&events).1.contains("Connection refused"));
    assert_eq!(reactor.command_attempts(AS_ALICE), 1, "a run: runs once");
}

#[tokio::test]
async fn a_check_retries_an_attempt_without_the_text() {
    let reactor = Arc::new(MockReactor::new());
    reactor.fail_command_times(AS_ALICE, 2);
    reactor.set_command_result(AS_ALICE, 1, "", DENIED);

    let (passed, events) = run(reactor.clone(), &command_scenario("check", DENIED)).await;

    assert!(passed, "{events:#?}");
    assert_eq!(reactor.command_attempts(AS_ALICE), 3);
    let retried = events.iter().find_map(|event| match event {
        Event::AssertionRetrying { detail, .. } => Some(detail.clone()),
        _ => None,
    });
    assert_eq!(
        retried.as_deref(),
        Some(
            "failed without \"OPA denied the request\": exited with code 1: mock: ./as_user.sh \
             alice -ls /bob not ready yet"
        )
    );
}

#[tokio::test]
async fn a_check_never_failing_with_the_text_fails_at_the_deadline() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(AS_ALICE, 1, "", "Connection refused");

    let (passed, events) = run(reactor.clone(), &command_scenario("check", DENIED)).await;

    assert!(!passed);
    assert!(
        reactor.command_attempts(AS_ALICE) > 1,
        "it must have retried"
    );
    assert_eq!(outcomes(&events), [RejectionOutcome::RejectedOtherwise]);
    assert!(
        task_error(&events).starts_with(&format!(
            "failed without \"{DENIED}\": exited with code 1: Connection refused"
        )),
        "{}",
        task_error(&events)
    );
    assert_eq!(failure_output(&events).1, "Connection refused");
}

/// What had to be refused got through, and may have changed something, so a later refusal would
/// prove nothing: the check fails on that attempt rather than polling on.
#[rstest]
#[case::run("run", 0)]
#[case::check_at_once("check", 0)]
#[case::check_after_a_failure("check", 1)]
#[tokio::test]
async fn a_command_exiting_0_fails_at_once(#[case] kind: &str, #[case] failures_first: usize) {
    let reactor = Arc::new(MockReactor::new());
    reactor.fail_command_times(AS_ALICE, failures_first);
    reactor.set_command_result(AS_ALICE, 0, "Found 1 items\n", "");

    let (passed, events) = run(reactor.clone(), &command_scenario(kind, DENIED)).await;

    assert!(!passed);
    assert_eq!(reactor.command_attempts(AS_ALICE), failures_first + 1);
    assert_eq!(outcomes(&events), [RejectionOutcome::Accepted]);
    assert!(
        task_error(&events).starts_with(&format!(
            "{}command '{AS_ALICE}' exited 0, so what it sent got through, where a rejection with \
             \"{DENIED}\" was expected",
            if kind == "check" { "check " } else { "" }
        )),
        "{}",
        task_error(&events)
    );
    assert_eq!(failure_output(&events).0, "Found 1 items\n");
}

#[rstest]
#[case::whole_line("{$jig/regex: '.*(certificate_required|bad_certificate).*'}", true)]
#[case::fragment("{$jig/regex: 'certificate_required'}", false)]
#[tokio::test]
async fn a_regex_matches_one_whole_line_of_the_output(
    #[case] rejected: &str,
    #[case] passes: bool,
) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(
        AS_ALICE,
        1,
        "",
        "connecting\nSSL routines::tlsv13 alert certificate required: certificate_required\n",
    );

    let (passed, events) = run(reactor, &command_scenario("run", rejected)).await;

    assert_eq!(passed, passes, "{events:#?}");
}

/// A command the deadline ended did not answer, whatever it had printed, so it is neither refused
/// nor accepted.
#[rstest]
#[case::run("run")]
#[case::check("check")]
#[tokio::test]
async fn a_command_the_deadline_ended_is_no_refusal(#[case] kind: &str) {
    let reactor = Arc::new(MockReactor::new());
    reactor.hang_command_printing(AS_ALICE, "", DENIED);

    let (passed, events) = run(reactor, &command_scenario(kind, DENIED)).await;

    assert!(!passed);
    assert!(outcomes(&events).is_empty(), "{events:#?}");
    let error = task_error(&events);
    assert!(!error.contains("rejected"), "{error}");
    assert!(error.contains("deadline"), "{error}");
}

#[rstest]
#[case::run("run")]
#[case::check("check")]
#[tokio::test]
async fn a_program_is_refused_the_same_way(#[case] kind: &str) {
    let reactor = MockReactor::new();
    // The copy into the pod carries the generated namespace, so only the exec is registered.
    reactor.pass_unknown_commands();
    reactor.set_command_result_for_suffix("'alice' '-ls' '/bob'", 1, "", DENIED);
    let scenario = format!(
        "tasks:\n  - id: refuse\n    steps:\n      - {kind}: {{program: as_user.sh, pod: client-0, \
         args: [alice, -ls, /bob]}}\n        rejected: {DENIED}\n"
    );

    let (passed, events) = run(Arc::new(reactor), &scenario).await;

    assert!(passed, "{events:#?}");
    assert_eq!(outcomes(&events), [RejectionOutcome::Rejected]);
}
