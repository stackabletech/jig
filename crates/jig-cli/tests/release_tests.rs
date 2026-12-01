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
