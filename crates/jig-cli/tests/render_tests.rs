//! `jig render` is the only check that costs no cluster, so what it accepts is what people trust.
//!
//! Rendering alone is not enough: a manifest that templates cleanly can still be one jig rejects,
//! and exiting 0 on it would be silent about exactly the files most likely to be wrong — the ones
//! carrying directives. So render parses every document it renders.

use std::process::Command;

fn render(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jig"))
        .arg("render")
        .args(args)
        .output()
        .expect("jig must be runnable")
}

#[test]
fn render_rejects_a_manifest_that_does_not_parse() {
    let output = render(&[
        "--case",
        "broken-pattern",
        "--test-directory",
        "tests/fixtures/unparseable",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(
        output.status.code(),
        Some(1),
        "a manifest jig cannot parse is render's answer, not a refusal to start\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("configmap.yaml"),
        "the error must name the file, since a scenario has many: {stderr}"
    );
    assert!(
        stderr.contains("$jig/regex"),
        "the error must name the directive that failed: {stderr}"
    );
}

#[test]
fn render_still_prints_a_manifest_that_does_parse() {
    // The guard must not cost the command its actual job. This fixture keeps its config outside
    // the test directory, which is why --config is passed explicitly.
    let output = render(&[
        "--case",
        "smoke",
        "--test-directory",
        "../jig-core/tests/fixtures/simple/tests",
        "--config",
        "../jig-core/tests/fixtures/simple/jig.yaml",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        output.status.success(),
        "render failed on a valid case: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("kind: ZookeeperCluster"),
        "rendered output should still be printed: {stdout}"
    );
}

#[test]
fn render_refuses_an_added_value_it_does_not_select() {
    let output = render(&[
        "--case",
        "znode",
        "--test-directory",
        "../../tests/zookeeper",
        "--add",
        "zookeeper_version=3.9.4",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "stderr: {stderr}");
    assert!(
        stderr.contains("each case here resolves to one combination"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("--all"),
        "render takes no --all, so the reason cannot name it: {stderr}"
    );
}

#[test]
fn an_unset_environment_variable_names_the_file() {
    let output = render(&[
        "--case",
        "needs-env",
        "--test-directory",
        "tests/fixtures/unset-env",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "stderr: {stderr}");
    assert!(stderr.contains("in configmap.yaml"), "{stderr}");
    assert!(
        stderr.contains("environment variable `JIG_RENDER_FIXTURE_NEVER_SET` is not set"),
        "{stderr}"
    );
}

#[test]
fn render_says_what_a_rejected_step_expects() {
    let output = render(&[
        "--case",
        "refuse",
        "--test-directory",
        "tests/fixtures/rejected",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("# rejected: \"topics starting with __ are internal to Kafka\""),
        "{stdout}"
    );
    assert!(
        stdout.contains("# rejected: a line matching '.*topicName is immutable.*'"),
        "{stdout}"
    );
    assert!(
        stdout.contains("./as_user.sh alice -ls /bob\n# rejected: \"OPA denied the request\""),
        "{stdout}"
    );
}

#[test]
fn render_refuses_a_rejected_file_of_two_documents() {
    let output = render(&[
        "--case",
        "rejected-file",
        "--test-directory",
        "tests/fixtures/lintable",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("two-topics.yaml has 2 documents, and 'rejected' takes exactly one"),
        "{stderr}"
    );
}
