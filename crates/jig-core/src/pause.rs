//! `--pause-on-failure`: a combination with a failed task waits before its teardown until whoever
//! is at the terminal says what to do with it.
//!
//! The executor arms the gate, sends [`crate::events::Event::Paused`] and waits. The printer, which
//! owns the terminal, takes the live block down, prints the event, asks, and answers the gate.
use std::sync::Mutex;

use tokio::sync::oneshot;

/// What a paused combination does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    /// Tear down as the cleanup mode says, and go on with the run.
    TearDown,
    /// Keep the namespaces, as `--cleanup never` would, and go on with the run.
    Keep,
    /// Keep the namespaces and stop the run. Ctrl+C at the prompt.
    KeepAndStop,
}

#[derive(Debug, Default)]
pub struct PauseGate {
    waiting: Mutex<Option<oneshot::Sender<Resume>>>,
}

impl PauseGate {
    /// Arms the gate and returns the answer to wait for. Arm it before sending the event that asks,
    /// or the answer can arrive before anything waits for it.
    pub fn arm(&self) -> oneshot::Receiver<Resume> {
        let (tx, rx) = oneshot::channel();
        *self.waiting.lock().expect("the lock must not be poisoned") = Some(tx);
        rx
    }

    /// Answers the waiting combination. Does nothing when none is waiting.
    pub fn answer(&self, resume: Resume) {
        if let Some(tx) = self
            .waiting
            .lock()
            .expect("the lock must not be poisoned")
            .take()
        {
            let _ = tx.send(resume);
        }
    }

    /// Whether a combination is waiting for an answer.
    pub fn is_waiting(&self) -> bool {
        self.waiting
            .lock()
            .expect("the lock must not be poisoned")
            .is_some()
    }
}
