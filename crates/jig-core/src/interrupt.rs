//! What happens when someone presses Ctrl+C.
//!
//! Without this, SIGINT kills the process outright: the namespaces created so far are left
//! behind, and a matrix run leaks one per combination in flight. That is the worst possible time
//! for it, because you interrupt a run precisely when something is hanging — which is exactly
//! when a namespace is at risk of wedging.
//!
//! A run registers each namespace as it creates one and deregisters it once teardown has
//! finished, so the handler knows what is outstanding.

use std::{
    collections::BTreeSet,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

static LIVE_NAMESPACES: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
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

/// Set once SIGINT has been seen. Long waits check it so a run stops promptly rather than sitting
/// out a ten-minute assertion timeout.
pub fn mark_interrupted() {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub fn is_interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

static TEARING_DOWN: AtomicBool = AtomicBool::new(false);

/// Teardown polls the cluster the same way assertions do, so it has to be exempt from the
/// interrupt check — otherwise the interrupt handler's own cleanup would abort itself.
pub fn mark_tearing_down() {
    TEARING_DOWN.store(true, Ordering::Relaxed);
}

pub fn is_tearing_down() -> bool {
    TEARING_DOWN.load(Ordering::Relaxed)
}
