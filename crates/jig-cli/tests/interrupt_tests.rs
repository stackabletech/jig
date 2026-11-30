//! What `jig run` says after Ctrl+C, against an API server that holds nothing.

mod support;

use std::{
    io::Read,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use support::fake_cluster::FakeCluster;

struct Interrupted {
    code: Option<i32>,
    stdout: String,
    report: serde_json::Value,
    junit: String,
}

/// Runs the `interrupt` fixture and sends SIGINT once `b-slow` has created its namespace, while
/// its `sleep` runs.
fn interrupt_second_case(name: &str, extra: &[&str]) -> Interrupted {
    let cluster = FakeCluster::start(name);
    let json = cluster.kubeconfig.with_file_name("report.json");
    let junit = cluster.kubeconfig.with_file_name("report.xml");
    let _ = std::fs::remove_file(&json);
    let _ = std::fs::remove_file(&junit);
    let mut child = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "tests/fixtures/interrupt",
            "--cleanup",
            "always",
            "--progress",
            "plain",
            "--report-json",
        ])
        .arg(&json)
        .arg("--report-junit")
        .arg(&junit)
        .args(extra)
        .env("KUBECONFIG", &cluster.kubeconfig)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("jig must be runnable");

    let deadline = Instant::now() + Duration::from_secs(30);
    while !cluster.cases_started().contains(&"b-slow".to_string()) {
        assert!(Instant::now() < deadline, "b-slow never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    let sent = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("kill must be runnable");
    assert!(sent.success());

    let mut stdout = String::new();
    child
        .stdout
        .take()
        .expect("stdout is piped")
        .read_to_string(&mut stdout)
        .expect("stdout must be readable");
    let code = child.wait().expect("jig must exit").code();
    Interrupted {
        code,
        stdout,
        report: std::fs::read_to_string(&json)
            .ok()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default(),
        junit: std::fs::read_to_string(&junit).unwrap_or_default(),
    }
}

fn assert_summary(run: &Interrupted) {
    let Interrupted {
        code,
        stdout,
        report,
        junit,
    } = run;
    assert_eq!(*code, Some(130), "{stdout}");
    assert!(
        stdout.contains("interrupted: jig did not start 1 case"),
        "{stdout}"
    );
    for row in [
        "FAILED   0.0s  a-fail",
        "SKIPPED        b-slow (interrupted)",
        "SKIPPED        c-later (interrupted)",
    ] {
        assert!(stdout.contains(row), "{row}\n{stdout}");
    }
    assert!(
        stdout.contains("0 passed, 1 failed, 2 skipped of 3 combinations"),
        "{stdout}"
    );
    assert!(stdout.contains("results written to"), "{stdout}");
    assert!(stdout.contains("JUnit XML written to"), "{stdout}");

    let later = &report["cases"][2];
    assert_eq!(later["case"], "c-later", "{report}");
    assert_eq!(later["combinations"][0]["outcome"], "skipped", "{report}");
    assert_eq!(later["combinations"][0]["error"], "interrupted", "{report}");
    assert!(
        junit.contains(r#"<testsuite name="c-later""#)
            && junit.contains(r#"<skipped message="interrupted""#),
        "{junit}"
    );
}

#[test]
fn an_interrupted_run_ends_with_its_summary() {
    assert_summary(&interrupt_second_case("interrupt-single", &[]));
}

/// `--all` runs each case through the matrix runner, a separate loop over the cases.
#[test]
fn an_interrupted_matrix_run_ends_with_its_summary() {
    assert_summary(&interrupt_second_case("interrupt-matrix", &["--all"]));
}
