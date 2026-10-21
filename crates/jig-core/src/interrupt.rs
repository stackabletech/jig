//! What happens when someone presses Ctrl+C.
//!
//! Without this, SIGINT kills the process outright: the namespaces created so far are left
//! behind, and a matrix run leaks one per running combination. That is the worst possible time
//! for it: you interrupt a run when something is hanging, which is also when a namespace is most
//! at risk of wedging.
//!
//! A run registers each namespace as it creates one and deregisters it once teardown has
//! finished, so the handler knows what is outstanding. Commands register the process group they
//! run in the same way, because they run in their own group and Ctrl+C never reaches them.

use std::{
    collections::BTreeSet,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

static LIVE_NAMESPACES: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
static LIVE_PROCESS_GROUPS: OnceLock<Mutex<BTreeSet<u32>>> = OnceLock::new();
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

fn registry() -> &'static Mutex<BTreeSet<String>> {
    LIVE_NAMESPACES.get_or_init(|| Mutex::new(BTreeSet::new()))
}

pub fn register_namespace(namespace: &str) {
    registry()
        .lock()
        .expect("the lock must not be poisoned")
        .insert(namespace.to_string());
}

pub fn deregister_namespace(namespace: &str) {
    registry()
        .lock()
        .expect("the lock must not be poisoned")
        .remove(namespace);
}

/// Namespaces this process created and has not torn down.
pub fn outstanding_namespaces() -> Vec<String> {
    registry()
        .lock()
        .expect("the lock must not be poisoned")
        .iter()
        .cloned()
        .collect()
}

fn process_groups() -> &'static Mutex<BTreeSet<u32>> {
    LIVE_PROCESS_GROUPS.get_or_init(|| Mutex::new(BTreeSet::new()))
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
    pub fn register(pgid: u32) -> Self {
        process_groups()
            .lock()
            .expect("the lock must not be poisoned")
            .insert(pgid);
        Self {
            pgid,
            finished: false,
        }
    }

    /// Marks the command as exited, so dropping the guard leaves the group alone.
    pub fn finished(mut self) {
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
            terminate_process_group(self.pgid);
        }
    }
}

/// Sends SIGTERM to every registered process group, so no command outlives the run.
pub fn terminate_process_groups() {
    let groups: Vec<u32> = process_groups()
        .lock()
        .expect("the lock must not be poisoned")
        .iter()
        .copied()
        .collect();
    for pgid in groups {
        terminate_process_group(pgid);
    }
}

// Shells out because jig has no `libc` dependency, and this runs only on the way out.
fn terminate_process_group(pgid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-s", "TERM", "--", &format!("-{pgid}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Set once SIGINT has been seen. Long waits check it so a run stops promptly rather than sitting
/// out a ten-minute assertion timeout.
pub fn mark_interrupted() {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub fn is_interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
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

static TEARDOWN_FINISHED: AtomicBool = AtomicBool::new(false);

/// Set by the signal handler once every outstanding namespace has been torn down or given up on,
/// so the run path knows it may exit.
pub fn mark_teardown_finished() {
    TEARDOWN_FINISHED.store(true, Ordering::Relaxed);
}

pub fn is_teardown_finished() -> bool {
    TEARDOWN_FINISHED.load(Ordering::Relaxed)
}
