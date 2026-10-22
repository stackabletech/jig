//! An NDJSON record per event, for tools rather than people.
//!
//! `--report-json` is a summary written once at the end; this is the stream. One JSON object per
//! line, which `lnav` ingests natively (filtering, timestamps, its SQL mode) and `jq` handles for
//! anything ad-hoc. It is also the substrate a viewer would read: the in-memory failure report is
//! bounded on purpose, whereas a file on disk costs no memory and can keep everything.
//!
//! Written to a path, never to stdout: stdout is a live stream of interleaved combinations, and
//! mixing a machine format into it recreates the parsing problem this exists to remove.

use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
    sync::Mutex,
};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::events::Event;

/// Bumped on any incompatible change, so a consumer can be strict about what it parses.
const SCHEMA: u32 = 1;

#[derive(Debug, Serialize)]
pub struct LogRecord<'a> {
    pub schema: u32,
    /// RFC 3339, which is what lnav and every other log tool expects to find.
    pub ts: String,
    pub case: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub combination: Option<usize>,
    /// snake_case name of the event variant, so a consumer can match on it.
    pub kind: &'static str,
    /// Rough severity, so lnav can colour and filter by level.
    pub level: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u128>,
}

pub struct EventLog {
    writer: Mutex<BufWriter<File>>,
    case: String,
}

impl EventLog {
    pub fn create(path: &Path, case: &str) -> Result<Self> {
        let file = File::create(path)
            .with_context(|| format!("failed to create event log: {}", path.display()))?;
        Ok(Self {
            writer: Mutex::new(BufWriter::new(file)),
            case: case.to_string(),
        })
    }

    /// Append one record. Failures are returned rather than swallowed, but callers generally warn
    /// and carry on: losing the log should not fail a test run.
    pub fn write(&self, combination: Option<usize>, event: &Event) -> Result<()> {
        let record = record_for(&self.case, combination, event);
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("the event log lock was poisoned by an earlier panic"))?;
        serde_json::to_writer(&mut *writer, &record)?;
        writer.write_all(b"\n")?;
        Ok(())
    }

    pub fn flush(&self) {
        if let Ok(mut writer) = self.writer.lock() {
            let _ = writer.flush();
        }
    }
}

