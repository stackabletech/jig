//! The kubeconfig context a run uses, pinned at startup for the API client and every command.

mod support;

use std::{path::PathBuf, process::Command};

use support::fake_cluster::FakeCluster;

/// The fake cluster's kubeconfig with a second context, `elsewhere`, whose server nothing listens
/// on, and `current` as the current context.
fn kubeconfig_with_two_contexts(cluster: &FakeCluster, current: &str) -> PathBuf {
    let original = std::fs::read_to_string(&cluster.kubeconfig).expect("the kubeconfig exists");
    let two = original
        .replace(
            "clusters: [",
            "clusters: [{name: nowhere, cluster: {server: \"http://127.0.0.1:9\"}}, ",
        )
        .replace(
            "contexts: [",
            "contexts: [{name: elsewhere, context: {cluster: nowhere, user: fake}}, ",
        )
        .replace(
            "current-context: fake\n",
            &format!("current-context: {current}\n"),
        );
    let path = cluster.kubeconfig.with_file_name("two-contexts.yaml");
    std::fs::write(&path, two).expect("the kubeconfig must be writable");
    path
}

fn jig(kubeconfig: &PathBuf, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_jig"));
    command
        .args(["run", "--cleanup", "always", "--progress", "plain"])
        .args(args)
        .env("KUBECONFIG", kubeconfig);
    command
}

#[test]
fn a_command_keeps_the_context_the_run_started_with() {
    let cluster = FakeCluster::start("context-switch");
    let kubeconfig = kubeconfig_with_two_contexts(&cluster, "fake");
    let pinned_path_file = cluster.kubeconfig.with_file_name("pinned-path");
    let _ = std::fs::remove_file(&pinned_path_file);

    let output = jig(
        &kubeconfig,
        &["--test-directory", "tests/fixtures/pinned-kubeconfig"],
    )
    .env("USERS_KUBECONFIG", &kubeconfig)
    .env("PINNED_PATH_FILE", &pinned_path_file)
    .output()
    .expect("jig must be runnable");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(
        std::fs::read_to_string(&kubeconfig)
            .unwrap()
            .contains("current-context: elsewhere"),
        "the case must have switched the context it was started with"
    );
    let pinned = std::fs::read_to_string(&pinned_path_file).expect("the check wrote the path");
    assert!(
        !std::path::Path::new(pinned.trim()).exists(),
        "the pinned kubeconfig {} must be removed when jig exits",
        pinned.trim()
    );
}

#[test]
fn context_picks_a_context_other_than_the_current_one() {
    let cluster = FakeCluster::start("context-flag");
    let kubeconfig = kubeconfig_with_two_contexts(&cluster, "elsewhere");

    let output = jig(
        &kubeconfig,
        &[
            "--test-directory",
            "tests/fixtures/two-cases",
            "--case",
            "first",
            "--context",
            "fake",
        ],
    )
    .output()
    .expect("jig must be runnable");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("fake (http://127.0.0.1:"), "{stdout}");
}

#[test]
fn a_context_the_kubeconfig_does_not_have_is_refused_naming_those_it_has() {
    let cluster = FakeCluster::start("context-unknown");
    let kubeconfig = kubeconfig_with_two_contexts(&cluster, "fake");

    let output = jig(
        &kubeconfig,
        &[
            "--test-directory",
            "tests/fixtures/two-cases",
            "--context",
            "nope",
        ],
    )
    .output()
    .expect("jig must be runnable");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("the kubeconfig has no context 'nope'; it has elsewhere, fake"),
        "{stderr}"
    );
    assert!(cluster.requests().is_empty(), "{:?}", cluster.requests());
}
