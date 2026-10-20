//! Output to a reader that has gone away, as with `jig run | head` or a pager that was quit.

use std::process::{Command, Stdio};

/// Runs jig with its stdout and stderr pipes closed before it can write anything.
fn run_with_closed_output(args: &[&str]) -> (Option<i32>, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the jig binary must be built for integration tests");
    drop(child.stdout.take());

    // stderr stays readable so a panic message can be seen, but it is a different pipe from the
    // one that was closed.
    let output = child
        .wait_with_output()
        .expect("waiting on jig must not fail");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

#[test]
fn a_closed_stdout_does_not_panic() {
    for args in [
        &[
            "list",
            "cases",
            "--test-directory",
            "../../examples/failing/tests",
        ][..],
        &["lint", "--test-directory", "../../tests/zookeeper"][..],
    ] {
        let (code, stderr) = run_with_closed_output(args);
        assert!(
            !stderr.contains("panicked"),
            "jig {args:?} panicked on a closed stdout: {stderr}"
        );
        assert_eq!(code, Some(0), "jig {args:?} exited {code:?}: {stderr}");
    }
}
