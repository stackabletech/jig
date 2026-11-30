//! The registry of process groups a command runs in.
//!
//! Its own test binary, and one test in it: the registry is process-global, so
//! `terminate_process_groups` in one test would kill the groups another test is still checking.

use std::{
    os::unix::process::CommandExt,
    process::{Child, Command},
    thread::sleep,
    time::{Duration, Instant},
};

use jig_core::{
    interrupt::{
        OnInterrupt, ProcessGroup, terminate_process_groups, terminate_test_process_groups,
    },
    reactor::TERM_GRACE,
};

/// A shell that backgrounds a `sleep` and waits on it, so the group holds a grandchild too.
///
/// Returns once the `sleep` runs. A SIGTERM sent to the group while bash is still forking the
/// `sleep` kills bash and misses the child, which then outlives the shell with no handler that
/// caught anything: about one group in a thousand under load, and not what these tests are about.
fn spawn_group() -> Child {
    spawn_group_running("sleep 30 & wait")
}

/// Like [`spawn_group`], with `script` backgrounding the `sleep`.
fn spawn_group_running(script: &str) -> Child {
    let child = Command::new("bash")
        .args(["-c", script])
        .process_group(0)
        .spawn()
        .expect("bash must be on PATH");
    let start = Instant::now();
    while !group_runs_sleep(child.id()) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the group's sleep did not start"
        );
        sleep(Duration::from_millis(10));
    }
    child
}

/// Whether the group's `sleep` has been exec'd, so a signal to the group reaches it.
fn group_runs_sleep(pgid: u32) -> bool {
    Command::new("pgrep")
        .args(["-g", &pgid.to_string(), "-x", "sleep"])
        .stdout(std::process::Stdio::null())
        .status()
        .expect("pgrep must be on PATH")
        .success()
}

fn group_alive(pgid: u32) -> bool {
    Command::new("kill")
        .args(["-0", "--", &format!("-{pgid}")])
        .stderr(std::process::Stdio::null())
        .status()
        .expect("kill must be on PATH")
        .success()
}

fn gone_within(child: &mut Child, pgid: u32, limit: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        let _ = child.try_wait();
        if !group_alive(pgid) {
            return true;
        }
        sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn process_groups_are_terminated_unless_their_command_finished() {
    // The interrupt ends a test's command and leaves a teardown command to its deadline.
    let mut step = spawn_group();
    let step_pgid = step.id();
    let _step_guard = ProcessGroup::register(step_pgid, OnInterrupt::Terminate);
    let mut teardown = spawn_group();
    let teardown_pgid = teardown.id();
    let teardown_guard = ProcessGroup::register(teardown_pgid, OnInterrupt::RunToDeadline);
    terminate_test_process_groups();
    assert!(
        gone_within(&mut step, step_pgid, Duration::from_secs(5)),
        "the interrupt left a test's command running"
    );
    sleep(Duration::from_millis(300));
    assert!(
        matches!(teardown.try_wait(), Ok(None)),
        "the interrupt ended a teardown command"
    );
    drop(teardown_guard);
    assert!(
        gone_within(&mut teardown, teardown_pgid, Duration::from_secs(5)),
        "dropping the teardown guard left its group running"
    );

    // Terminating every registered group reaches the grandchild, not only the shell.
    let mut interrupted = spawn_group();
    let interrupted_pgid = interrupted.id();
    let _guard = ProcessGroup::register(interrupted_pgid, OnInterrupt::Terminate);
    terminate_process_groups();
    assert!(
        gone_within(&mut interrupted, interrupted_pgid, Duration::from_secs(5)),
        "a registered group survived terminate_process_groups"
    );

    // A guard dropped before `finished`, as when a timeout drops the command's future.
    let mut abandoned = spawn_group();
    let abandoned_pgid = abandoned.id();
    drop(ProcessGroup::register(
        abandoned_pgid,
        OnInterrupt::Terminate,
    ));
    assert!(
        gone_within(&mut abandoned, abandoned_pgid, Duration::from_secs(5)),
        "dropping an unfinished guard left its group running"
    );

    // The SIGTERM a dropped guard sends is followed up, as for a child it missed while bash forked.
    let mut survivor = spawn_group_running("(trap '' TERM; exec sleep 30) & wait");
    let survivor_pgid = survivor.id();
    drop(ProcessGroup::register(
        survivor_pgid,
        OnInterrupt::Terminate,
    ));
    assert!(
        gone_within(
            &mut survivor,
            survivor_pgid,
            TERM_GRACE + Duration::from_secs(3)
        ),
        "dropping an unfinished guard left a process that outlived its SIGTERM"
    );

    // A finished command's guard deregisters and leaves the group alone.
    let mut finished = spawn_group();
    let finished_pgid = finished.id();
    ProcessGroup::register(finished_pgid, OnInterrupt::Terminate).finished();
    terminate_process_groups();
    sleep(Duration::from_millis(300));
    assert!(
        group_alive(finished_pgid),
        "a finished guard must deregister, so terminating everything does not reach its group"
    );
    let _ = Command::new("kill")
        .args(["-s", "KILL", "--", &format!("-{finished_pgid}")])
        .status();
    let _ = finished.wait();
}