fn record_for<'a>(case: &'a str, combination: Option<usize>, event: &Event) -> LogRecord<'a> {
    let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    let mut record = LogRecord {
        schema: SCHEMA,
        ts,
        case,
        combination,
        kind: kind_of(event),
        level: level_of(event),
        task: None,
        message: None,
        resource: None,
        elapsed_ms: None,
    };

    match event {
        Event::ScenarioStarted { namespace, .. } => {
            record.message = Some(namespace.clone());
        }
        Event::TaskStarted { task_id }
        | Event::TaskCompleted { task_id }
        | Event::StepItems { task_id, .. }
        | Event::StepFinished { task_id, .. } => {
            record.task = Some(task_id.clone());
        }
        Event::StepStarted { task_id, label, .. } => {
            record.task = Some(task_id.clone());
            record.message = Some(label.clone());
        }
        Event::HelmInstalling {
            task_id, release, ..
        } => {
            record.task = Some(task_id.clone());
            record.message = Some(release.clone());
        }
        Event::HelmInstalled {
            task_id,
            release,
            elapsed,
        } => {
            record.task = Some(task_id.clone());
            record.message = Some(release.clone());
            record.elapsed_ms = Some(elapsed.as_millis());
        }
        Event::TaskFailed { task_id, error } => {
            record.task = Some(task_id.clone());
            record.message = Some(error.clone());
        }
        Event::TaskSkipped { task_id, reason } | Event::TaskCancelled { task_id, reason } => {
            record.task = Some(task_id.clone());
            record.message = Some(reason.clone());
        }
        Event::VarBound {
            task_id,
            name,
            value,
        } => {
            record.task = Some(task_id.clone());
            record.message = Some(format!("{name}={value}"));
        }
        Event::Holding {
            task_id,
            what,
            window,
        }
        | Event::Held {
            task_id,
            what,
            window,
        } => {
            record.task = Some(task_id.clone());
            record.message = Some(what.clone());
            record.elapsed_ms = Some(window.as_millis());
        }
        Event::ManifestApplying { task_id, path } | Event::ManifestApplied { task_id, path } => {
            record.task = Some(task_id.clone());
            record.message = Some(path.clone());
        }
        Event::AssertionRetrying { task_id, detail } => {
            record.task = Some(task_id.clone());
            record.message = Some(detail.clone());
        }
        Event::Patched { task_id, target } => {
            record.task = Some(task_id.clone());
            record.resource = Some(target.clone());
        }
        Event::Deleted {
            task_id,
            kind,
            names,
            window,
        } => {
            record.task = Some(task_id.clone());
            record.resource = Some(
                names
                    .iter()
                    .map(|name| format!("{kind}/{name}"))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            record.message = window.map(|window| format!("recreated within {window:.0?}"));
        }
        Event::KindWaiting {
            task_id,
            api_version,
            kind,
            limit,
        } => {
            record.task = Some(task_id.clone());
            record.message = Some(format!("{kind} ({api_version}), for at most {limit:.0?}"));
        }
        Event::KindServed {
            task_id,
            api_version,
            kind,
            elapsed,
        } => {
            record.task = Some(task_id.clone());
            record.message = Some(format!("{kind} ({api_version})"));
            record.elapsed_ms = Some(elapsed.as_millis());
        }
        Event::AssertionPolling {
            task_id,
            kind,
            name,
            ..
        } => {
            record.task = Some(task_id.clone());
            record.resource = Some(format!("{kind}/{name}"));
        }
        Event::AssertionMatched {
            task_id,
            kind,
            name,
            elapsed,
        }
        | Event::Recreated {
            task_id,
            kind,
            name,
            elapsed,
        } => {
            record.task = Some(task_id.clone());
            record.resource = Some(format!("{kind}/{name}"));
            record.elapsed_ms = Some(elapsed.as_millis());
        }
        Event::AssertionFailed {
            task_id,
            kind,
            name,
            diff,
        } => {
            record.task = Some(task_id.clone());
            record.resource = Some(format!("{kind}/{name}"));
            record.message = Some(diff.clone());
        }
        Event::RunStarted { task_id, command } | Event::AssertStarted { task_id, command } => {
            record.task = Some(task_id.clone());
            record.message = Some(command.clone());
        }
        Event::RunCompleted {
            task_id,
            exit_code,
            stdout,
            stderr,
        } => {
            record.task = Some(task_id.clone());
            record.message = Some(format!("exit {exit_code}{}", joined(stdout, stderr)));
        }
        Event::RunFailed {
            task_id,
            error,
            stdout,
            stderr,
        } => {
            record.task = Some(task_id.clone());
            record.message = Some(format!("{error}{}", joined(stdout, stderr)));
        }
        Event::AssertPassed {
            task_id,
            command,
            elapsed,
            ..
        } => {
            record.task = Some(task_id.clone());
            record.message = Some(command.clone());
            record.elapsed_ms = Some(elapsed.as_millis());
        }
        Event::AssertFailed {
            task_id,
            error,
            elapsed,
            stdout,
            stderr,
            ..
        } => {
            record.task = Some(task_id.clone());
            record.message = Some(format!("{error}{}", joined(stdout, stderr)));
            record.elapsed_ms = Some(elapsed.as_millis());
        }
        Event::ScenarioCompleted {
            passed,
            cancelled,
            elapsed,
        } => {
            let outcome = match (passed, cancelled) {
                (true, _) => "passed",
                (false, true) => "cancelled",
                (false, false) => "failed",
            };
            record.message = Some(outcome.to_string());
            record.elapsed_ms = Some(elapsed.as_millis());
        }
        Event::CleanupFailed { error, .. } => {
            record.message = Some(error.clone());
        }
        Event::CleanupWarning { message } => {
            record.message = Some(message.clone());
        }
        Event::CleanupCompleted { elapsed } => {
            record.elapsed_ms = Some(elapsed.as_millis());
        }
        Event::TaskConditionMet { task_id, condition } => {
            record.task = Some(task_id.clone());
            record.message = Some(format!("condition '{condition}' is true"));
        }
        Event::StateDumpStarted { path } => {
            record.message = Some(path.clone());
        }
        Event::StateDumped {
            path,
            elapsed,
            problems,
        } => {
            let mut message = path.clone().unwrap_or_default();
            for problem in problems {
                message.push('\n');
                message.push_str(problem);
            }
            record.message = Some(message);
            record.elapsed_ms = Some(elapsed.as_millis());
        }
        Event::NamespaceEmpty | Event::CleanupStarted => {}
    }

    record
}

