//! What `jig run` decides before it can use a cluster.

use std::process::Command;

fn run_without_a_cluster(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jig"))
        .arg("run")
        .args([
            "--test-directory",
            "../../tests/zookeeper",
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

#[test]
fn a_cluster_that_does_not_answer_exits_3_rather_than_as_a_red_run() {
    let output = run_without_a_cluster(&["--case", "znode"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(3), "stderr: {stderr}");
    assert!(stderr.contains("cannot use the cluster"), "{stderr}");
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
    assert!(stderr.contains("invalid URI"), "{stderr}");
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
            "--case",
            "znode",
        ])
        .env("KUBECONFIG", &kubeconfig)
        .output()
        .expect("jig must be runnable");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(
        stderr.contains("rejected the credential in the kubeconfig"),
        "{stderr}"
    );
}
