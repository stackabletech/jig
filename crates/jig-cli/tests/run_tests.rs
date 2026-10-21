//! What `jig run` refuses before it reaches for a cluster.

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