fn joined(stdout: &str, stderr: &str) -> String {
    let combined = [stdout.trim(), stderr.trim()]
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if combined.is_empty() {
        String::new()
    } else {
        format!("\n{combined}")
    }
}

fn kind_of(event: &Event) -> &'static str {
    match event {
        Event::ScenarioStarted { .. } => "scenario_started",
        Event::ScenarioCompleted { .. } => "scenario_completed",
        Event::TaskStarted { .. } => "task_started",
        Event::TaskCompleted { .. } => "task_completed",
        Event::TaskFailed { .. } => "task_failed",
        Event::TaskSkipped { .. } => "task_skipped",
        Event::TaskCancelled { .. } => "task_cancelled",
        Event::StepStarted { .. } => "step_started",
        Event::StepItems { .. } => "step_items",
        Event::StepFinished { .. } => "step_finished",
        Event::HelmInstalling { .. } => "helm_installing",
        Event::HelmInstalled { .. } => "helm_installed",
        Event::ManifestApplying { .. } => "manifest_applying",
        Event::ManifestApplied { .. } => "manifest_applied",
        Event::AssertionRetrying { .. } => "assertion_retrying",
        Event::Patched { .. } => "patched",
        Event::Deleted { .. } => "deleted",
        Event::Recreated { .. } => "recreated",
        Event::KindWaiting { .. } => "kind_waiting",
        Event::KindServed { .. } => "kind_served",
        Event::AssertionPolling { .. } => "assertion_polling",
        Event::AssertionMatched { .. } => "assertion_matched",
        Event::VarBound { .. } => "var_bound",
        Event::Holding { .. } => "holding",
        Event::Held { .. } => "held",
        Event::AssertionFailed { .. } => "assertion_failed",
        Event::RunStarted { .. } => "run_started",
        Event::RunCompleted { .. } => "run_completed",
        Event::RunFailed { .. } => "run_failed",
        Event::AssertStarted { .. } => "assert_started",
        Event::AssertPassed { .. } => "assert_passed",
        Event::AssertFailed { .. } => "assert_failed",
        Event::NamespaceEmpty => "namespace_empty",
        Event::StateDumpStarted { .. } => "state_dump_started",
        Event::StateDumped { .. } => "state_dumped",
        Event::CleanupStarted => "cleanup_started",
        Event::TaskConditionMet { .. } => "task_condition_met",
        Event::CleanupCompleted { .. } => "cleanup_completed",
        Event::CleanupFailed { .. } => "cleanup_failed",
        Event::CleanupWarning { .. } => "cleanup_warning",
    }
}

fn level_of(event: &Event) -> &'static str {
    match event {
        Event::TaskFailed { .. }
        | Event::AssertionFailed { .. }
        | Event::RunFailed { .. }
        | Event::AssertFailed { .. }
        | Event::CleanupFailed { .. } => "error",
        Event::TaskSkipped { .. } | Event::TaskCancelled { .. } | Event::CleanupWarning { .. } => {
            "warning"
        }
        Event::StateDumped { problems, .. } if !problems.is_empty() => "warning",
        _ => "info",
    }
}
