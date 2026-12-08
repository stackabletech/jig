//! What `jig run` decides before it can use a cluster.

use std::process::Command;

fn run_without_a_cluster(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jig"))
        .arg("run")
        .args([
            "--test-directory",
            "../../tests/zookeeper",
            "--skip-release",
            "--progress",
            "plain",
        ])
        .args(args)
        .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml")
        .output()
        .expect("jig must be runnable")
}

#[test]
fn an_added_value_the_run_does_not_select_is_refused_without_a_cluster() {
    let output = run_without_a_cluster(&["--case", "znode", "--add", "zookeeper_version=3.9.4"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "stderr: {stderr}");
    assert!(
        stderr.contains("--add zookeeper_version=3.9.4 selects nothing"),
        "{stderr}"
    );
}

#[test]
fn an_image_on_an_expanded_dimension_is_refused_without_a_cluster() {
    let output = run_without_a_cluster(&[
        "--case",
        "delete-rolegroup",
        "--all",
        "--image",
        "zookeeper_version=oci.example.com/zk:1",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "stderr: {stderr}");
    assert!(
        stderr.contains("Run one version with --set zookeeper_version=<version>"),
        "{stderr}"
    );
}

/// `znode` does not expand `use_server_tls`, and a value jig.yaml does not declare is refused all
/// the same, as it is for a case that does.
#[test]
fn a_set_value_is_checked_when_the_case_does_not_use_the_dimension() {
    let output = run_without_a_cluster(&["--case", "znode", "--set", "use_server_tls=yes"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(
        stderr.contains("'yes' is not a value for bool dimension 'use_server_tls'"),
        "{stderr}"
    );
}

/// Every duration flag parses the same way, so the error has to say which one it is about.
#[test]
fn a_duration_without_a_unit_names_its_flag() {
    let output = run_without_a_cluster(&["--case", "znode", "--timeout", "10"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("'--timeout <DURATION>'"), "{stderr}");
}

#[test]
fn a_kubeconfig_that_does_not_exist_is_named_once() {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "../../tests/zookeeper",
            "--skip-release",
            "--case",
            "znode",
        ])
        .env("KUBECONFIG", "tests/fixtures/no-such-kubeconfig.yaml")
        .output()
        .expect("jig must be runnable");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert_eq!(
        stderr.trim_end(),
        "Error: KUBECONFIG names tests/fixtures/no-such-kubeconfig.yaml, which does not exist"
    );
}

/// No combination could ever acquire a slot, so the run would wait forever.
#[test]
fn parallel_zero_is_refused() {
    let output = run_without_a_cluster(&["--case", "znode", "--parallel", "0"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("--parallel"), "{stderr}");
}

#[test]
fn a_cluster_that_does_not_answer_exits_3_rather_than_as_a_red_run() {
    let output = run_without_a_cluster(&["--case", "znode"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(3), "stderr: {stderr}");
    assert!(stderr.contains("cannot use the cluster"), "{stderr}");
}

/// kube-rs logs every failed connection attempt at ERROR, which would print ahead of jig's own
/// message, timestamped and over several seconds of retries.
#[test]
fn a_cluster_that_does_not_answer_is_reported_by_jig_alone() {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "../../tests/zookeeper",
            "--skip-release",
            "--case",
            "znode",
        ])
        .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml")
        .env_remove("RUST_LOG")
        .output()
        .expect("jig must be runnable");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!stdout.contains("kube_client"), "{stdout}");
    assert!(
        stderr.starts_with("Error: cannot use the cluster"),
        "{stderr}"
    );
}

/// The library logs are still there for someone debugging a connection, on stderr, where they
/// cannot mix into output piped to another program.
#[test]
fn rust_log_shows_the_kube_client_log() {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "../../tests/zookeeper",
            "--skip-release",
            "--case",
            "znode",
        ])
        .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml")
        .env("RUST_LOG", "kube_client=error")
        .output()
        .expect("jig must be runnable");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!stdout.contains("kube_client"), "{stdout}");
    assert!(stderr.contains("kube_client"), "{stderr}");
}

