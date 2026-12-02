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

/// A stackablectl that answers that nothing is installed and hangs in the command `hangs_in`
/// names, writing the pid of the hanging process to `pid_file`.
fn hanging_stackablectl(dir: &std::path::Path, pid_file: &std::path::Path, hangs_in: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(dir).expect("the target directory must be writable");
    let script = dir.join("stackablectl");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n  *'{hangs_in}'*) echo $$ > '{}'; exec sleep 600 ;;\n  \
             *'operator installed'*) echo '{{}}' ;;\nesac\n",
            pid_file.display()
        ),
    )
    .expect("the script must be writable");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("the script must be executable");
}

/// Runs the suite-operators fixture with a stackablectl hanging in `hangs_in`, interrupts jig once
/// it does, and asserts jig exits 130 having stopped stackablectl.
fn interrupt_hanging_stackablectl(name: &str, hangs_in: &str, extra: &[&str]) -> FakeCluster {
    let cluster = FakeCluster::start(name);
    let bin = cluster.kubeconfig.with_file_name("bin");
    let pid_file = cluster.kubeconfig.with_file_name("stackablectl.pid");
    let _ = std::fs::remove_file(&pid_file);
    hanging_stackablectl(&bin, &pid_file, hangs_in);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "tests/fixtures/suite-operators",
            "--progress",
            "plain",
        ])
        .args(extra)
        .env("KUBECONFIG", &cluster.kubeconfig)
        .env("PATH", path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("jig must be runnable");

    let deadline = Instant::now() + Duration::from_secs(30);
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|pid| pid.trim().parse::<u32>().ok())
        {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "stackablectl never reached '{hangs_in}'"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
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

    assert_eq!(code, Some(130), "{stdout}");
    assert!(
        stdout.contains("interrupted before the first case"),
        "{stdout}"
    );
    let gone = Instant::now() + Duration::from_secs(5);
    while Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .expect("kill must be runnable")
        .success()
    {
        assert!(Instant::now() < gone, "stackablectl {pid} outlived the run");
        std::thread::sleep(Duration::from_millis(50));
    }
    cluster
}

#[test]
fn an_interrupt_during_the_operator_install_stops_stackablectl_and_releases_the_lease() {
    let cluster = interrupt_hanging_stackablectl("interrupt-install", "operator install ", &[]);
    assert!(
        cluster
            .requests()
            .iter()
            .any(|request| request.starts_with("DELETE ") && request.contains("/leases/jig-run-")),
        "the Lease was not deleted: {:?}",
        cluster.requests()
    );
}

#[test]
fn an_interrupt_while_stackablectl_describes_the_release_stops_it() {
    let cluster = interrupt_hanging_stackablectl(
        "interrupt-describe",
        "release describe",
        &["--release", "26.11"],
    );
    assert!(
        !cluster
            .requests()
            .iter()
            .any(|request| request.contains("/leases")),
        "no Lease is taken before the release is described: {:?}",
        cluster.requests()
    );
}

/// Waits until `seen` holds for the requests `cluster` recorded, for up to 30 seconds.
fn wait_for_request(cluster: &FakeCluster, what: &str, seen: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !cluster.requests().iter().any(|request| seen(request)) {
        assert!(
            Instant::now() < deadline,
            "never saw {what}: {:?}",
            cluster.requests()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_second_interrupt_leaves_a_lease_whose_deletion_hangs() {
    let cluster = FakeCluster::start_hanging(
        "interrupt-hanging-lease",
        Some("DELETE /apis/coordination.k8s.io/v1/namespaces/kube-system/leases/"),
    );
    let bin = cluster.kubeconfig.with_file_name("bin");
    let pid_file = cluster.kubeconfig.with_file_name("stackablectl.pid");
    let _ = std::fs::remove_file(&pid_file);
    hanging_stackablectl(&bin, &pid_file, "operator install ");
    let tmpdir = cluster.kubeconfig.with_file_name("tmp");
    let _ = std::fs::remove_dir_all(&tmpdir);
    std::fs::create_dir_all(&tmpdir).expect("the target directory must be writable");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "tests/fixtures/suite-operators",
            "--progress",
            "plain",
        ])
        .env("KUBECONFIG", &cluster.kubeconfig)
        .env("PATH", path)
        .env("TMPDIR", &tmpdir)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("jig must be runnable");
    let interrupt = || {
        let sent = Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .expect("kill must be runnable");
        assert!(sent.success());
    };

    let deadline = Instant::now() + Duration::from_secs(30);
    while !pid_file.exists() {
        assert!(
            Instant::now() < deadline,
            "stackablectl never started the install"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    interrupt();
    wait_for_request(&cluster, "the Lease being deleted", |request| {
        request.starts_with("DELETE ") && request.contains("/leases/jig-run-")
    });
    interrupt();

    let exited = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("jig must be waitable") {
            break status;
        }
        if Instant::now() > exited {
            let _ = child.kill();
            let _ = child.wait();
            panic!("jig was still waiting for the Lease 10s after the second interrupt");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .expect("stdout is piped")
        .read_to_string(&mut stdout)
        .expect("stdout must be readable");
    assert_eq!(status.code(), Some(130), "{stdout}");
    assert!(
        stdout.contains("leaving the run's Lease to expire"),
        "{stdout}"
    );
    let left: Vec<_> = std::fs::read_dir(&tmpdir)
        .expect("the temporary directory must be readable")
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert!(left.is_empty(), "left behind in TMPDIR: {left:?}");
}
