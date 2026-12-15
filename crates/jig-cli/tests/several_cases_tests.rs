//! `jig run` with `--case` given more than once: the named cases, and no other, in one run.

mod support;

use std::{path::PathBuf, process::Command};

use support::fake_cluster::FakeCluster;

const FIXTURE: &str = "tests/fixtures/several-cases";

/// Runs `args` on `directory` against a fresh `FakeCluster`, with a JSON report in `report`.
fn run_against_a_cluster(
    name: &str,
    directory: &str,
    args: &[&str],
) -> (std::process::Output, FakeCluster, PathBuf) {
    let cluster = FakeCluster::start(name);
    let report = cluster.kubeconfig.with_file_name("report.json");
    let _ = std::fs::remove_file(&report);
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            directory,
            "--skip-release",
            "--cleanup",
            "always",
            "--progress",
            "plain",
            "--report-json",
        ])
        .arg(&report)
        .args(args)
        .env("KUBECONFIG", &cluster.kubeconfig)
        .output()
        .expect("jig must be runnable");
    (output, cluster, report)
}

fn read_json(path: &std::path::Path) -> serde_json::Value {
    let json = std::fs::read_to_string(path).expect("the JSON report must be written");
    serde_json::from_str(&json).expect("the JSON report must parse")
}

/// Each case of the report with the dimensions of each of its combinations, in report order.
fn cases_and_dimensions(report: &serde_json::Value) -> Vec<(String, Vec<serde_json::Value>)> {
    report["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .map(|case| {
            (
                case["case"].as_str().expect("case name").to_string(),
                case["combinations"]
                    .as_array()
                    .expect("combinations")
                    .iter()
                    .map(|combination| combination["dimensions"].clone())
                    .collect(),
            )
        })
        .collect()
}

fn run_without_a_cluster(directory: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jig"))
        .arg("run")
        .args([
            "--test-directory",
            directory,
            "--skip-release",
            "--progress",
            "plain",
        ])
        .args(args)
        .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml")
        .output()
        .expect("jig must be runnable")
}

fn assert_refused(output: &std::process::Output, expected: &str) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains(expected), "{stderr}");
    stderr
}

#[test]
fn several_named_cases_run_in_one_run_in_the_suites_order() {
    let cluster = FakeCluster::start("several-cases-one-run");
    let dir = cluster
        .kubeconfig
        .parent()
        .expect("a directory")
        .to_path_buf();
    let json = dir.join("report.json");
    let junit = dir.join("report.xml");
    let markdown = dir.join("report.md");
    for path in [&json, &junit, &markdown] {
        let _ = std::fs::remove_file(path);
    }
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            FIXTURE,
            "--skip-release",
            "--cleanup",
            "always",
            "--case",
            "znode",
            "--case",
            "logging",
            "--progress",
            "plain",
            "--report-json",
        ])
        .arg(&json)
        .arg("--report-junit")
        .arg(&junit)
        .arg("--report-markdown")
        .arg(&markdown)
        .env("KUBECONFIG", &cluster.kubeconfig)
        .output()
        .expect("jig must be runnable");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(0), "{stdout}\n{stderr}");
    assert_eq!(cluster.cases_started(), ["logging", "znode"], "{stdout}");
    assert_eq!(stdout.matches("cluster facts").count(), 1, "{stdout}");
    // Without `--all` each case runs alone, and its first line names it rather than a banner.
    let logging = stdout.find("[logging] Starting");
    let znode = stdout.find("[znode] Starting");
    assert!(
        logging.is_some() && znode.is_some() && logging < znode,
        "{stdout}"
    );

    let report = read_json(&json);
    let cases: Vec<_> = cases_and_dimensions(&report)
        .into_iter()
        .map(|(case, _)| case)
        .collect();
    assert_eq!(cases, ["logging", "znode"], "{report}");
    for path in [&junit, &markdown] {
        let text = std::fs::read_to_string(path).expect("the report must be written");
        assert!(text.contains("logging"), "{text}");
        assert!(text.contains("znode"), "{text}");
        assert!(!text.contains("cluster-operation"), "{text}");
    }
}

