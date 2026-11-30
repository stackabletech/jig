//! A real command and its deadline: what it wrote is kept, nothing it started survives the
//! deadline, and a command that exited is not mistaken for one that did not.

use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

use jig_core::{
    kube_reactor::KubeReactor,
    reactor::{CommandCutOff, Reactor, Stdin, TERM_GRACE},
};

fn group_alive(pgid: &str) -> bool {
    Command::new("kill")
        .args(["-0", "--", &format!("-{pgid}")])
        .stderr(std::process::Stdio::null())
        .status()
        .expect("kill must be on PATH")
        .success()
}

#[tokio::test]
async fn a_command_the_deadline_ends_keeps_its_output_and_leaves_nothing_running() {
    // Never contacted: running a command does not go through the client.
    let config = kube::Config::new(
        "http://127.0.0.1:1"
            .parse()
            .expect("the fixture must be valid"),
    );
    let reactor = KubeReactor::from_config(config).expect("an offline client must be buildable");

    let started = Instant::now();
    let error = reactor
        .run_command(
            "echo $$; echo 'no answer yet' >&2; sleep 600",
            Path::new("."),
            Stdin::Closed,
            Some(Instant::now() + Duration::from_secs(1)),
        )
        .await
        .expect_err("a command still running at the deadline must fail");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the deadline must end the command, not wait for it: {:?}",
        started.elapsed()
    );

    let cut_off = error
        .downcast_ref::<CommandCutOff>()
        .expect("the error must say the deadline ended the command");
    assert!(cut_off.ran_for >= Duration::from_secs(1), "{cut_off:?}");
    assert_eq!(cut_off.stderr, "no answer yet\n");

    // The shell is the group leader, so the pid it printed names the group the `sleep` is in.
    let pgid = cut_off.stdout.trim();
    assert!(
        !pgid.is_empty(),
        "the output before the deadline must be kept"
    );
    let limit = Instant::now() + Duration::from_secs(5);
    while group_alive(pgid) {
        assert!(
            Instant::now() < limit,
            "the command's process group outlived the deadline"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The background `sleep` holds both pipes open, so reading to EOF would wait for it.
#[tokio::test]
async fn a_command_that_exits_leaving_a_background_process_reports_its_exit() {
    let config = kube::Config::new(
        "http://127.0.0.1:1"
            .parse()
            .expect("the fixture must be valid"),
    );
    let reactor = KubeReactor::from_config(config).expect("an offline client must be buildable");

    let started = Instant::now();
    let output = reactor
        .run_command(
            "sleep 30 & echo $!; echo done",
            Path::new("."),
            Stdin::Closed,
            Some(Instant::now() + Duration::from_secs(10)),
        )
        .await
        .expect("a command that exited must not be reported as ended by the deadline");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(output.exit_code, 0);

    let mut lines = output.stdout.lines();
    let background = lines.next().expect("the background pid must be printed");
    assert_eq!(lines.next(), Some("done"));
    // A finished command's group is left alone, so what it put in the background keeps running.
    let alive = Command::new("kill")
        .args(["-0", background])
        .status()
        .expect("kill must be on PATH")
        .success();
    let _ = Command::new("kill").arg(background).status();
    assert!(alive, "the background process must outlive the command");
}

/// A command that waits for end of file on a held-open stdin runs until the deadline ends it.
#[tokio::test]
async fn a_held_open_stdin_sees_no_end_of_file_while_the_command_runs() {
    let config = kube::Config::new(
        "http://127.0.0.1:1"
            .parse()
            .expect("the fixture must be valid"),
    );
    let reactor = KubeReactor::from_config(config).expect("an offline client must be buildable");

    let error = reactor
        .run_command(
            "read -r _ || echo 'end of file'",
            Path::new("."),
            Stdin::HeldOpen,
            Some(Instant::now() + Duration::from_secs(1)),
        )
        .await
        .expect_err("the read must still be waiting at the deadline");
    let cut_off = error
        .downcast_ref::<CommandCutOff>()
        .expect("the error must say the deadline ended the command");
    assert_eq!(cut_off.stdout, "");
}

/// The deadline sends SIGTERM and waits, so a script restoring something in an EXIT trap gets to.
#[tokio::test]
async fn a_command_the_deadline_ends_runs_its_exit_trap() {
    let config = kube::Config::new(
        "http://127.0.0.1:1"
            .parse()
            .expect("the fixture must be valid"),
    );
    let reactor = KubeReactor::from_config(config).expect("an offline client must be buildable");

    let error = reactor
        .run_command(
            "trap 'sleep 1; echo restored' EXIT; sleep 60",
            Path::new("."),
            Stdin::Closed,
            Some(Instant::now() + Duration::from_secs(1)),
        )
        .await
        .expect_err("a command still running at the deadline must fail");

    let cut_off = error
        .downcast_ref::<CommandCutOff>()
        .expect("the error must say the deadline ended the command");
    assert_eq!(cut_off.stdout, "restored\n", "the EXIT trap must have run");
    assert!(!cut_off.killed, "{cut_off:?}");
    assert!(cut_off.ran_for < Duration::from_secs(2), "{cut_off:?}");
}

/// A command that ignores SIGTERM is killed once the grace has passed, with everything it started.
#[tokio::test]
async fn a_command_that_ignores_sigterm_is_killed_after_the_grace() {
    let config = kube::Config::new(
        "http://127.0.0.1:1"
            .parse()
            .expect("the fixture must be valid"),
    );
    let reactor = KubeReactor::from_config(config).expect("an offline client must be buildable");

    let started = Instant::now();
    let error = reactor
        .run_command(
            "trap '' TERM; echo $$; sleep 600",
            Path::new("."),
            Stdin::Closed,
            Some(Instant::now() + Duration::from_secs(1)),
        )
        .await
        .expect_err("a command still running at the deadline must fail");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(1) + TERM_GRACE
            && elapsed < Duration::from_secs(3) + TERM_GRACE,
        "the kill must follow the grace: {elapsed:?}"
    );

    let cut_off = error
        .downcast_ref::<CommandCutOff>()
        .expect("the error must say the deadline ended the command");
    assert!(cut_off.killed, "{cut_off:?}");
    assert!(cut_off.to_string().contains("ignored SIGTERM"), "{cut_off}");
    let pgid = cut_off.stdout.trim();
    let limit = Instant::now() + Duration::from_secs(2);
    while group_alive(pgid) {
        assert!(
            Instant::now() < limit,
            "the command's process group outlived the kill"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A process the SIGTERM did not end stands in for the child a SIGTERM misses while bash forks
/// it. The shell exits at once, so only the group tells the command apart from a finished one.
#[tokio::test]
async fn a_process_that_outlives_the_shell_is_killed_after_the_grace() {
    let config = kube::Config::new(
        "http://127.0.0.1:1"
            .parse()
            .expect("the fixture must be valid"),
    );
    let reactor = KubeReactor::from_config(config).expect("an offline client must be buildable");

    let started = Instant::now();
    let error = reactor
        .run_command(
            "echo $$; (trap '' TERM; exec sleep 600) & wait",
            Path::new("."),
            Stdin::Closed,
            Some(Instant::now() + Duration::from_secs(1)),
        )
        .await
        .expect_err("a command still running at the deadline must fail");
    let elapsed = started.elapsed();

    let cut_off = error
        .downcast_ref::<CommandCutOff>()
        .expect("the error must say the deadline ended the command");
    assert!(!cut_off.killed, "the shell exited on SIGTERM: {cut_off:?}");
    let pgid = cut_off.stdout.trim();
    let alive = group_alive(pgid);
    if alive {
        let _ = Command::new("kill")
            .args(["-s", "KILL", "--", &format!("-{pgid}")])
            .status();
    }
    assert!(
        !alive,
        "the command returned with a process of its group still running"
    );
    assert!(
        elapsed >= Duration::from_secs(1) + TERM_GRACE,
        "the survivor must get the grace too: {elapsed:?}"
    );
}
