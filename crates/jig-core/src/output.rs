//! The line-per-event view: what a non-TTY run prints, which means what CI records.
//!
//! An event with nothing useful to say here returns an empty string rather than a blank line.
use std::{fmt::Write, time::Instant};

use crate::{
    events::{Event, MatrixEvent},
    plan::NO_DIMENSIONS,
    style::Style,
};

/// Writes to stdout and ignores a failed write, where `print!` would panic.
///
/// The reader may be `head` or a pager that has been quit. Losing the rest of the output is
/// expected then, and the run has to carry on to its teardown rather than abort.
pub fn write_stdout(args: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = std::io::stdout().write_fmt(args);
}

/// As [`write_stdout`], for stderr.
pub fn write_stderr(args: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = std::io::stderr().write_fmt(args);
}

/// `println!` that cannot panic. See [`write_stdout`].
#[macro_export]
macro_rules! outln {
    () => {
        $crate::output::write_stdout(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::output::write_stdout(format_args!("{}\n", format_args!($($arg)*)))
    };
}

/// `print!` that cannot panic. See [`write_stdout`].
#[macro_export]
macro_rules! out {
    ($($arg:tt)*) => {
        $crate::output::write_stdout(format_args!($($arg)*))
    };
}

/// `eprintln!` that cannot panic. See [`write_stdout`].
#[macro_export]
macro_rules! errln {
    () => {
        $crate::output::write_stderr(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::output::write_stderr(format_args!("{}\n", format_args!($($arg)*)))
    };
}

/// Dimension pairs as a display label.
fn join_pairs(dims: &[(String, String)]) -> String {
    if dims.is_empty() {
        return NO_DIMENSIONS.to_string();
    }
    crate::plan::dimensions_label(dims)
}

/// Strip escape sequences and control characters from text jig did not produce.
///
/// A `run:` step can execute anything, including a process inside a container, and whatever it
/// writes arrives in our stdout. Printed verbatim, a sequence like `\x1b[?1049h` switches the
/// terminal to its alternate screen — so the shell looks wiped once jig exits, and only a fresh
/// terminal recovers. Newlines and tabs are kept; everything else in C0 and every CSI/OSC
/// sequence goes.
pub fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                // Consume the sequence: CSI/OSC ... final byte, or a two-character escape.
                match chars.peek() {
                    Some('[') => {
                        chars.next();
                        for c in chars.by_ref() {
                            if ('\x40'..='\x7e').contains(&c) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        chars.next();
                        // OSC runs until BEL or ST.
                        while let Some(c) = chars.next() {
                            if c == '\x07' {
                                break;
                            }
                            if c == '\x1b' && chars.peek() == Some(&'\\') {
                                chars.next();
                                break;
                            }
                        }
                    }
                    _ => {
                        chars.next();
                    }
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Indent captured command output under the line that reports it, tagging which stream it came
/// from. Empty streams render as nothing, so quiet commands stay one line.
fn render_output(stdout: &str, stderr: &str, style: Style) -> String {
    let mut out = String::new();
    for (label, line) in stream_lines(stdout, stderr) {
        // Among hundreds of stdout lines, the stderr ones are what you are looking for.
        let rendered = if label == "err" {
            style.yellow(&format!("{label} | {line}"))
        } else {
            format!("{}{line}", style.dim(&format!("{label} | ")))
        };
        let _ = write!(out, "\n      {rendered}");
    }
    out
}

/// Both streams' non-blank lines, sanitized, each with `out` or `err`, stdout first.
pub(crate) fn stream_lines(stdout: &str, stderr: &str) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    for (label, stream) in [("out", stdout), ("err", stderr)] {
        lines.extend(
            sanitize(stream)
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| (label, line.to_string())),
        );
    }
    lines
}

/// How much of a multi-line error to show inline. The failure report keeps the whole thing.
const INLINE_DETAIL_LINES: usize = 12;

/// Indent detail under its event line and bound it, so one enormous diff cannot flood a stream
/// that other combinations are writing to at the same time.
fn render_detail(detail: &str, style: Style) -> String {
    let sanitized = sanitize(detail);
    let lines: Vec<&str> = sanitized
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();

    let mut out = String::new();
    for line in lines.iter().take(INLINE_DETAIL_LINES) {
        let coloured = match line.trim_start().chars().next() {
            Some('-') => style.red(line),
            Some('+') => style.green(line),
            _ => style.dim(line),
        };
        let _ = write!(out, "\n      {coloured}");
    }
    if lines.len() > INLINE_DETAIL_LINES {
        let _ = write!(
            out,
            "\n      {}",
            style.dim(&format!(
                "... {} more lines (see the failure report)",
                lines.len() - INLINE_DETAIL_LINES
            ))
        );
    }
    out
}

/// The one line of a failure that belongs in an end-of-run recap.
///
/// `summarise_diff` puts its count on the first line and the fields under it, so that line ends in
/// a colon. Keeping the first line alone leaves a sentence promising a list that was dropped; the
/// colon goes with the list.
fn headline(error: &str) -> &str {
    error
        .lines()
        .next()
        .unwrap_or(error)
        .trim_end()
        .trim_end_matches(':')
}

/// Renders matrix events as they arrive.
///
/// Combinations interleave, so every line is prefixed with `[i/n]`.
pub struct MatrixFormatter {
    events: EventFormatter,
    style: Style,
    total: usize,
    labels: Vec<String>,
    failures: Vec<(usize, Vec<String>)>,
    task_failures: std::collections::HashMap<usize, Vec<String>>,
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

    /// Why a combination failed, one entry per failed task.
    ///
    /// Empty is impossible to distinguish from "no reason recorded", so a combination that failed
    /// without a `TaskFailed` still gets a line rather than a blank.
    fn failure_reasons(&self, index: usize) -> Vec<String> {
        self.task_failures
            .get(&index)
            .cloned()
            .unwrap_or_else(|| vec!["failed".to_string()])
    }

    /// Which combinations failed, by dimension values.
    ///
    /// Printed at the end, so which of N combinations failed does not have to be reconstructed
    /// from interleaved output.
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
        for (index, reasons) in &self.failures {
            let label = self.label(*index);
            let _ = writeln!(out, "  {} {}", self.style.bold(&self.tag(*index)), label);
            for reason in reasons {
                let _ = writeln!(out, "        {}", self.style.dim(reason));
            }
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
                    let _ = write!(out, "\n  {} {label}", self.tag(index));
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
                // only reporting that combination 3 of 4 failed somehow.
                if let Event::TaskFailed { task_id, error } = event {
                    // Sanitized on the way in, because the summary prints this again at the end of
                    // the run — long after the event that carried it went past.
                    let sanitized = sanitize(error);
                    self.task_failures
                        .entry(*index)
                        .or_default()
                        .push(format!("task '{task_id}': {}", headline(&sanitized)));
                }
                self.tag_every_line(*index, &self.events.format(event))
            }
            MatrixEvent::CombinationFinished {
                index,
                passed,
                elapsed,
            } => {
                if !*passed {
                    self.failures.push((*index, self.failure_reasons(*index)));
                }
                format!(
                    "{} {} ({:.1}s): {}",
                    self.tag(*index),
                    if *passed {
                        self.style.green("PASSED")
                    } else {
                        self.style.red("FAILED")
                    },
                    elapsed.as_secs_f64(),
                    self.label(*index)
                )
            }
            MatrixEvent::CombinationErrored { index, error } => {
                self.failures.push((*index, vec![error.clone()]));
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
            MatrixEvent::Stopped { index, reason } => {
                format!(
                    "{} {} {}; no further combination starts",
                    self.tag(*index),
                    self.style.red("STOPPED:"),
                    sanitize(reason)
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
            .map_or("(unknown combination)", String::as_str)
    }

    /// Tag *every* line, not only the first.
    ///
    /// Command output and assertion diffs are multi-line, so tagging the first line alone leaves
    /// the continuation lines unattributed among another combination's.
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

impl Default for EventFormatter {
    fn default() -> Self {
        Self::new()
    }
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
                // A failed `run:` step builds this error out of its own stdout and stderr, so it
                // is command output wearing an error's clothes.
                format!("{ts} [{task_id}] {}: {}", s.red("FAILED"), sanitize(error))
            }
            Event::TaskSkipped { task_id, reason } => {
                format!("{ts} [{task_id}] {}: {reason}", s.yellow("Skipped"))
            }
            Event::TaskCancelled { task_id, reason } => {
                format!(
                    "{ts} [{task_id}] {}: {}",
                    s.yellow("Cancelled"),
                    sanitize(reason)
                )
            }
            Event::VarBound {
                task_id,
                name,
                value,
            } => {
                format!(
                    "{ts} [{task_id}] {} {name} = {}",
                    s.cyan("bound "),
                    sanitize(value)
                )
            }
            Event::Holding {
                task_id,
                what,
                window,
            } => {
                format!(
                    "{ts} [{task_id}] {} {what} for {window:.0?}",
                    s.cyan("holding")
                )
            }
            Event::Held {
                task_id,
                what,
                window,
            } => {
                format!(
                    "{ts} [{task_id}] {} {what} for {window:.0?}",
                    s.green("held  ")
                )
            }
            Event::ManifestApplying { task_id, path } => {
                format!("{ts} [{task_id}] {} {path}", s.cyan("apply "))
            }
            Event::ManifestApplied { task_id, path } => {
                format!("{ts} [{task_id}] {} {path} done", s.cyan("apply "))
            }
            // Indented under the `assert` line it belongs to, and deliberately not styled as a
            // failure: nothing has failed yet, this is what is currently untrue.
            Event::AssertionRetrying { task_id, detail } => {
                // On the `manifests:` path this is `summarise_diff` over live field values.
                format!(
                    "{ts} [{task_id}]   {} {}",
                    s.dim("not yet:"),
                    sanitize(detail)
                )
            }
            Event::KindWaiting {
                task_id,
                api_version,
                kind,
                limit,
            } => format!(
                "{ts} [{task_id}] {} waiting up to {limit:.0?} for the cluster to serve {kind} ({api_version})",
                s.cyan("apply ")
            ),
            Event::KindServed {
                task_id,
                kind,
                elapsed,
                ..
            } => format!(
                "{ts} [{task_id}] {} {kind} served after {:.1}s",
                s.cyan("apply "),
                elapsed.as_secs_f64()
            ),
            Event::Patched { task_id, target } => {
                format!("{ts} [{task_id}] {} {target}", s.cyan("patch "))
            }
            Event::Deleted {
                task_id,
                kind,
                names,
                window,
            } => {
                let objects = names
                    .iter()
                    .map(|name| format!("{kind}/{name}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                match window {
                    Some(window) => format!(
                        "{ts} [{task_id}] {} {objects}, each has {window:.0?} to come back",
                        s.cyan("delete")
                    ),
                    None => format!("{ts} [{task_id}] {} {objects}", s.cyan("delete")),
                }
            }
            Event::Recreated {
                task_id,
                kind,
                name,
                elapsed,
            } => format!(
                "{ts} [{task_id}] {} {kind}/{name} {} after {:.1}s",
                s.cyan("delete"),
                s.green("recreated"),
                elapsed.as_secs_f64()
            ),
            Event::AssertionPolling {
                task_id,
                kind,
                name,
            } => {
                format!("{ts} [{task_id}] {} {kind}/{name}", s.bold("assert"))
            }
            Event::AssertionMatched {
                task_id,
                kind,
                name,
                elapsed,
            } => {
                format!(
                    "{ts} [{task_id}] {} {kind}/{name} {} ({:.1}s)",
                    s.bold("assert"),
                    s.green("ok"),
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
                    // render_detail already starts each line with its own newline and indent.
                    "{ts} [{task_id}] {} {kind}/{name} {}{}",
                    s.bold("assert"),
                    s.red("FAILED"),
                    render_detail(diff, *s)
                )
            }
            // The plain formatter already prints each step's own events; a step boundary adds
            // nothing there and would double every line.
            Event::StepStarted { .. } | Event::StepItems { .. } | Event::StepFinished { .. } => {
                String::new()
            }
            Event::HelmInstalling {
                task_id,
                release,
                chart,
            } => format!("{ts} [{task_id}] helm: installing {release} ({chart})"),
            Event::HelmInstalled {
                task_id,
                release,
                elapsed,
            } => format!(
                "{ts} [{task_id}] helm: {release} installed ({:.1}s)",
                elapsed.as_secs_f64()
            ),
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
                    render_output(stdout, stderr, *s)
                )
            }
            Event::RunFailed {
                task_id,
                error,
                stdout,
                stderr,
            } => {
                // The error carries `cluster_complaints`, which quotes container and event text.
                format!(
                    "{ts} [{task_id}] Command {}: {}{}",
                    s.red("FAILED"),
                    sanitize(error),
                    render_output(stdout, stderr, *s)
                )
            }
            Event::ScenarioCompleted {
                passed,
                cancelled,
                elapsed,
            } => {
                let status = match (passed, cancelled) {
                    (true, _) => s.green("PASSED"),
                    (false, true) => s.yellow("CANCELLED"),
                    (false, false) => s.red("FAILED"),
                };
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
                "{ts} [{task_id}] assert {} after {:.1}s: {}{}",
                s.green("passed"),
                elapsed.as_secs_f64(),
                command.lines().next().unwrap_or(command),
                render_output(stdout, stderr, *s)
            ),
            Event::AssertFailed {
                task_id,
                command,
                error,
                elapsed,
                stdout,
                stderr,
            } => format!(
                "{ts} [{task_id}] assert FAILED after {:.1}s: {}\n  {}{}",
                elapsed.as_secs_f64(),
                command.lines().next().unwrap_or(command),
                // Carries the cluster's own event messages, which jig did not write either.
                sanitize(error),
                render_output(stdout, stderr, *s)
            ),
            Event::TaskConditionMet { task_id, condition } => {
                format!("{ts} [{task_id}] running: condition '{condition}' is true")
            }
            Event::NamespaceEmpty => {
                format!("{ts} Nothing was created in the namespace, so it is not kept")
            }
            Event::StateDumpStarted { path } => {
                format!("{ts} Saving the namespace's state to {path}...")
            }
            Event::StateDumped {
                path,
                elapsed,
                problems,
            } => {
                let mut line = match path {
                    Some(path) => format!(
                        "{ts} Saved the namespace's state to {path} ({:.1}s)",
                        elapsed.as_secs_f64()
                    ),
                    None => format!("{ts} Could not save the namespace's state"),
                };
                for problem in problems {
                    // The cluster's own error messages, which jig did not write.
                    let _ = write!(line, "\n  {}: {}", s.yellow("not saved"), sanitize(problem));
                }
                line
            }
            Event::CleanupStarted => format!("{ts} Cleaning up..."),
            Event::CleanupCompleted { elapsed } => {
                format!("{ts} Cleanup done ({:.1}s)", elapsed.as_secs_f64())
            }
            // A namespace that is terminating has been deleted, and its error says what holds it.
            Event::CleanupFailed {
                error,
                terminating: Some(_),
            } => format!("{ts} Cleanup {}: {error}", s.red("FAILED")),
            Event::CleanupFailed {
                error,
                terminating: None,
            } => {
                format!(
                    "{ts} Cleanup {}: {error} (namespace may be left behind)",
                    s.red("FAILED")
                )
            }
            Event::CleanupWarning { message } => {
                format!("{ts} Cleanup {}: {message}", s.yellow("warning"))
            }
        }
    }
}
