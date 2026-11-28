//! The shell a `program:` runs under in its pod, run here under a local `sh`. Closing its stdin
//! stands in for the exec stream closing.

use std::{
    io::{BufRead, BufReader},
    os::unix::process::CommandExt,
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

use jig_core::executor::IN_POD_WATCHDOG;

/// busybox where it is installed, since that is the smallest shell a test image is likely to have.
fn local_sh() -> Vec<&'static str> {
    [&["busybox", "sh"][..], &["dash"], &["sh"]]
        .into_iter()
        .find(|candidate| {
            Command::new("sh")
                .args(["-c", &format!("command -v {}", candidate[0])])
                .stdout(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
        .expect("a shell must be on PATH")
        .to_vec()
}

/// The program prints its own pid first, so the test can look for it afterwards. The reader is
/// returned with the child because it may already hold the program's next lines.
fn spawn(program: &str) -> (Child, u32, BufReader<ChildStdout>) {
    let sh = local_sh();
    let watchdog = IN_POD_WATCHDOG.join("\n");
    let mut child = Command::new(sh[0])
        .args(&sh[1..])
        .args(["-c", &watchdog, "sh", "sh", "-c", program])
        // A container runtime starts each exec as a process group leader.
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Inherited, a program that outlives a failing test would keep the harness waiting.
        .stderr(Stdio::null())
        .spawn()
        .expect("the local shell must start");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let mut line = String::new();
    stdout
        .read_line(&mut line)
        .expect("the program must print its pid");
    let pid = line.trim().parse().expect("the first line must be a pid");
    (child, pid, stdout)
}

/// A process this test does not parent is reaped by whoever inherits it, so give that a moment.
fn gone(pid: u32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .expect("kill must be on PATH")
            .success();
        if !alive {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn wait_for_exit(child: &mut Child, limit: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().expect("the shell must be waitable") {
            return status;
        }
        let timed_out = Instant::now() >= deadline;
        if timed_out {
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{}", child.id())])
                .status();
        }
        assert!(!timed_out, "the shell must exit within {limit:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_program_that_exits_passes_its_exit_code_through() {
    let (mut child, _, _stdout) = spawn("echo $$; exit 7");
    // stdin is still open: the shell must not wait for it once the program is done.
    let status = wait_for_exit(&mut child, Duration::from_secs(5));
    assert_eq!(status.code(), Some(7));
}

#[test]
fn the_program_does_not_hold_the_stream_open() {
    let (mut child, _, _stdout) = spawn("echo $$; [ ! -e /proc/self/fd/3 ]");
    let status = wait_for_exit(&mut child, Duration::from_secs(5));
    assert_eq!(status.code(), Some(0), "fd 3 reached the program");
}

#[test]
fn closing_stdin_ends_the_program_and_what_it_started() {
    let (mut child, pid, mut stdout) = spawn("echo $$; sleep 600 & echo $!; wait");
    let mut line = String::new();
    stdout
        .read_line(&mut line)
        .expect("the program must print its child's pid");
    let grandchild: u32 = line.trim().parse().expect("the line must be a pid");

    drop(child.stdin.take());

    // The outer shell waits out the SIGKILL grace before it exits.
    let status = wait_for_exit(&mut child, Duration::from_secs(10));
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        None,
        "the outer shell must survive the SIGTERM it sends, to reap its children"
    );
    assert!(gone(pid), "the program outlived the closed stdin");
    assert!(gone(grandchild), "what the program started outlived it");
}

#[test]
fn a_program_that_ignores_sigterm_is_killed() {
    let (mut child, pid, _stdout) = spawn("trap '' TERM; echo $$; while :; do sleep 1; done");

    drop(child.stdin.take());

    let status = wait_for_exit(&mut child, Duration::from_secs(10));
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(9),
        "SIGKILL takes the outer shell down with the group"
    );
    assert!(gone(pid), "the program survived SIGKILL");
}
