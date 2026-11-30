//! What happens when someone presses Ctrl+C.
//!
//! Without this, SIGINT kills the process outright: the namespaces created so far are left
//! behind, and a matrix run leaks one per running combination. That is the worst possible time
//! for it: you interrupt a run when something is hanging, which is also when a namespace is most
//! at risk of wedging.
//!
//! The signal handler only signals: it sets the flag, terminates the test's commands, and leaves
//! teardown to the run path, which knows what each namespace holds and what the cleanup mode
//! keeps. Commands register the process group they run in, because they run in their own group
//! and Ctrl+C never reaches them.

use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use crate::reactor::TERM_GRACE;

static LIVE_PROCESS_GROUPS: OnceLock<Mutex<BTreeMap<u32, OnInterrupt>>> = OnceLock::new();
static INTERRUPTED_AT: OnceLock<Instant> = OnceLock::new();

fn process_groups() -> &'static Mutex<BTreeMap<u32, OnInterrupt>> {
    LIVE_PROCESS_GROUPS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// What the first Ctrl+C does to a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnInterrupt {
    /// A test's command, which the interrupt ends.
    Terminate,
    /// A teardown command, which the interrupt leaves to its deadline: a `helm uninstall` ended
    /// partway leaks whatever of the chart it had not deleted yet.
    RunToDeadline,
}

/// A command's process group, registered while the command runs.
///
/// On drop it deregisters the group, and if [`Self::finished`] was never called, because the
/// future waiting on the command was dropped by a timeout, it also terminates the group.
pub struct ProcessGroup {
    pgid: u32,
    finished: bool,
}

impl ProcessGroup {
    /// Registers `pgid`, which must be the id of a process started as its own group leader.
    ///
    /// A test's command registered after the interrupt is terminated at once.
    pub fn register(pgid: u32, on_interrupt: OnInterrupt) -> Self {
        let interrupted = {
            let mut groups = process_groups()
                .lock()
                .expect("the lock must not be poisoned");
            groups.insert(pgid, on_interrupt);
            // Read under the lock the signal handler collects the groups under, after
            // `mark_interrupted`: either the handler saw this group, or this sees the flag.
            is_interrupted()
        };
        let group = Self {
            pgid,
            finished: false,
        };
        if interrupted && on_interrupt == OnInterrupt::Terminate {
            group.terminate();
        }
        group
    }

    /// Marks the command as exited, so dropping the guard leaves the group alone.
    pub fn finished(mut self) {
        self.finished = true;
    }

    /// Sends SIGTERM to the group. The leader must not have been reaped yet, or its id may have
    /// been reused.
    pub fn terminate(&self) {
        signal_process_group(self.pgid, "TERM");
    }

    /// Sends SIGKILL to the group, on the same condition as [`Self::terminate`], and deregisters
    /// it. SIGKILL reaches everything in the group, so there is nothing to follow up.
    pub fn kill(mut self) {
        signal_process_group(self.pgid, "KILL");
        self.finished = true;
    }

    /// Marks a command that was sent SIGTERM as exited, once nothing is left in its group. What
    /// is still there at `kill_at` gets SIGKILL.
    ///
    /// The shell exiting is not enough: a SIGTERM that arrives while bash forks can miss the
    /// child, which then runs on with nothing left to signal it. The leader must have been
    /// reaped, or it counts as a member until the SIGKILL.
    pub async fn finished_after_terminate(mut self, kill_at: Instant) {
        let pgid = self.pgid;
        let _ = tokio::task::spawn_blocking(move || empty_group(pgid, kill_at)).await;
        self.finished = true;
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        process_groups()
            .lock()
            .expect("the lock must not be poisoned")
            .remove(&self.pgid);
        if !self.finished {
            signal_process_group(self.pgid, "TERM");
            // Nothing waits for the command any more, so this follows up a SIGTERM that missed.
            let (pgid, kill_at) = (self.pgid, Instant::now() + TERM_GRACE);
            std::thread::spawn(move || empty_group(pgid, kill_at));
        }
    }
}

/// Sends SIGTERM to every registered process group, so no command outlives the run.
pub fn terminate_process_groups() {
    terminate_where(|_| true);
}

/// Sends SIGTERM to the process groups of the test's commands, and leaves teardown's running.
pub fn terminate_test_process_groups() {
    terminate_where(|on_interrupt| on_interrupt == OnInterrupt::Terminate);
}

fn terminate_where(selected: impl Fn(OnInterrupt) -> bool) {
    let groups: Vec<u32> = process_groups()
        .lock()
        .expect("the lock must not be poisoned")
        .iter()
        .filter(|(_, on_interrupt)| selected(**on_interrupt))
        .map(|(pgid, _)| *pgid)
        .collect();
    for pgid in groups {
        signal_process_group(pgid, "TERM");
    }
}

/// How often a terminated group is checked for what is left in it.
const MEMBER_POLL: Duration = Duration::from_millis(50);

/// How long SIGKILL is repeated before a group is given up on. A killed process is a zombie until
/// whoever inherited it reaps it, and `kill -0` still finds a zombie.
const KILL_SETTLE: Duration = Duration::from_secs(1);

/// Waits for group `pgid` to empty, sending SIGKILL to what is left from `kill_at` on.
///
/// Stops as soon as the group is empty, because once it is, `pgid` is free to be reused.
fn empty_group(pgid: u32, kill_at: Instant) {
    while group_has_members(pgid) {
        let now = Instant::now();
        if now >= kill_at + KILL_SETTLE {
            return;
        }
        if now >= kill_at {
            signal_process_group(pgid, "KILL");
        }
        std::thread::sleep(MEMBER_POLL);
    }
}

fn group_has_members(pgid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", "--", &format!("-{pgid}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

// Shells out because jig has no `libc` dependency, and this runs only when a command is ended.
fn signal_process_group(pgid: u32, signal: &str) {
    let _ = std::process::Command::new("kill")
        .args(["-s", signal, "--", &format!("-{pgid}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Set once SIGINT has been seen. Long waits check it so a run stops promptly rather than sitting
/// out a ten-minute assertion timeout. A second call keeps the first moment.
///
/// Must be called before [`terminate_test_process_groups`], or a command registered between the
/// two is missed by both.
pub fn mark_interrupted() {
    let _ = INTERRUPTED_AT.set(Instant::now());
}

pub fn is_interrupted() -> bool {
    INTERRUPTED_AT.get().is_some()
}

/// When a teardown starting now has to end: `cleanup_timeout` from now, and once interrupted no
/// later than `cleanup_timeout` after the signal.
///
/// The signal handler exits a fixed grace after that bound, so it can never cut off a teardown,
/// a `helm uninstall` included, that keeps to this deadline.
pub fn teardown_deadline(cleanup_timeout: Duration) -> Instant {
    let from_now = Instant::now() + cleanup_timeout;
    match INTERRUPTED_AT.get() {
        Some(at) => from_now.min(*at + cleanup_timeout),
        None => from_now,
    }
}

/// What a step returns when the interrupt stopped it before it reached a verdict, which makes it
/// cancelled rather than failed. A step that had already reported a failure returns that failure
/// instead.
#[derive(Debug)]
pub struct Interrupted(pub String);

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Interrupted {}