#[test]
fn several_named_cases_run_their_default_combination_without_all() {
    let (output, _cluster, report) = run_against_a_cluster(
        "several-cases-default",
        FIXTURE,
        &["--case", "logging", "--case", "cluster-operation"],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");

    let report = read_json(&report);
    let combinations = cases_and_dimensions(&report);
    assert_eq!(combinations.len(), 2, "{report}");
    assert_eq!(combinations[0].0, "cluster-operation", "{report}");
    assert_eq!(combinations[0].1.len(), 1, "{report}");
    assert_eq!(combinations[1].0, "logging", "{report}");
    assert_eq!(
        combinations[1].1,
        [serde_json::json!({"product_version": "1.0.0"})],
        "{report}"
    );
}

#[test]
fn several_named_cases_run_their_matrix_with_all() {
    let (output, cluster, report) = run_against_a_cluster(
        "several-cases-all",
        FIXTURE,
        &["--all", "--case", "logging", "--case", "cluster-operation"],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(
        !cluster.cases_started().contains(&"znode".to_string()),
        "{stdout}"
    );

    let report = read_json(&report);
    let combinations = cases_and_dimensions(&report);
    let names: Vec<_> = combinations.iter().map(|(case, _)| case.as_str()).collect();
    assert_eq!(names, ["cluster-operation", "logging"], "{report}");
    let mut tls: Vec<_> = combinations[0]
        .1
        .iter()
        .map(|dimensions| {
            assert_eq!(dimensions["product_version"], "1.0.0", "{report}");
            dimensions["use_tls"].as_str().expect("use_tls").to_string()
        })
        .collect();
    tls.sort();
    assert_eq!(tls, ["false", "true"], "{report}");
    let mut versions: Vec<_> = combinations[1]
        .1
        .iter()
        .map(|dimensions| {
            dimensions["product_version"]
                .as_str()
                .expect("version")
                .to_string()
        })
        .collect();
    versions.sort();
    assert_eq!(versions, ["1.0.0", "2.0.0", "3.0.0"], "{report}");
}

#[test]
fn every_unknown_case_name_is_refused_in_one_error() {
    let cluster = FakeCluster::start("several-cases-unknown");
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "../../tests/zookeeper",
            "--skip-release",
            "--progress",
            "plain",
            "--case",
            "logging",
            "--case",
            "nope",
            "--case",
            "nada",
        ])
        .env("KUBECONFIG", &cluster.kubeconfig)
        .output()
        .expect("jig must be runnable");

    let stderr = assert_refused(&output, "No cases 'nope', 'nada' in ../../tests/zookeeper.");
    assert_eq!(stderr.matches("Its cases:").count(), 1, "{stderr}");
    assert!(stderr.contains("zk-smoke"), "{stderr}");
    assert_eq!(cluster.requests(), Vec::<String>::new());
}

#[test]
fn a_case_named_twice_is_refused() {
    let cluster = FakeCluster::start("several-cases-twice");
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            FIXTURE,
            "--skip-release",
            "--case",
            "logging",
            "--case",
            "logging",
        ])
        .env("KUBECONFIG", &cluster.kubeconfig)
        .output()
        .expect("jig must be runnable");

    let stderr = assert_refused(&output, "--case 'logging' given more than once");
    assert!(
        !stderr.contains("cannot be used multiple times"),
        "{stderr}"
    );
    assert_eq!(cluster.requests(), Vec::<String>::new());
}

#[test]
fn several_cases_with_a_preset_that_has_cases_are_refused() {
    let refusal = "cannot use --case with a preset that has cases:";
    assert_refused(
        &run_without_a_cluster(
            "../../tests/zookeeper",
            &["--preset", "smoke_latest", "--case", "logging"],
        ),
        refusal,
    );
    assert_refused(
        &run_without_a_cluster(
            "../../tests/zookeeper",
            &[
                "--preset",
                "smoke_latest",
                "--case",
                "logging",
                "--case",
                "znode",
            ],
        ),
        refusal,
    );
}

