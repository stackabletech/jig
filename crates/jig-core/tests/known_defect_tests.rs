//! `known_defect:`: a failure the case expects passes the combination, and a pass fails it.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::{Event, KnownDefectOutcome, KnownDefectVerdict},
    executor::{CleanupMode, RunOptions, RunResult, Runner},
    markdown::RunContext,
    reactor::MockReactor,
    report::{RunReport, RunSummary, render_combinations, render_counts},
    style::Style,
};
use tokio::sync::mpsc;

const REF: &str = "https://github.com/stackabletech/example/issues/1";

fn opts() -> RunOptions {
    RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::OnSuccess,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    }
}

fn config() -> RunConfig {
    RunConfig::from(Config {
        operators: std::collections::BTreeMap::new(),
        teardown: None,
        consts: HashMap::new(),
        dimensions: HashMap::new(),
        presets: HashMap::new(),
        default_preset: None,
        namespace: jig_core::config::NamespaceConfig::default(),
        cluster_scoped: jig_core::config::ClusterScopedConfig::default(),
        unserved_kinds: jig_core::config::UnservedKindsConfig::default(),
    })
}

/// A case marked with `condition` as its `if:`, whose one task runs `command`.
fn scenario(condition: Option<&str>, command: &str) -> Scenario {
    let condition = condition.map_or_default(|c| format!("\n  if: '{c}'"));
    yaml_serde::from_str(&format!(
        "known_defect:
  ref: {REF}
  reason: TLS is configured and not enforced{condition}
tasks:
  - id: verify
    steps:
      - run: {command}"
    ))
    .expect("the scenario parses")
}

/// A reactor on which `fail` and `other-fail` exit 1 and `pass` exits 0.
fn reactor() -> Arc<MockReactor> {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("fail", 1, "", "connection accepted over plain HTTP");
    reactor.set_command_result("other-fail", 1, "", "the install failed");
    reactor.set_command_result("pass", 0, "", "");
    // Otherwise `--cleanup on-success` finds the namespace empty and deletes it after any failure.
    reactor.fail_namespace_contents("cannot list");
    reactor
}

/// Runs `scenario` with `use_tls` set to `use_tls`.
async fn run(scenario: &Scenario, use_tls: bool) -> (RunResult, Vec<Event>, Arc<MockReactor>) {
    run_with(scenario, use_tls, opts(), reactor()).await
}

async fn run_with(
    scenario: &Scenario,
    use_tls: bool,
    opts: RunOptions,
    reactor: Arc<MockReactor>,
) -> (RunResult, Vec<Event>, Arc<MockReactor>) {
    let dimensions = HashMap::from([(
        "use_tls".to_string(),
        yaml_serde::Value::String(use_tls.to_string()),
    )]);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor.clone())
        .run_scenario(
            "smoke",
            scenario,
            &config(),
            Path::new("."),
            &opts,
            &dimensions,
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the scenario runs");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    (result, events, reactor)
}

/// A case marked with `extra` under `known_defect:`, and `tasks` as its tasks.
fn marked(extra: &str, tasks: &str) -> Scenario {
    yaml_serde::from_str(&format!(
        "known_defect:\n  ref: {REF}\n  reason: fails\n{extra}tasks:\n{tasks}"
    ))
    .expect("the scenario parses")
}

/// `install` passes or fails, `verify` needs it and fails, and `after` needs `verify`.
fn with_task(install: &str) -> Scenario {
    marked(
        "  task: verify\n",
        &format!(
            "  - id: install
    steps:
      - run: {install}
  - id: verify
    needs: [install]
    steps:
      - run: fail
  - id: after
    needs: [verify]
    steps:
      - run: pass
"
        ),
    )
}

/// The marker's `task:` failing, with the tasks behind it skipped, is the expected failure.
#[tokio::test]
async fn the_named_task_failing_is_the_expected_failure() {
    let (result, events, _) = run(&with_task("pass"), false).await;
    assert!(result.passed);
    assert_eq!(verdict(&result), Some(KnownDefectVerdict::ExpectedFailure));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::TaskSkipped { task_id, .. } if task_id == "after"))
    );
}

/// The install failing skips the named task, which is not the defect.
#[tokio::test]
async fn another_task_failing_is_red_when_the_marker_names_a_task() {
    let (result, _, _) = run(&with_task("other-fail"), false).await;
    assert!(!result.passed);
    assert_eq!(verdict(&result), None);
    assert_eq!(result.known_defect, None);
}

