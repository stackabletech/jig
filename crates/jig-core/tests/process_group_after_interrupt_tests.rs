//! A command whose process group is registered after the interrupt.
//!
//! Its own test binary: the interrupt flag and the registry are process-global.

use std::{
    os::unix::process::CommandExt,
    process::{Child, Command},
    thread::sleep,
    time::{Duration, Instant},
};

use jig_core::interrupt::{OnInterrupt, ProcessGroup, mark_interrupted};

fn spawn_group() -> Child {
    Command::new("bash")
        .args(["-c", "sleep 30 & wait"])
        .process_group(0)
        .spawn()
        .expect("bash must be on PATH")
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

/// The signal handler terminates only the groups registered when it runs, so a test's command
/// spawned just after it would otherwise run to its task deadline. A teardown command is still
/// left to its own.
#[test]
fn a_test_command_registered_after_the_interrupt_is_terminated() {
    mark_interrupted();

    let mut step = spawn_group();
    let step_pgid = step.id();
    let step_guard = ProcessGroup::register(step_pgid, OnInterrupt::Terminate);
    let mut teardown = spawn_group();
    let teardown_pgid = teardown.id();
    let teardown_guard = ProcessGroup::register(teardown_pgid, OnInterrupt::RunToDeadline);

    assert!(
        gone_within(&mut step, step_pgid, Duration::from_secs(5)),
        "a command registered after the interrupt kept running"
    );
    assert!(
        group_alive(teardown_pgid),
        "a teardown command registered after the interrupt was terminated"
    );

    step_guard.finished();
    teardown_guard.kill();
    let _ = teardown.wait();
    teardown_guard.finished();
}
