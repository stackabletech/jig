//! `bbq render` is the only check that costs no cluster, so what it accepts is what people trust.
//!
//! It used to run Tera and stop, which meant it printed a manifest bbq itself would reject and
//! exited 0 — silent on exactly the files most likely to be wrong, the ones carrying directives.

use std::process::Command;

fn render(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_bbq"))
        .arg("render")
        .args(args)
        .output()
        .expect("failed to run bbq")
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

    assert!(
        !output.status.success(),
        "render exited 0 on a manifest bbq cannot parse\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("configmap.yaml"),
        "the error must name the file, since a scenario has many: {stderr}"
    );
    assert!(
        stderr.contains("$bbq/regex"),
        "the error must name the directive that failed: {stderr}"
    );
}

#[test]
fn render_still_prints_a_manifest_that_does_parse() {
    // The guard must not cost the command its actual job. This fixture predates the "config lives
    // inside the test directory" convention, hence the explicit --config.
    let output = render(&[
        "--case",
        "smoke",
        "--test-directory",
        "../bbq-core/tests/fixtures/simple/tests",
        "--config",
        "../bbq-core/tests/fixtures/simple/bbq.yaml",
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
