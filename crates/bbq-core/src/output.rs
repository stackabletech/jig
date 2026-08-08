use crate::events::Event;
use std::time::Instant;

pub struct EventFormatter {
    start: Instant,
}

impl EventFormatter {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }

    pub fn format(&self, event: &Event) -> String {
        let elapsed = self.start.elapsed().as_secs_f64();
        let ts = format!("[{elapsed:>6.1}s]");

        match event {
            Event::ScenarioStarted { name, namespace } => {
                format!("{ts} [{name}] Starting (namespace: {namespace})")
            }
            Event::TaskStarted { task_id } => {
                format!("{ts} [{task_id}] Starting")
            }
            Event::TaskCompleted { task_id } => {
                format!("{ts} [{task_id}] Done")
            }
            Event::TaskFailed { task_id, error } => {
                format!("{ts} [{task_id}] FAILED: {error}")
            }
            Event::TaskSkipped { task_id, reason } => {
                format!("{ts} [{task_id}] Skipped: {reason}")
            }
            Event::ManifestApplying { task_id, path } => {
                format!("{ts} [{task_id}] Applying {path}...")
            }
            Event::ManifestApplied { task_id, path } => {
                format!("{ts} [{task_id}] Applied {path}")
            }
            Event::AssertionPolling {
                task_id,
                kind,
                name,
            } => {
                format!("{ts} [{task_id}] Asserting {kind}/{name}...")
            }
            Event::AssertionMatched {
                task_id,
                kind,
                name,
                elapsed,
            } => {
                format!(
                    "{ts} [{task_id}] Asserting {kind}/{name}... ok ({:.1}s)",
                    elapsed.as_secs_f64()
                )
            }
            Event::AssertionFailed {
                task_id,
                kind,
                name,
                diff,
            } => {
                format!("{ts} [{task_id}] Asserting {kind}/{name}... FAILED\n{diff}")
            }
            Event::RunStarted { task_id, command } => {
                let short = command.lines().next().unwrap_or(command);
                format!("{ts} [{task_id}] Running: {short}")
            }
            Event::RunCompleted {
                task_id,
                exit_code,
            } => {
                format!("{ts} [{task_id}] Command exited {exit_code}")
            }
            Event::RunFailed { task_id, error } => {
                format!("{ts} [{task_id}] Command FAILED: {error}")
            }
            Event::ScenarioCompleted { passed, elapsed } => {
                let status = if *passed { "PASSED" } else { "FAILED" };
                format!("{ts} Scenario {status} ({:.1}s)", elapsed.as_secs_f64())
            }
            Event::AssertStarted { task_id, command } => {
                format!("{ts} [{task_id}] assert: {command}")
            }
            Event::AssertPassed {
                task_id,
                command,
                elapsed,
            } => format!(
                "{ts} [{task_id}] assert passed after {:.1}s: {command}",
                elapsed.as_secs_f64()
            ),
            Event::AssertFailed {
                task_id,
                command,
                error,
                elapsed,
            } => format!(
                "{ts} [{task_id}] assert FAILED after {:.1}s: {command}\n{error}",
                elapsed.as_secs_f64()
            ),
            Event::CleanupStarted => format!("{ts} Cleaning up..."),
            Event::CleanupCompleted => format!("{ts} Cleanup done"),
            Event::CleanupFailed { error } => {
                format!("{ts} Cleanup FAILED: {error} (namespace may be left behind)")
            }
        }
    }
}

/// Simple stateless formatter for tests.
pub fn format_event(event: &Event) -> String {
    let formatter = EventFormatter::new();
    formatter.format(event)
}