/// A CI job that reads the report sees why nothing ran rather than no file.
#[test]
fn a_cluster_that_does_not_answer_at_startup_still_writes_both_reports() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("startup-stop-reports");
    std::fs::create_dir_all(&dir).expect("the target directory must be writable");
    let (json, junit) = (dir.join("report.json"), dir.join("report.xml"));
    let _ = std::fs::remove_file(&json);
    let _ = std::fs::remove_file(&junit);

    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "../../tests/zookeeper",
            "--skip-release",
            "--report-json",
        ])
        .arg(&json)
        .arg("--report-junit")
        .arg(&junit)
        .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml")
        .output()
        .expect("jig must be runnable");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "stderr: {stderr}");

    let report: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&json).expect("the JSON report must be written"),
    )
    .expect("the JSON report must parse");
    assert_eq!(report["passed"], false);
    assert_eq!(report["cases"], serde_json::json!([]));
    assert!(
        report["stopped"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("does not answer")),
        "{report}"
    );
    let not_started = report["stopped"]["cases_not_started"]
        .as_array()
        .expect("cases_not_started is a list");
    assert!(
        not_started.contains(&serde_json::json!("znode")),
        "{report}"
    );

    let xml = std::fs::read_to_string(&junit).expect("the JUnit report must be written");
    assert!(
        xml.contains("<testcase name=\"startup\" classname=\"jig\""),
        "{xml}"
    );
    assert!(xml.contains("<error message=\"run stopped: "), "{xml}");
}

/// 1 is kept for red tests, so a suite that cannot start is not reported as a broken product.
#[test]
fn a_run_that_cannot_start_exits_2() {
    for args in [
        &["--case", "znode", "--set", "not_a_dimension=1"][..],
        &["--case", "no-such-case"],
        &["--case", "znode", "--add", "zookeeper_version=3.9.4"],
    ] {
        let output = run_without_a_cluster(args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(["run", "--test-directory", "tests/fixtures/hyphenated"])
        .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml")
        .output()
        .expect("jig must be runnable");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("dimension 'trino-version'"), "{stderr}");
}

/// The exporter is built per case after the run has started, so a bad endpoint is checked first.
#[test]
fn an_otlp_endpoint_the_exporter_cannot_use_exits_2() {
    let output = run_without_a_cluster(&["--case", "znode", "--otlp", "http://bad host:4318"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("failed to build the OTLP span exporter"),
        "{stderr}"
    );
    assert!(stderr.contains("bad host:4318"), "{stderr}");
}

/// A rejected credential fails a retry the same way, so it is a refusal rather than the
/// environment's stop.
#[test]
fn a_rejected_credential_at_startup_exits_2() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local port must be free");
    let address = listener.local_addr().expect("bound");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut request = [0; 8192];
            let _ = std::io::Read::read(&mut stream, &mut request);
            let body = r#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"Unauthorized","reason":"Unauthorized","code":401}"#;
            let response = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
        }
    });
    let kubeconfig = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("rejecting-kubeconfig-{}.yaml", address.port()));
    let report = kubeconfig.with_extension("json");
    std::fs::write(
        &kubeconfig,
        std::fs::read_to_string("tests/fixtures/unreachable-kubeconfig.yaml")
            .expect("the fixture must be readable")
            .replace("https://127.0.0.1:1", &format!("http://{address}")),
    )
    .expect("the target directory must be writable");

    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "../../tests/zookeeper",
            "--skip-release",
            "--case",
            "znode",
            "--report-json",
        ])
        .arg(&report)
        .env("KUBECONFIG", &kubeconfig)
        .output()
        .expect("jig must be runnable");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(
        stderr.contains("rejected the credential in the kubeconfig"),
        "{stderr}"
    );
    assert!(!report.exists(), "a refusal writes no report");
}

/// CI points both reports into a directory nothing else creates before the run ends.
#[test]
fn a_report_path_whose_directory_does_not_exist_yet_is_written() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("missing-report-parent");
    let _ = std::fs::remove_dir_all(&dir);
    let (json, junit) = (dir.join("json/report.json"), dir.join("junit/report.xml"));

    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "../../tests/zookeeper",
            "--skip-release",
            "--case",
            "znode",
            "--report-json",
        ])
        .arg(&json)
        .arg("--report-junit")
        .arg(&junit)
        .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml")
        .output()
        .expect("jig must be runnable");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(3), "stderr: {stderr}");
    assert!(json.is_file(), "stderr: {stderr}");
    assert!(junit.is_file(), "stderr: {stderr}");
}

