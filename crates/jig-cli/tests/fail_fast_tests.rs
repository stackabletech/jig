//! `--fail-fast` across the cases of a run, against an API server that holds nothing.

mod support;

use std::process::Command;

use support::fake_cluster::FakeCluster;

fn run_failing_cases(
    name: &str,
    extra: &[&str],
) -> (std::process::Output, FakeCluster, serde_json::Value) {
    let cluster = FakeCluster::start(name);
    let report = cluster.kubeconfig.with_file_name("report.json");
    let _ = std::fs::remove_file(&report);
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "tests/fixtures/fail-fast",
            "--fail-fast",
            "--cleanup",
            "always",
            "--progress",
            "plain",
            "--report-json",
        ])
        .arg(&report)
        .args(extra)
        .env("KUBECONFIG", &cluster.kubeconfig)
        .output()
        .expect("jig must be runnable");
    let report = std::fs::read_to_string(&report)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    (output, cluster, report)
}

fn assert_second_case_skipped(
    output: &std::process::Output,
    cluster: &FakeCluster,
    report: &serde_json::Value,
) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}\n{stderr}");
    assert_eq!(cluster.cases_started(), ["a-fail"], "{stdout}");
    assert!(
        stdout.contains("0 passed, 1 failed, 1 skipped of 2 combinations"),
        "{stdout}"
    );
    let second = &report["cases"][1];
    assert_eq!(second["case"], "b-fail", "{report}");
    assert_eq!(second["combinations"][0]["outcome"], "skipped", "{report}");
    assert_eq!(second["combinations"][0]["error"], "fail-fast", "{report}");
}

#[test]
fn a_failed_case_stops_the_cases_after_it() {
    let (output, cluster, report) = run_failing_cases("fail-fast-single", &[]);
    assert_second_case_skipped(&output, &cluster, &report);
}

/// `--all` runs each case through the matrix runner, a separate loop over the cases.
#[test]
fn a_failed_case_stops_the_cases_after_it_in_a_matrix_run() {
    let (output, cluster, report) = run_failing_cases("fail-fast-matrix", &["--all"]);
    assert_second_case_skipped(&output, &cluster, &report);
}

/// Named cases run in the suite's order, so the first named is not the first to run.
#[test]
fn fail_fast_skips_the_named_cases_after_the_failed_one() {
    let (output, cluster, report) =
        run_failing_cases("fail-fast-named", &["--case", "b-fail", "--case", "a-fail"]);
    assert_second_case_skipped(&output, &cluster, &report);
}