#[tokio::test]
async fn the_named_task_and_another_failing_is_red() {
    let scenario = marked(
        "  task: verify\n",
        "  - id: verify
    steps:
      - run: fail
  - id: unrelated
    steps:
      - run: other-fail
",
    );
    let (result, _, _) = run(&scenario, false).await;
    assert!(!result.passed);
    assert_eq!(verdict(&result), None);
}

#[test]
fn the_marker_task_has_to_be_a_task_of_the_case() {
    let error = yaml_serde::from_str::<Scenario>(&format!(
        "known_defect:\n  ref: {REF}\n  reason: fails\n  task: check-schemas\ntasks:\n  - id: verify\n    steps: []"
    ))
    .unwrap_err()
    .to_string();
    assert!(
        error
            .contains("'known_defect.task' names 'check-schemas', which is not a task of the case"),
        "{error}"
    );
}

/// A repository that cannot be reached is the environment's failure, not the defect's.
#[tokio::test]
async fn an_environmental_failure_keeps_its_verdict() {
    let reactor = reactor();
    reactor.set_command_result_for_prefix(
        "helm upgrade",
        1,
        "",
        "Error: looks like \"http://127.0.0.1:9\" is not a valid chart repository or cannot be \
         reached: Get \"http://127.0.0.1:9/index.yaml\": dial tcp 127.0.0.1:9: connect: \
         connection refused",
    );
    let scenario = marked(
        "",
        "  - id: install
    steps:
      - helm:
          release: minio
          chart: minio
          repo: http://127.0.0.1:9
          version: \"5.0.0\"
",
    );
    let (result, _, _) = run_with(&scenario, false, opts(), reactor).await;
    assert!(result.environmental.is_some());
    assert!(!result.passed);
    assert_eq!(result.known_defect, None);
}

/// Under `teardown: must_succeed` a failed teardown fails the combination, and the defect's
/// reference stays without a verdict, so no report says both failed and expected failure.
#[tokio::test]
async fn a_teardown_failure_fails_an_expected_failure_without_a_verdict() {
    let reactor = reactor();
    reactor.fail_namespace_deletion("the API server refused");
    let mut scenario = scenario(None, "fail");
    scenario.teardown = Some(jig_core::config::TeardownPolicy::MustSucceed);
    let mut opts = opts();
    opts.cleanup = CleanupMode::Always;
    let (result, events, _) = run_with(&scenario, false, opts, reactor).await;

    assert!(!result.passed);
    let defect = result.known_defect.as_ref().expect("the reference is kept");
    assert_eq!(defect.verdict, None);
    assert_eq!(defect.reference, REF);

    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    report.plan(0, vec![("use_tls".to_string(), "false".to_string())]);
    for event in &events {
        report.observe(0, event);
    }
    report.finish(0, result.passed, result.elapsed);
    let json =
        serde_json::to_value(RunSummary::from_reports("run", &[report], true, None, None)).unwrap();
    let combination = &json["cases"][0]["combinations"][0];
    assert_eq!(combination["outcome"], "failed");
    assert_eq!(combination["known_defect"]["ref"], REF);
}

#[tokio::test]
async fn an_expected_failure_is_not_dumped() {
    let dir = std::env::temp_dir().join(format!("jig-known-defect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dumping = || {
        let mut opts = opts();
        opts.dump = Some(jig_core::dump::StateDump::new(dir.clone()));
        opts
    };
    let dumped = |events: &[Event]| {
        events
            .iter()
            .any(|e| matches!(e, Event::StateDumpStarted { .. }))
    };

    let (_, events, _) = run_with(&scenario(None, "fail"), false, dumping(), reactor()).await;
    assert!(!dumped(&events));

    // The control: the same failure outside the marker's `if:` is dumped.
    let uncovered = scenario(Some("dimensions.use_tls == \"true\""), "fail");
    let (_, events, _) = run_with(&uncovered, false, dumping(), reactor()).await;
    assert!(dumped(&events));
}

/// A pause would wait for an answer nobody gives, so the run would not end.
#[tokio::test]
async fn an_expected_failure_does_not_pause() {
    let mut opts = opts();
    opts.pause_on_failure = Some(Arc::new(jig_core::pause::PauseGate::default()));
    let (result, events, _) = tokio::time::timeout(
        Duration::from_secs(10),
        run_with(&scenario(None, "fail"), false, opts, reactor()),
    )
    .await
    .expect("an expected failure must not pause");
    assert!(result.passed);
    assert!(!events.iter().any(|e| matches!(e, Event::Paused { .. })));
}

fn verdict(result: &RunResult) -> Option<KnownDefectVerdict> {
    result
        .known_defect
        .as_ref()
        .and_then(|defect| defect.verdict)
}

/// `passed` is what the exit code and fail-fast read, so an expected failure leaves the run green.
#[tokio::test]
async fn a_marked_combination_that_fails_passes_as_an_expected_failure() {
    let (result, events, reactor) = run(&scenario(None, "fail"), false).await;

    assert!(result.passed);
    assert_eq!(verdict(&result), Some(KnownDefectVerdict::ExpectedFailure));
    let defect = result.known_defect.as_ref().unwrap();
    assert_eq!(defect.reference, REF);
    assert_eq!(defect.reason, "TLS is configured and not enforced");
    // Not kept for debugging under `on-success`, since the failure is the known one.
    assert_eq!(reactor.deleted_namespaces().len(), 1);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::ScenarioCompleted {
            passed: true,
            known_defect: Some(KnownDefectOutcome {
                verdict: Some(KnownDefectVerdict::ExpectedFailure),
                ..
            }),
            ..
        }
    )));
}

