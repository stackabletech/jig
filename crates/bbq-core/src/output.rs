use crate::events::{Event, MatrixEvent};
use std::time::Instant;

/// Indent captured command output under the line that reports it, tagging which stream it came
/// from. Empty streams render as nothing, so quiet commands stay one line.
fn render_output(stdout: &str, stderr: &str) -> String {
    let mut out = String::new();
    for (label, stream) in [("out", stdout), ("err", stderr)] {
        for line in stream.lines().filter(|line| !line.trim().is_empty()) {
            out.push_str(&format!("\n      {label} | {line}"));
        }
    }
    out
}

/// Renders matrix events as they arrive.
///
/// Combinations interleave, so every line is prefixed with `[i/n]`. That keeps the output usable
/// when piped to a CI log, where a live-updating display would be noise.
pub struct MatrixFormatter {
    events: EventFormatter,
    total: usize,
}

impl MatrixFormatter {
    pub fn new() -> Self {
        Self {
            events: EventFormatter::new(),
            total: 0,
        }
    }

    pub fn format(&mut self, event: &MatrixEvent) -> String {
        match event {
            MatrixEvent::Planned {
                total,
                labels,
                parallel,
            } => {
                self.total = *total;
                let mut out = format!(
                    "Running {total} combination{} (parallel: {parallel})",
                    if *total == 1 { "" } else { "s" }
                );
                for (index, label) in labels.iter().enumerate() {
                    out.push_str(&format!("\n  {} {label}", self.tag(index)));
                }
                out
            }
            MatrixEvent::CombinationStarted { index } => {
                format!("{} started", self.tag(*index))
            }
            MatrixEvent::Scenario { index, event } => {
                let line = self.events.format(event);
                format!("{} {line}", self.tag(*index))
            }
            MatrixEvent::CombinationFinished {
                index,
                passed,
                elapsed,
            } => format!(
                "{} {} ({:.1}s)",
                self.tag(*index),
                if *passed { "PASSED" } else { "FAILED" },
                elapsed.as_secs_f64()
            ),
            MatrixEvent::CombinationErrored { index, error } => {
                format!("{} ERROR: {error}", self.tag(*index))
            }
            MatrixEvent::CombinationSkipped { index, reason } => {
                format!("{} skipped: {reason}", self.tag(*index))
            }
        }
    }

    fn tag(&self, index: usize) -> String {
        format!("[{}/{}]", index + 1, self.total)
    }
}

impl Default for MatrixFormatter {
    fn default() -> Self {
        Self::new()
    }
}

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
                stdout,
                stderr,
            } => {
                format!(
                    "{ts} [{task_id}] Command exited {exit_code}{}",
                    render_output(stdout, stderr)
                )
            }
            Event::RunFailed {
                task_id,
                error,
                stdout,
                stderr,
            } => {
                format!(
                    "{ts} [{task_id}] Command FAILED: {error}{}",
                    render_output(stdout, stderr)
                )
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
                stdout,
                stderr,
            } => format!(
                "{ts} [{task_id}] assert passed after {:.1}s: {}{}",
                elapsed.as_secs_f64(),
                command.lines().next().unwrap_or(command),
                render_output(stdout, stderr)
            ),
            Event::AssertFailed {
                task_id,
                command,
                error,
                elapsed,
                stdout,
                stderr,
            } => format!(
                "{ts} [{task_id}] assert FAILED after {:.1}s: {}\n  {error}{}",
                elapsed.as_secs_f64(),
                command.lines().next().unwrap_or(command),
                render_output(stdout, stderr)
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
