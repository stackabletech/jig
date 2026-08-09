use crate::events::{Event, MatrixEvent};
use crate::style::Style;
use std::time::Instant;

/// Dimension pairs as a display label.
fn join_pairs(dims: &[(String, String)]) -> String {
    dims.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Colour a field diff so the two sides are distinguishable at a glance: `-` is what the cluster
/// actually has, `+` is what the assertion expected.
fn colorize_diff(diff: &str, style: &Style) -> String {
    diff.lines()
        .map(|line| match line.trim_start().chars().next() {
            Some('-') => style.red(line),
            Some('+') => style.green(line),
            _ => style.dim(line),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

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
    style: Style,
    total: usize,
    labels: Vec<String>,
    failures: Vec<(usize, String)>,
    task_failures: std::collections::HashMap<usize, String>,
}

impl MatrixFormatter {
    pub fn new() -> Self {
        Self::with_style(Style::default())
    }

    pub fn with_style(style: Style) -> Self {
        Self {
            events: EventFormatter::with_style(style),
            style,
            total: 0,
            labels: Vec::new(),
            failures: Vec::new(),
            task_failures: std::collections::HashMap::new(),
        }
    }

    fn last_failure_reason(&self, index: usize) -> String {
        self.task_failures
            .get(&index)
            .cloned()
            .unwrap_or_else(|| "failed".to_string())
    }

    /// Which combinations failed, by dimension values.
    ///
    /// Without this you have to scroll back through interleaved output to work out which of N
    /// combinations went wrong — the single most annoying thing about reading a kuttl matrix run.
    pub fn failure_summary(&self) -> String {
        if self.failures.is_empty() {
            return String::new();
        }

        let heading = self.style.red(&format!(
            "{} of {} combinations FAILED:",
            self.failures.len(),
            self.total
        ));
        let mut out = format!("\n{heading}\n");
        for (index, reason) in &self.failures {
            let label = self.label(*index);
            out.push_str(&format!(
                "  {} {}\n",
                self.style.bold(&self.tag(*index)),
                label
            ));
            out.push_str(&format!("        {}\n", self.style.dim(reason)));
        }
        out
    }

    pub fn format(&mut self, event: &MatrixEvent) -> String {
        match event {
            MatrixEvent::Planned {
                total,
                combinations,
                parallel,
            } => {
                self.total = *total;
                self.labels = combinations.iter().map(|dims| join_pairs(dims)).collect();
                let labels = &self.labels.clone();
                let mut out = format!(
                    "Running {total} combination{} (parallel: {parallel})",
                    if *total == 1 { "" } else { "s" }
                );
                for (index, label) in labels.iter().enumerate() {
                    out.push_str(&format!("\n  {} {label}", self.tag(index)));
                }
                out
            }
            // Repeat the dimensions on the start/finish lines. With low parallelism the legend at
            // the top has long scrolled away by the time [4/4] starts, and "[4/4]" alone does not
            // tell you which combination that is.
            MatrixEvent::CombinationStarted { index } => {
                format!("{} started: {}", self.tag(*index), self.label(*index))
            }
            MatrixEvent::Scenario { index, event } => {
                // Remember why a combination failed so the summary can name the task, rather than
                // just reporting that combination 3 of 4 failed somehow.
                if let Event::TaskFailed { task_id, error } = event {
                    let first_line = error.lines().next().unwrap_or(error);
                    self.task_failures
                        .insert(*index, format!("task '{task_id}': {first_line}"));
                }
                self.tag_every_line(*index, &self.events.format(event))
            }
            MatrixEvent::CombinationFinished {
                index,
                passed,
                elapsed,
            } => {
                if !*passed {
                    self.failures
                        .push((*index, self.last_failure_reason(*index)));
                }
                format!(
                    "{} {} ({:.1}s): {}",
                    self.tag(*index),
                    if *passed { self.style.green("PASSED") } else { self.style.red("FAILED") },
                    elapsed.as_secs_f64(),
                    self.label(*index)
                )
            }
            MatrixEvent::CombinationErrored { index, error } => {
                self.failures.push((*index, error.clone()));
                format!(
                    "{} ERROR: {error}\n{} in {}",
                    self.tag(*index),
                    self.tag(*index),
                    self.label(*index)
                )
            }
            MatrixEvent::CombinationSkipped { index, reason } => {
                format!(
                    "{} skipped: {reason}: {}",
                    self.tag(*index),
                    self.label(*index)
                )
            }
        }
    }

    fn tag(&self, index: usize) -> String {
        format!("[{}/{}]", index + 1, self.total)
    }

    fn label(&self, index: usize) -> &str {
        self.labels
            .get(index)
            .map(String::as_str)
            .unwrap_or("(unknown combination)")
    }

    /// Tag *every* line, not just the first.
    ///
    /// Command output and assertion diffs are multi-line. Tagging only the first line means the
    /// continuation lines of one combination land unattributed among another's — which is exactly
    /// what made a parallel kuttl run unreadable.
    fn tag_every_line(&self, index: usize, body: &str) -> String {
        let tag = self.tag(index);
        body.lines()
            .map(|line| format!("{tag} {line}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Default for MatrixFormatter {
    fn default() -> Self {
        Self::new()
    }
}

pub struct EventFormatter {
    start: Instant,
    style: Style,
}

impl EventFormatter {
    pub fn new() -> Self {
        Self::with_style(Style::default())
    }

    pub fn with_style(style: Style) -> Self {
        Self {
            start: Instant::now(),
            style,
        }
    }

    pub fn format(&self, event: &Event) -> String {
        let elapsed = self.start.elapsed().as_secs_f64();
        let ts = self.style.dim(&format!("[{elapsed:>6.1}s]"));
        let s = &self.style;

        match event {
            Event::ScenarioStarted { name, namespace } => {
                format!("{ts} [{name}] Starting (namespace: {namespace})")
            }
            Event::TaskStarted { task_id } => {
                format!("{ts} [{task_id}] Starting")
            }
            Event::TaskCompleted { task_id } => {
                format!("{ts} [{task_id}] {}", s.green("Done"))
            }
            Event::TaskFailed { task_id, error } => {
                format!("{ts} [{task_id}] {}: {error}", s.red("FAILED"))
            }
            Event::TaskSkipped { task_id, reason } => {
                format!("{ts} [{task_id}] {}: {reason}", s.yellow("Skipped"))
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
                format!(
                    "{ts} [{task_id}] Asserting {kind}/{name}... {}\n{}",
                    s.red("FAILED"),
                    colorize_diff(diff, s)
                )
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
                    "{ts} [{task_id}] Command {}: {error}{}", s.red("FAILED"),
                    render_output(stdout, stderr)
                )
            }
            Event::ScenarioCompleted { passed, elapsed } => {
                let status = if *passed { s.green("PASSED") } else { s.red("FAILED") };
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
                "{ts} [{task_id}] assert {} after {:.1}s: {}{}", s.green("passed"),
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
                format!("{ts} Cleanup {}: {error} (namespace may be left behind)", s.red("FAILED"))
            }
        }
    }
}

/// Simple stateless formatter for tests.
pub fn format_event(event: &Event) -> String {
    let formatter = EventFormatter::new();
    formatter.format(event)
}