#[tokio::test]
async fn a_marked_combination_that_passes_fails_as_an_unexpected_pass() {
    let (result, events, _) = run(&scenario(None, "pass"), false).await;

    assert!(!result.passed);
    assert_eq!(verdict(&result), Some(KnownDefectVerdict::UnexpectedPass));
    let completed = events
        .iter()
        .find(|event| matches!(event, Event::ScenarioCompleted { .. }))
        .unwrap();
    let line = jig_core::output::EventFormatter::with_style(Style::plain()).format(completed);
    assert!(line.contains("Scenario PASSED UNEXPECTEDLY ("), "{line}");
    assert!(
        line.ends_with(&format!(
            "s): every task passed, so the defect {REF} may be fixed: remove known_defect"
        )),
        "{line}"
    );
}

#[tokio::test]
async fn the_condition_scopes_the_marker_to_its_combinations() {
    let marked = scenario(Some("dimensions.use_tls == \"true\""), "fail");

    let (covered, _, _) = run(&marked, true).await;
    assert!(covered.passed);
    assert_eq!(verdict(&covered), Some(KnownDefectVerdict::ExpectedFailure));

    let (uncovered, _, _) = run(&marked, false).await;
    assert!(!uncovered.passed);
    assert_eq!(verdict(&uncovered), None);
}

#[tokio::test]
async fn an_unmarked_combination_that_passes_still_passes() {
    let marked = scenario(Some("dimensions.use_tls == \"true\""), "pass");
    let (result, _, _) = run(&marked, false).await;
    assert!(result.passed);
    assert_eq!(verdict(&result), None);
}

#[test]
fn a_known_defect_needs_a_ref_and_a_reason() {
    let parse = |text: &str| {
        yaml_serde::from_str::<Scenario>(text)
            .unwrap_err()
            .to_string()
    };
    let missing = parse("known_defect:\n  reason: fails\ntasks: []");
    assert!(missing.contains("missing field `ref`"), "{missing}");
    let empty = parse("known_defect:\n  ref: ' '\n  reason: fails\ntasks: []");
    assert!(empty.contains("'known_defect.ref' is empty"), "{empty}");
    let no_reason = parse(&format!(
        "known_defect:\n  ref: {REF}\n  reason: ''\ntasks: []"
    ));
    assert!(
        no_reason.contains("'known_defect.reason' is empty"),
        "{no_reason}"
    );
}

/// The report of one combination, as the printer builds it from the events.
fn report(verdict: KnownDefectVerdict) -> RunReport {
    let passed = verdict == KnownDefectVerdict::ExpectedFailure;
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    report.plan(0, vec![("use_tls".to_string(), "true".to_string())]);
    let events = [
        Event::ScenarioStarted {
            name: "smoke".to_string(),
            namespace: "jig-smoke-0000".to_string(),
        },
        Event::TaskStarted {
            task_id: "verify".to_string(),
        },
        if passed {
            Event::TaskFailed {
                task_id: "verify".to_string(),
                error: "connection accepted over plain HTTP".to_string(),
            }
        } else {
            Event::TaskCompleted {
                task_id: "verify".to_string(),
            }
        },
        Event::ScenarioCompleted {
            passed,
            cancelled: false,
            elapsed: Duration::from_secs(3),
            known_defect: Some(KnownDefectOutcome {
                verdict: Some(verdict),
                reference: REF.to_string(),
                reason: "TLS is configured and not enforced".to_string(),
            }),
        },
        Event::CleanupStarted,
        Event::CleanupCompleted {
            elapsed: Duration::from_secs(1),
        },
    ];
    for event in &events {
        report.observe(0, event);
    }
    report.finish(0, passed, Duration::from_secs(3));
    report
}

