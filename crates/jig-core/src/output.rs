//! The line-per-event view: what a non-TTY run prints, which means what CI records.
//!
//! An event with nothing useful to say here returns an empty string rather than a blank line.
use std::{fmt::Write, time::Instant};

use crate::{
    events::{Event, HttpAnswer, KnownDefectVerdict, MatrixEvent, RejectionOutcome},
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

/// ` = <value>` for a bound value, its first line and `…` when it has more, or ` (secret)`.
pub fn bound_value(value: Option<&str>) -> String {
    let Some(value) = value else {
        return " (secret)".to_string();
    };
    let mut lines = value.lines();
    let first = sanitize(lines.next().unwrap_or_default());
    match lines.next() {
        Some(_) => format!(" = {first}…"),
        None => format!(" = {first}"),
    }
}

/// What a combination that passed despite the case's `known_defect:` says, wherever it is reported.
pub fn unexpected_pass_message(reference: &str) -> String {
    format!(
        "every task passed, so the defect {} may be fixed: remove known_defect",
        sanitize(reference)
    )
}

/// Strip escape sequences and control characters from text jig did not produce.
///
/// A `run:` step can execute anything, including a process inside a container, and whatever it
/// writes arrives in our stdout. Printed verbatim, a sequence like `\x1b[?1049h` switches the
/// terminal to its alternate screen, so the shell looks wiped once jig exits, and only a fresh
/// terminal recovers. Newlines and tabs are kept. Everything else in C0 and every CSI/OSC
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

/// A command's first line, with `…` when more follow.
///
/// A `run: |` or `check: |` block is a script, and quoting it whole puts its later lines at column
/// 0, under whatever indentation the line quoting it had. The test file has the rest.
pub fn command_headline(command: &str) -> String {
    let command = command.trim_end();
    let mut lines = command.lines();
    let first = lines.next().unwrap_or_default().trim_end();
    if lines.next().is_some() {
        format!("{first} …")
    } else {
        first.to_string()
    }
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

/// Renders matrix events as they arrive.
///
/// Combinations interleave, so every line is prefixed with `[i/n]`.
pub struct MatrixFormatter {
    events: EventFormatter,
    style: Style,
    total: usize,
    labels: Vec<String>,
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
        }
    }

    pub fn format(&mut self, event: &MatrixEvent) -> String {
        match event {
            MatrixEvent::Planned {
                total,
                combinations,
                attempts,
                repeat,
                parallel,
            } => {
                self.total = *total;
                self.labels = combinations
                    .iter()
                    .zip(attempts)
                    .map(|(dims, attempt)| {
                        crate::report::with_attempt(&join_pairs(dims), *attempt, *repeat)
                    })
                    .collect();
                let labels = &self.labels.clone();
                let mut out = if *repeat > 1 {
                    let distinct = total / repeat;
                    format!(
                        "Running {distinct} combination{} {repeat} times each, {total} attempts \
                         (parallel: {parallel})",
                        if distinct == 1 { "" } else { "s" }
                    )
                } else {
                    format!(
                        "Running {total} combination{} (parallel: {parallel})",
                        if *total == 1 { "" } else { "s" }
                    )
                };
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
                self.tag_every_line(*index, &self.events.format(event))
            }
            MatrixEvent::CombinationFinished {
                index,
                passed,
                elapsed,
            } => {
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
                    "{} {} {}. No further combination starts",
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
            Event::NamespaceCreated { name, namespace } => {
                format!("{ts}   namespace {name}: {namespace}")
            }
            Event::TaskStarted { task_id } => {
                format!("{ts} [{task_id}] Starting")
            }
            Event::TaskCompleted { task_id } => {
                format!("{ts} [{task_id}] {}", s.green("Done"))
            }
            // `CheckFailed` and `RunFailed` leave the error to this line, and a failed assertion's
            // diff is already printed above it, so the reason is printed once.
            Event::TaskFailed { task_id, error } => {
                let error = sanitize(error);
                let (reason, rest) = error.split_once('\n').unwrap_or((&error, ""));
                format!(
                    "{ts} [{task_id}] {}: {reason}{}",
                    s.red("FAILED"),
                    render_detail(rest, *s)
                )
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
            Event::ValueBound {
                task_id,
                name,
                value,
            } => {
                format!(
                    "{ts} [{task_id}] {} {name}{}",
                    s.cyan("bound "),
                    bound_value(value.as_deref())
                )
            }
            Event::ValueCarried {
                task_id,
                name,
                value,
                from_task,
            } => {
                format!(
                    "{ts} [{task_id}] {} {name}{} from task {from_task}",
                    s.cyan("read  "),
                    bound_value(value.as_deref())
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
            Event::ActingAs {
                task_id,
                account,
                namespace,
                ..
            } => format!(
                "{ts} [{task_id}] {} {account} (ServiceAccount in {namespace})",
                s.cyan("as    ")
            ),
            Event::Patched { task_id, target } => {
                format!("{ts} [{task_id}] {} {target}", s.cyan("patch "))
            }
            Event::RejectionExpected {
                task_id,
                request,
                expected,
            } => {
                let expected = sanitize(&expected.describe());
                match request.split_once(' ').unwrap_or((request, "")) {
                    // Under the `Running:` or `check:` line, which named the command.
                    ("run" | "check", _) => {
                        format!("{ts} [{task_id}]   expecting a rejection with {expected}")
                    }
                    (verb, what) => format!(
                        "{ts} [{task_id}] {} {what}, expecting a rejection with {expected}",
                        s.cyan(&format!("{verb:<6}")),
                    ),
                }
            }
            // Under the request's line. A failure is said again, in full, by the task's failure.
            Event::RejectionAnswered {
                task_id,
                object,
                outcome,
                message,
            } => {
                let message = sanitize(message.as_deref().unwrap_or_default());
                match outcome {
                    RejectionOutcome::Rejected => format!(
                        "{ts} [{task_id}]   {} {message}",
                        s.green("rejected as expected:")
                    ),
                    RejectionOutcome::Accepted => format!(
                        "{ts} [{task_id}]   {} {}, where a rejection was expected",
                        s.red("accepted:"),
                        // An `http:` request's answer, or a command that exited 0.
                        object.as_deref().unwrap_or(if message.is_empty() {
                            "exited 0"
                        } else {
                            &message
                        })
                    ),
                    RejectionOutcome::RejectedOtherwise => format!(
                        "{ts} [{task_id}]   {} {message}",
                        s.red("rejected, with other text:")
                    ),
                }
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
            // The plain formatter already prints each step's own events. A step boundary adds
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
            Event::OperatorsReady {
                task_id,
                release,
                versions,
                elapsed,
            } => format!(
                "{ts} [{task_id}] operators: release {} running ({:.1}s): {}",
                sanitize(release),
                elapsed.as_secs_f64(),
                versions
                    .iter()
                    .map(|(operator, version)| format!("{operator} {version}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Event::OperatorStopped {
                task_id,
                operator,
                namespace,
                deployment,
                replicas,
            } => format!(
                "{ts} [{task_id}] operator: stopped {operator} ({namespace}/{deployment}, \
                 {replicas} → 0 replicas)"
            ),
            Event::OperatorStarted {
                task_id,
                operator,
                namespace,
                deployment,
                replicas,
                restored_after,
                changed,
                waited,
            } => {
                let mut line = match restored_after {
                    Some(outcome) => format!(
                        "{ts} [{task_id}] operator: restored {operator} ({namespace}/{deployment}, \
                         {replicas} {}) after the task {outcome}",
                        if *replicas == 1 {
                            "replica"
                        } else {
                            "replicas"
                        }
                    ),
                    None => format!(
                        "{ts} [{task_id}] operator: started {operator} ({namespace}/{deployment}, \
                         0 → {replicas} replicas)"
                    ),
                };
                if let Some(changed) = changed {
                    let _ = write!(
                        line,
                        ". Something else set spec.replicas to {changed} while it was stopped, \
                         which jig left as it is"
                    );
                }
                if !waited {
                    line.push_str(", without waiting for it to be available");
                }
                line
            }
            // Under the `Running:` or `check:` line, which named the request.
            Event::HttpAnswered {
                task_id,
                control,
                answer,
                ..
            } => {
                let who = if *control { "control: " } else { "" };
                match answer {
                    HttpAnswer::Status { code, .. } => {
                        format!("{ts} [{task_id}]   {who}answered HTTP {code}")
                    }
                    HttpAnswer::NoAnswer { failure, raw } => format!(
                        "{ts} [{task_id}]   {who}no answer: {}{}",
                        sanitize(failure.as_deref().unwrap_or("not one jig has a name for")),
                        s.dim(&format!(" ({})", sanitize(raw)))
                    ),
                }
            }
            // Under the `Running:` or `check:` line, which named the pods.
            Event::LogRead {
                task_id,
                pod,
                container,
                lines,
                cut,
            } => format!(
                "{ts} [{task_id}]   read {}/{}: {lines} lines{}",
                sanitize(pod),
                sanitize(container),
                if *cut {
                    format!(", cut at {}", crate::log::LOG_CAP)
                } else {
                    String::new()
                }
            ),
            // Under the `Running:` or `check:` line, which named the refused command.
            Event::ControlRan {
                task_id,
                command,
                account,
                exit_code,
                stdout,
                stderr,
            } => {
                let who = account
                    .as_deref()
                    .map_or_default(|account| format!(" as {}", sanitize(account)));
                format!(
                    "{ts} [{task_id}]   control{who}: '{}' exited {exit_code}{}",
                    command_headline(command),
                    render_output(stdout, stderr, *s)
                )
            }
            Event::RunStarted { task_id, command } => {
                format!("{ts} [{task_id}] Running: {}", command_headline(command))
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
            // The error is left to the `TaskFailed` line that follows.
            Event::RunFailed {
                task_id,
                stdout,
                stderr,
                ..
            } => {
                format!(
                    "{ts} [{task_id}] Command {}{}",
                    s.red("FAILED"),
                    render_output(stdout, stderr, *s)
                )
            }
            Event::ScenarioCompleted {
                passed,
                cancelled,
                elapsed,
                known_defect,
            } => {
                let elapsed = elapsed.as_secs_f64();
                match known_defect {
                    Some(defect)
                        if defect.verdict == Some(KnownDefectVerdict::ExpectedFailure)
                            && *passed =>
                    {
                        format!(
                            "{ts} Scenario {} ({elapsed:.1}s): known defect {}",
                            s.yellow("FAILED AS EXPECTED"),
                            sanitize(&defect.reference)
                        )
                    }
                    Some(defect) if defect.verdict == Some(KnownDefectVerdict::UnexpectedPass) => {
                        format!(
                            "{ts} Scenario {} ({elapsed:.1}s): {}",
                            s.red("PASSED UNEXPECTEDLY"),
                            unexpected_pass_message(&defect.reference)
                        )
                    }
                    _ => {
                        let status = match (passed, cancelled) {
                            (true, _) => s.green("PASSED"),
                            (false, true) => s.yellow("CANCELLED"),
                            (false, false) => s.red("FAILED"),
                        };
                        format!("{ts} Scenario {status} ({elapsed:.1}s)")
                    }
                }
            }
            Event::CheckStarted { task_id, command } => {
                format!("{ts} [{task_id}] check: {}", command_headline(command))
            }
            Event::CheckPassed {
                task_id,
                command,
                elapsed,
                stdout,
                stderr,
            } => format!(
                "{ts} [{task_id}] check {} after {:.1}s: {}{}",
                s.green("passed"),
                elapsed.as_secs_f64(),
                command_headline(command),
                render_output(stdout, stderr, *s)
            ),
            // The error is left to the `TaskFailed` line that follows.
            Event::CheckFailed {
                task_id,
                command,
                elapsed,
                stdout,
                stderr,
                ..
            } => format!(
                "{ts} [{task_id}] check {} after {:.1}s: {}{}",
                s.red("FAILED"),
                elapsed.as_secs_f64(),
                command_headline(command),
                render_output(stdout, stderr, *s)
            ),
            Event::TaskConditionMet { task_id, condition } => {
                format!("{ts} [{task_id}] running: condition '{condition}' is true")
            }
            Event::Paused { namespaces, failed } => paused(&ts, namespaces, failed),
            Event::NamespaceEmpty => {
                format!("{ts} Nothing was created in the namespace, so it is not kept")
            }
            // A record for `--report-json`. Printed, it would be a line per image on every run.
            Event::PodImages { .. } => String::new(),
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
                remaining,
                ..
            } => {
                let mut line = format!("{ts} Cleanup {}: {error}", s.red("FAILED"));
                if let Some(remaining) = remaining {
                    let lines = crate::report::remaining_lines(remaining, "  ", *s);
                    if !lines.is_empty() {
                        line.push('\n');
                        line.push_str(lines.trim_end());
                    }
                }
                line
            }
            Event::CleanupFailed {
                error,
                terminating: None,
                namespace_gone: true,
                ..
            } => format!("{ts} Cleanup {}: {error}", s.red("FAILED")),
            Event::CleanupFailed {
                error,
                terminating: None,
                namespace_gone: false,
                ..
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

/// What `--pause-on-failure` prints before it asks: what failed, where, and how to look.
fn paused(ts: &str, namespaces: &[String], failed: &[(String, String)]) -> String {
    let mut out = format!("{ts} Paused before teardown");
    for (task_id, error) in failed {
        let first = error.lines().next().unwrap_or_default();
        let _ = write!(out, "\n  failed     {task_id}: {first}");
    }
    for namespace in namespaces {
        let _ = write!(out, "\n  namespace  {namespace}");
    }
    if let Some(namespace) = namespaces.first() {
        let _ = write!(
            out,
            "\n  inspect    kubectl -n {namespace} get all,events\n             \
             kubectl -n {namespace} describe pods\n             \
             kubectl -n {namespace} logs <pod> --all-containers"
        );
    }
    out
}
