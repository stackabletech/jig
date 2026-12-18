//! `--release` as `{{ release }}`, for a suite whose `jig.yaml` lists no `operators:`.

mod support;

use std::process::Command;

use support::fake_cluster::FakeCluster;

/// A stackablectl that describes every release as one without operators.
fn describing_stackablectl(dir: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(dir).expect("the target directory must be writable");
    let script = dir.join("stackablectl");
    std::fs::write(
        &script,
        "#!/bin/sh\ncase \"$*\" in\n  *'release describe'*) echo '{\"products\":{}}' ;;\n  \
         *) exit 1 ;;\nesac\n",
    )
    .expect("the script must be writable");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("the script must be executable");
}

fn run(name: &str, want: &str, extra: &[&str]) -> (std::process::Output, serde_json::Value) {
    let cluster = FakeCluster::start(name);
    let bin = cluster.kubeconfig.with_file_name("bin");
    describing_stackablectl(&bin);
    let report = cluster.kubeconfig.with_file_name("report.json");
    let _ = std::fs::remove_file(&report);
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "tests/fixtures/release-template",
            "--cleanup",
            "always",
            "--progress",
            "plain",
            "--report-json",
        ])
        .arg(&report)
        .args(extra)
        .env("KUBECONFIG", &cluster.kubeconfig)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("WANT_RELEASE", want)
        .output()
        .expect("jig must be runnable");
    let report = std::fs::read_to_string(&report)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    (output, report)
}

#[test]
fn a_template_reads_the_release_the_flag_names() {
    let (output, _) = run("release-flag", "26.11", &["--release", "26.11"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(!stdout.contains("jig.yaml's operators"), "{stdout}");
}

#[test]
fn without_the_flag_a_template_gets_its_default() {
    let (output, _) = run("release-default", "dev", &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}\n{stderr}");
}

#[test]
fn the_command_reproducing_a_failure_names_the_release() {
    let (output, report) = run("release-reproduce", "26.7", &["--release", "26.11"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    let reproduce = report["cases"][0]["combinations"][0]["reproduce"]
        .as_str()
        .unwrap_or_default();
    assert!(
        reproduce.ends_with("--release 26.11"),
        "{reproduce}\n{report}"
    );
}

/// `jig run --release 26.11` on the suite-operators fixture, whose stackablectl describes every
/// release with `describe_output`, and the JUnit report it wrote.
fn run_describing(name: &str, describe_output: &str) -> (std::process::Output, Option<String>) {
    use std::os::unix::fs::PermissionsExt;

    let cluster = FakeCluster::start(name);
    let bin = cluster.kubeconfig.with_file_name("bin");
    std::fs::create_dir_all(&bin).expect("the target directory must be writable");
    let script = bin.join("stackablectl");
    std::fs::write(
        &script,
        "#!/bin/sh\ncase \"$*\" in\n  *'release describe'*) printf '%s' \"$DESCRIBE_OUTPUT\" ;;\n  \
         *) exit 1 ;;\nesac\n",
    )
    .expect("the script must be writable");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("the script must be executable");
    let junit = cluster.kubeconfig.with_file_name("out.xml");
    let _ = std::fs::remove_file(&junit);
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "tests/fixtures/suite-operators",
            "--cleanup",
            "always",
            "--progress",
            "plain",
            "--release",
            "26.11",
            "--report-junit",
        ])
        .arg(&junit)
        .env("KUBECONFIG", &cluster.kubeconfig)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("DESCRIBE_OUTPUT", describe_output)
        .output()
        .expect("jig must be runnable");
    (output, std::fs::read_to_string(&junit).ok())
}

#[test]
fn a_release_description_jig_cannot_read_stops_the_run_with_exit_3_and_writes_the_reports() {
    let describe = "stackablectl release describe '26.11' -o json --no-cache";
    let notice = "The current stackablectl version (1.5.2) is out-of-date.";

    let (unreadable, junit) = run_describing(
        "release-unreadable",
        &format!(
            "{notice}\n{{\"products\":{{\"zookeeper\":{{\"operatorVersion\":\"26.11.0\"}}}}}}"
        ),
    );
    let stderr = String::from_utf8_lossy(&unreadable.stderr);
    assert_eq!(unreadable.status.code(), Some(3), "{stderr}");
    let stopped = stderr
        .split_once("run stopped:")
        .map_or("", |(_, stopped)| stopped);
    assert!(
        stopped.contains(describe) && stopped.contains(notice),
        "{stderr}"
    );
    let junit = junit.expect("the JUnit report must be written");
    assert!(junit.contains("run stopped: "), "{junit}");

    let (changed, _) = run_describing("release-changed-format", r#"{"release":"26.11"}"#);
    let stderr = String::from_utf8_lossy(&changed.stderr);
    assert_eq!(changed.status.code(), Some(3), "{stderr}");

    let (missing, _) = run_describing(
        "release-missing-operator",
        r#"{"products":{"kafka":{"operatorVersion":"26.11.0"}}}"#,
    );
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert_eq!(missing.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("release 26.11 has no operator 'zookeeper'"),
        "{stderr}"
    );
}