/// Answers the startup checks, keeps no Leases and refuses to create a namespace, so every
/// combination ends in an error without a real cluster. Returns a kubeconfig that points at it.
fn cluster_refusing_namespaces(name: &str) -> std::path::PathBuf {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local port must be free");
    let address = listener.local_addr().expect("bound");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut request = [0; 8192];
            let read = std::io::Read::read(&mut stream, &mut request).unwrap_or_default();
            let request = String::from_utf8_lossy(&request[..read]);
            let method = request.split_whitespace().next().unwrap_or_default();
            let path = request.split_whitespace().nth(1).unwrap_or_default();
            let path = path.split('?').next().unwrap_or_default();
            let leases = "/apis/coordination.k8s.io/v1/namespaces/kube-system/leases";
            let (status, body) = match (method, path) {
                (_, "/apis/coordination.k8s.io/v1") => (
                    "200 OK",
                    r#"{"kind":"APIResourceList","groupVersion":"coordination.k8s.io/v1","resources":[{"name":"leases","singularName":"lease","namespaced":true,"kind":"Lease","verbs":["create","delete","get","list","patch"]}]}"#,
                ),
                ("GET", path) if path == leases => (
                    "200 OK",
                    r#"{"kind":"LeaseList","apiVersion":"coordination.k8s.io/v1","metadata":{},"items":[]}"#,
                ),
                ("PATCH" | "DELETE", path) if path.starts_with(leases) => (
                    "200 OK",
                    r#"{"kind":"Lease","apiVersion":"coordination.k8s.io/v1","metadata":{"name":"lease","namespace":"kube-system"}}"#,
                ),
                (_, "/version") => (
                    "200 OK",
                    r#"{"major":"1","minor":"35","gitVersion":"v1.35.0"}"#,
                ),
                (_, "/api") => ("200 OK", r#"{"kind":"APIVersions","versions":["v1"]}"#),
                (_, "/apis") => (
                    "200 OK",
                    r#"{"kind":"APIGroupList","apiVersion":"v1","groups":[{"name":"coordination.k8s.io","versions":[{"groupVersion":"coordination.k8s.io/v1","version":"v1"}],"preferredVersion":{"groupVersion":"coordination.k8s.io/v1","version":"v1"}}]}"#,
                ),
                _ => (
                    "500 Internal Server Error",
                    r#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"refused","reason":"InternalError","code":500}"#,
                ),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
        }
    });
    let kubeconfig = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}-kubeconfig-{}.yaml", address.port()));
    std::fs::write(
        &kubeconfig,
        std::fs::read_to_string("tests/fixtures/unreachable-kubeconfig.yaml")
            .expect("the fixture must be readable")
            .replace("https://127.0.0.1:1", &format!("http://{address}")),
    )
    .expect("the target directory must be writable");
    kubeconfig
}

