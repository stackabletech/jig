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

/// Runs `scenario` with `use_tls` set to `use_tls`. `fail` exits 1 and `pass` exits 0.
async fn run(scenario: &Scenario, use_tls: bool) -> (RunResult, Vec<Event>, Arc<MockReactor>) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("fail", 1, "", "connection accepted over plain HTTP");
    reactor.set_command_result("pass", 0, "", "");
    // Otherwise `--cleanup on-success` finds the namespace empty and deletes it after any failure.
    reactor.fail_namespace_contents("cannot list");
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
            &opts(),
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

fn verdict(result: &RunResult) -> Option<KnownDefectVerdict> {
    result.known_defect.as_ref().map(|defect| defect.verdict)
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
                verdict: KnownDefectVerdict::ExpectedFailure,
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
                verdict,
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