#[test]
fn the_json_report_names_the_outcome_and_the_defect() {
    let expected = report(KnownDefectVerdict::ExpectedFailure);
    let json = serde_json::to_value(RunSummary::from_reports(
        "run",
        &[expected],
        true,
        None,
        None,
    ))
    .unwrap();
    assert_eq!(json["schema"], 2);
    assert_eq!(json["passed"], true);
    let combination = &json["cases"][0]["combinations"][0];
    assert_eq!(combination["outcome"], "expected_failure");
    assert_eq!(
        combination["known_defect"],
        serde_json::json!({"ref": REF, "reason": "TLS is configured and not enforced"})
    );
    assert_eq!(combination["failed_task"], "verify");
    assert_eq!(combination["namespace_kept"], false);

    let unexpected = report(KnownDefectVerdict::UnexpectedPass);
    let json = serde_json::to_value(RunSummary::from_reports(
        "run",
        &[unexpected],
        true,
        None,
        None,
    ))
    .unwrap();
    assert_eq!(json["passed"], false);
    assert_eq!(
        json["cases"][0]["combinations"][0]["outcome"],
        "unexpected_pass"
    );
}

#[test]
fn junit_skips_an_expected_failure_and_fails_an_unexpected_pass() {
    let junit = jig_core::junit::render(
        "run",
        &[report(KnownDefectVerdict::ExpectedFailure)],
        true,
        None,
        None,
        None,
    );
    assert!(
        junit.contains(&format!(
            "<skipped message=\"expected failure: known defect {REF}\">"
        )),
        "{junit}"
    );
    assert!(!junit.contains("<failure"), "{junit}");

    let junit = jig_core::junit::render(
        "run",
        &[report(KnownDefectVerdict::UnexpectedPass)],
        true,
        None,
        None,
        None,
    );
    assert!(
        junit.contains(&format!(
            "<failure message=\"every task passed, so the defect {REF} may be fixed: remove \
             known_defect\">"
        )),
        "{junit}"
    );
}

fn markdown(reports: &[RunReport]) -> String {
    jig_core::markdown::render(
        reports,
        None,
        &RunContext {
            elapsed: None,
            parallel: 1,
            facts: None,
            operators: None,
            shard: None,
            release: None,
        },
    )
}

#[test]
fn markdown_lists_expected_failures_in_their_own_section() {
    let out = markdown(&[report(KnownDefectVerdict::ExpectedFailure)]);
    assert!(
        out.starts_with("`smoke`: **0/1 passed**, 1 expected failure."),
        "{out}"
    );
    assert!(out.contains("| ⚠️ expected failure |"), "{out}");
    assert!(
        out.contains(&format!(
            "Expected failures, from a known defect the case names:\n\n- `use_tls=true`: \
             `{REF}`, `TLS is configured and not enforced`\n"
        )),
        "{out}"
    );
    assert!(!out.contains("<details>"), "{out}");

    let out = markdown(&[report(KnownDefectVerdict::UnexpectedPass)]);
    assert!(out.contains("| ❌ passed unexpectedly |"), "{out}");
    assert!(
        out.contains(&format!(
            "Every task passed, so the defect `{REF}` may be fixed: remove `known_defect`."
        )),
        "{out}"
    );
    assert!(!out.contains("Expected failures"), "{out}");
}

#[test]
fn the_closing_lines_count_and_list_expected_failures() {
    let reports = [report(KnownDefectVerdict::ExpectedFailure)];
    assert_eq!(
        render_counts(&reports, None),
        "  0 passed, 0 failed, 1 expected failure, 0 skipped of 1 combination (3.0s)\n"
    );
    // Under the live view, which lists only what needs reading.
    let table = render_combinations(&reports, true, Style::plain());
    assert!(table.contains("XFAILED  3.0s  use_tls=true"), "{table}");
    assert!(table.contains(&format!("known defect: {REF}")), "{table}");

    let reports = [report(KnownDefectVerdict::UnexpectedPass)];
    assert_eq!(
        render_counts(&reports, None),
        "  0 passed, 1 failed, 0 skipped of 1 combination (3.0s)\n"
    );
    let failure = reports[0].render(&Style::plain(), true, false);
    assert!(failure.contains("PASSED UNEXPECTEDLY"), "{failure}");
    assert!(
        failure.contains(&format!(
            "every task passed, so the defect {REF} may be fixed: remove known_defect"
        )),
        "{failure}"
    );
}