/// Without the live block, which is every CI log, nothing else names the case a line belongs to.
#[test]
fn output_into_a_pipe_names_each_case() {
    let kubeconfig = cluster_refusing_namespaces("two-cases");

    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "tests/fixtures/two-cases",
            "--all",
        ])
        .env("KUBECONFIG", &kubeconfig)
        .output()
        .expect("jig must be runnable");
    let stdout = String::from_utf8_lossy(&output.stdout);

    let first = stdout.find("=== first ===");
    let second = stdout.find("=== second ===");
    assert!(
        first.is_some() && second.is_some() && first < second,
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Without a directory there is nowhere to write, and a passing run would silently save nothing.
#[test]
fn dump_on_without_a_dump_dir_is_refused() {
    let output = run_without_a_cluster(&["--case", "znode", "--dump-on", "always"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("--dump-dir <PATH>"), "{stderr}");
}

/// Every attempt is a whole combination on the cluster, so a mistyped count is refused before
/// hundreds of thousands of them are planned.
#[test]
fn a_repeat_count_out_of_range_is_refused() {
    for count in ["0", "101"] {
        let output = run_without_a_cluster(&["--case", "znode", "--repeat", count]);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_eq!(output.status.code(), Some(2), "--repeat {count}: {stderr}");
        assert!(stderr.contains("--repeat"), "{stderr}");
    }
}

/// An exclusive case's combinations share the operators it changes, so they cannot run at once.
#[test]
fn parallel_is_refused_for_an_exclusive_case_without_a_cluster() {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args([
            "run",
            "--test-directory",
            "tests/fixtures/exclusive",
            "--all",
            "--parallel",
            "2",
        ])
        .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml")
        .output()
        .expect("jig must be runnable");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("--parallel 2 cannot run case stops-operators because it is exclusive"),
        "{stderr}"
    );
}

#[test]
fn a_shard_out_of_range_is_refused() {
    for shard in ["0/2", "3/2", "1/0", "2", "a/b", "1/2/3"] {
        let output = run_without_a_cluster(&["--case", "znode", "--shard", shard]);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_eq!(output.status.code(), Some(2), "--shard {shard}: {stderr}");
        assert!(stderr.contains("--shard"), "{stderr}");
    }
}

/// Every shard refuses alike, also one the exclusive case's combinations do not fall to, so moving
/// combinations between shards cannot turn the refusal on or off.
#[test]
fn parallel_is_refused_for_an_exclusive_case_in_every_shard() {
    for shard in ["1/2", "2/2", "3/3"] {
        let output = Command::new(env!("CARGO_BIN_EXE_jig"))
            .args([
                "run",
                "--test-directory",
                "tests/fixtures/exclusive",
                "--all",
                "--parallel",
                "2",
                "--shard",
                shard,
            ])
            .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml")
            .output()
            .expect("jig must be runnable");
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_eq!(output.status.code(), Some(2), "--shard {shard}: {stderr}");
        assert!(
            stderr.contains("--parallel 2 cannot run case stops-operators because it is exclusive"),
            "--shard {shard}: {stderr}"
        );
    }
}

/// Without a terminal nothing could press Enter, and a CI job would hang until its own timeout.
#[test]
fn pause_on_failure_without_a_terminal_is_refused() {
    let output = run_without_a_cluster(&["--case", "znode", "--pause-on-failure"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("--pause-on-failure waits for Enter, and stdin is not a terminal"),
        "{stderr}"
    );
}

/// jig.yaml of `tests/zookeeper` lists its operators, so a run of it installs them unless told not
/// to.
fn run_installing(args: &[&str], path: Option<&std::path::Path>) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_jig"));
    command
        .args([
            "run",
            "--test-directory",
            "../../tests/zookeeper",
            "--case",
            "znode",
        ])
        .args(args)
        .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml");
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command.output().expect("jig must be runnable")
}

#[test]
fn an_operator_flag_naming_an_operator_jig_yaml_does_not_list_is_refused_without_a_cluster() {
    let unknown = run_installing(&["--operator", "kafka=0.0.0-pr1"], None);
    let skipped = run_installing(&["--skip-operator", "kafka"], None);
    let both = run_installing(
        &["--skip-release", "--operator", "zookeeper=0.0.0-pr1"],
        None,
    );

    let stderr = String::from_utf8_lossy(&unknown.stderr);
    assert_eq!(unknown.status.code(), Some(2), "stderr: {stderr}");
    assert!(
        stderr.contains(
            "--operator kafka=0.0.0-pr1 names an operator jig.yaml's 'operators:' does not list. \
             It lists commons, listener, secret, zookeeper"
        ),
        "{stderr}"
    );
    let stderr = String::from_utf8_lossy(&skipped.stderr);
    assert_eq!(skipped.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("--skip-operator kafka names"), "{stderr}");
    let stderr = String::from_utf8_lossy(&both.stderr);
    assert_eq!(both.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("cannot be used with"), "{stderr}");
}

#[test]
fn a_run_installing_operators_without_stackablectl_is_refused_unless_it_skips_the_install() {
    let empty = std::env::temp_dir().join(format!(
        "jig-path-without-stackablectl-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&empty).unwrap();

    let installing = run_installing(&[], Some(&empty));
    let skipping = run_installing(&["--skip-release"], Some(&empty));

    let stderr = String::from_utf8_lossy(&installing.stderr);
    assert_eq!(installing.status.code(), Some(2), "stderr: {stderr}");
    assert!(
        stderr.contains("stackablectl is not an executable file on PATH"),
        "{stderr}"
    );
    let stderr = String::from_utf8_lossy(&skipping.stderr);
    assert_eq!(
        skipping.status.code(),
        Some(3),
        "it reaches the cluster: {stderr}"
    );
    std::fs::remove_dir_all(&empty).unwrap();
}