#[test]
fn a_set_dimension_applies_to_the_named_cases_that_expand_it() {
    let (output, _cluster, report) = run_against_a_cluster(
        "several-cases-set-tls",
        FIXTURE,
        &[
            "--case",
            "cluster-operation",
            "--case",
            "znode",
            "--set",
            "use_tls=true",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let report = read_json(&report);
    let combinations = cases_and_dimensions(&report);
    assert_eq!(combinations.len(), 2, "{report}");
    assert_eq!(combinations[0].0, "cluster-operation", "{report}");
    assert_eq!(combinations[0].1.len(), 1, "{report}");
    assert_eq!(combinations[0].1[0]["use_tls"], "true", "{report}");
    assert_eq!(combinations[1].0, "znode", "{report}");
    assert_eq!(combinations[1].1.len(), 1, "{report}");

    let (output, _cluster, report) = run_against_a_cluster(
        "several-cases-set-version",
        FIXTURE,
        &[
            "--case",
            "logging",
            "--case",
            "cluster-operation",
            "--set",
            "product_version=2.0.0",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let report = read_json(&report);
    let combinations = cases_and_dimensions(&report);
    assert_eq!(combinations.len(), 2, "{report}");
    for (case, dimensions) in &combinations {
        assert_eq!(dimensions.len(), 1, "{case}: {report}");
        assert_eq!(
            dimensions[0]["product_version"], "2.0.0",
            "{case}: {report}"
        );
    }
}

#[test]
fn a_set_value_is_checked_for_several_named_cases() {
    assert_refused(
        &run_without_a_cluster(
            "../../tests/zookeeper",
            &[
                "--case",
                "zk-smoke",
                "--case",
                "znode",
                "--set",
                "use_server_tls=yes",
            ],
        ),
        "'yes' is not a value for bool dimension 'use_server_tls'",
    );
}

#[test]
fn a_set_const_applies_to_the_named_cases_that_declare_it() {
    let stderr = assert_refused(
        &run_without_a_cluster(
            FIXTURE,
            &[
                "--case",
                "logging",
                "--case",
                "cluster-operation",
                "--set",
                "greeting=hi",
            ],
        ),
        "--set greeting=hi selects nothing",
    );
    assert!(stderr.contains("'greeting'"), "{stderr}");

    let (output, cluster, _report) = run_against_a_cluster(
        "several-cases-set-const",
        FIXTURE,
        &[
            "--case",
            "logging",
            "--case",
            "znode",
            "--set",
            "greeting=hi",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}\n{stderr}");
    assert_eq!(cluster.cases_started(), ["logging", "znode"], "{stdout}");
}

#[test]
fn image_and_add_act_on_several_named_cases_as_on_several_cases() {
    let image = "product_version=oci.example.com/p:1";
    assert_refused(
        &run_without_a_cluster(
            FIXTURE,
            &[
                "--case",
                "logging",
                "--case",
                "cluster-operation",
                "--image",
                image,
            ],
        ),
        "would not be used by case 'cluster-operation'",
    );

    let output = run_without_a_cluster(FIXTURE, &["--case", "logging", "--image", image]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(!stderr.contains("would not be used"), "{stderr}");

    assert_refused(
        &run_without_a_cluster(
            FIXTURE,
            &[
                "--case",
                "logging",
                "--case",
                "znode",
                "--add",
                "product_version=4.0.0",
            ],
        ),
        "--add product_version=4.0.0 selects nothing",
    );
}

#[test]
fn one_case_and_several_cases_refuse_alike() {
    let zookeeper = "../../tests/zookeeper";
    let bad_value = "'yes' is not a value for bool dimension 'use_server_tls'";
    assert_refused(
        &run_without_a_cluster(
            zookeeper,
            &["--case", "znode", "--set", "use_server_tls=yes"],
        ),
        bad_value,
    );
    assert_refused(
        &run_without_a_cluster(
            zookeeper,
            &[
                "--case",
                "znode",
                "--case",
                "logging",
                "--set",
                "use_server_tls=yes",
            ],
        ),
        bad_value,
    );

    let unknown = "No case 'nope' in ../../tests/zookeeper. Its cases: cluster-operation, \
                   delete-rolegroup, logging, upgrade, zk-smoke, znode";
    let alone = assert_refused(
        &run_without_a_cluster(zookeeper, &["--case", "nope"]),
        unknown,
    );
    assert_eq!(alone.trim_end(), unknown);
    let with_another = assert_refused(
        &run_without_a_cluster(zookeeper, &["--case", "nope", "--case", "logging"]),
        unknown,
    );
    assert_eq!(with_another.trim_end(), unknown);

    let list = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_jig"))
            .args(["list", "cases", "--test-directory", zookeeper])
            .args(args)
            .output()
            .expect("jig must be runnable")
    };
    let output = list(&["--case", "logging", "--case", "znode"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("cannot be used multiple times"), "{stderr}");
    let output = list(&["--case", "logging"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("logging"), "{stdout}");
}

#[test]
fn several_named_cases_are_refused_in_the_order_one_case_is() {
    let zookeeper = "../../tests/zookeeper";

    let stderr = assert_refused(
        &run_without_a_cluster(
            zookeeper,
            &[
                "--preset",
                "smoke_latest",
                "--case",
                "nope",
                "--case",
                "logging",
            ],
        ),
        "cannot use --case with a preset that has cases:",
    );
    assert!(!stderr.contains("No case"), "{stderr}");

    let stderr = assert_refused(
        &run_without_a_cluster(
            zookeeper,
            &[
                "--case",
                "nope",
                "--case",
                "nada",
                "--set",
                "use_server_tls=yes",
            ],
        ),
        "'yes' is not a value for bool dimension 'use_server_tls'",
    );
    assert!(!stderr.contains("No case"), "{stderr}");

    let stderr = assert_refused(
        &run_without_a_cluster(zookeeper, &["--case", "nope", "--case", "nope"]),
        "'nope'",
    );
    assert_eq!(stderr.trim_end().lines().count(), 1, "{stderr}");

    let stderr = assert_refused(
        &run_without_a_cluster(
            zookeeper,
            &["--case", "nope", "--case", "nada", "--set", "nosuch=1"],
        ),
        "No cases 'nope', 'nada'",
    );
    assert!(!stderr.contains("nosuch"), "{stderr}");
}
