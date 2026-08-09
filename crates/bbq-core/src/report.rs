//! What happened, kept for the end of the run.
//!
//! The streaming output answers "what is happening now". This answers "what went wrong", which is
//! a different question and needs different data: the shape of the DAG, where in it a combination
//! died, and enough surrounding output to act on — for every failed combination, after they have
//! all finished interleaving.
//!
//! Retention is per task and outcome-aware, rather than a global byte cap. A global cap is what
//! makes `docker buildx` lose the part you needed: it evicts oldest-first across the whole build,
//! so a long successful step can push out the failure you are looking for. Here:
//!
//! * the in-flight task keeps everything — it is the one that might fail next,
//! * a task that passes drops its detail (unless `verbose`), because nobody reads it,
//! * a failed task is frozen and never evicted,
//! * only a single task's output can grow unbounded, and that is capped head+tail with an
//!   explicit count of what was dropped. Never silently.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::events::Event;
use crate::style::Style;

/// Lines kept from the head and tail of one task, with the middle elided if it grows too big.
#[derive(Debug, Default, Clone)]
pub struct BoundedLog {
    head: Vec<String>,
    tail: std::collections::VecDeque<String>,
    elided: usize,
}

impl BoundedLog {
    const HEAD: usize = 20;
    const TAIL: usize = 60;

    pub fn push(&mut self, line: String) {
        if self.head.len() < Self::HEAD {
            self.head.push(line);
            return;
        }
        self.tail.push_back(line);
        if self.tail.len() > Self::TAIL {
            self.tail.pop_front();
            self.elided += 1;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.head.is_empty() && self.tail.is_empty()
    }

    pub fn elided(&self) -> usize {
        self.elided
    }

    /// Head, then an explicit marker for anything dropped, then tail.
    pub fn lines(&self) -> Vec<String> {
        let mut out = self.head.clone();
        if self.elided > 0 {
            out.push(format!("... {} lines elided ...", self.elided));
        }
        out.extend(self.tail.iter().cloned());
        out
    }

    fn clear(&mut self) {
        self.head.clear();
        self.tail.clear();
        self.elided = 0;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOutcome {
    Running,
    Passed,
    Failed(String),
    Skipped(String),
}

#[derive(Debug, Clone)]
pub struct TaskRecord {
    pub id: String,
    pub outcome: TaskOutcome,
    pub log: BoundedLog,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CombinationOutcome {
    Running,
    Passed,
    Failed,
}

#[derive(Debug, Clone)]
pub struct CombinationReport {
    pub index: usize,
    pub dimensions: Vec<(String, String)>,
    pub namespace: Option<String>,
    pub tasks: Vec<TaskRecord>,
    pub outcome: CombinationOutcome,
    pub elapsed: Option<Duration>,
}

impl CombinationReport {
    pub fn label(&self) -> String {
        self.dimensions
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn failed_task(&self) -> Option<&TaskRecord> {
        self.tasks
            .iter()
            .find(|task| matches!(task.outcome, TaskOutcome::Failed(_)))
    }
}

pub struct RunReport {
    case: String,
    verbose: bool,
    combinations: BTreeMap<usize, CombinationReport>,
}

impl RunReport {
    pub fn new(case: &str, verbose: bool) -> Self {
        Self {
            case: case.to_string(),
            verbose,
            combinations: BTreeMap::new(),
        }
    }

    pub fn plan(&mut self, index: usize, dimensions: Vec<(String, String)>) {
        self.combinations.insert(
            index,
            CombinationReport {
                index,
                dimensions,
                namespace: None,
                tasks: Vec::new(),
                outcome: CombinationOutcome::Running,
                elapsed: None,
            },
        );
    }

    pub fn observe(&mut self, index: usize, event: &Event) {
        let entry = self.combinations.entry(index).or_insert(CombinationReport {
            index,
            dimensions: Vec::new(),
            namespace: None,
            tasks: Vec::new(),
            outcome: CombinationOutcome::Running,
            elapsed: None,
        });

        match event {
            Event::ScenarioStarted { namespace, .. } => {
                entry.namespace = Some(namespace.clone());
            }
            Event::TaskStarted { task_id } => {
                entry.tasks.push(TaskRecord {
                    id: task_id.clone(),
                    outcome: TaskOutcome::Running,
                    log: BoundedLog::default(),
                });
            }
            Event::TaskCompleted { task_id } => {
                if let Some(task) = find_task(entry, task_id) {
                    task.outcome = TaskOutcome::Passed;
                    // Nobody reads a passing task's output. Keeping it is what forces a global cap.
                    if !self.verbose {
                        task.log.clear();
                    }
                }
            }
            Event::TaskFailed { task_id, error } => {
                if let Some(task) = find_task(entry, task_id) {
                    task.outcome = TaskOutcome::Failed(error.clone());
                }
                entry.outcome = CombinationOutcome::Failed;
            }
            Event::TaskSkipped { task_id, reason } => {
                entry.tasks.push(TaskRecord {
                    id: task_id.clone(),
                    outcome: TaskOutcome::Skipped(reason.clone()),
                    log: BoundedLog::default(),
                });
            }
            other => {
                if let Some(line) = detail_line(other) {
                    if let Some(task) = entry.tasks.last_mut() {
                        task.log.push(line);
                    }
                }
            }
        }
    }

    pub fn finish(&mut self, index: usize, passed: bool, elapsed: Duration) {
        if let Some(entry) = self.combinations.get_mut(&index) {
            entry.elapsed = Some(elapsed);
            entry.outcome = if passed {
                CombinationOutcome::Passed
            } else {
                CombinationOutcome::Failed
            };
        }
    }

    pub fn failures(&self) -> Vec<&CombinationReport> {
        self.combinations
            .values()
            .filter(|c| c.outcome == CombinationOutcome::Failed)
            .collect()
    }

    /// The full report for every failed combination. Empty when everything passed.
    pub fn render(&self, style: &Style, namespace_kept: bool) -> String {
        let failures = self.failures();
        if failures.is_empty() {
            return String::new();
        }

        let total = self.combinations.len();
        let mut out = String::new();

        for combination in failures {
            out.push('\n');
            out.push_str(&style.red(&format!(
                "━━━ [{}/{}] FAILED ━━━ {} ━━━\n",
                combination.index + 1,
                total,
                combination.label()
            )));
            out.push('\n');
            out.push_str(&self.render_timeline(combination, style));

            if let Some(task) = combination.failed_task() {
                if let TaskOutcome::Failed(error) = &task.outcome {
                    out.push_str(&format!("\n  {}\n", style.bold(&format!("{}:", task.id))));
                    for line in error.lines() {
                        out.push_str(&format!("  {line}\n"));
                    }
                }

                if !task.log.is_empty() {
                    out.push_str(&format!("\n  {}\n", style.dim("output before failure:")));
                    for line in task.log.lines() {
                        out.push_str(&format!("    {line}\n"));
                    }
                }
            }

            out.push_str(&self.render_footer(combination, style, namespace_kept));
        }

        out
    }

    fn render_timeline(&self, combination: &CombinationReport, style: &Style) -> String {
        let mut out = String::new();
        for task in &combination.tasks {
            let line = match &task.outcome {
                TaskOutcome::Passed => format!("  {} {}", style.green("✔"), task.id),
                TaskOutcome::Running => format!("  {} {}", style.yellow("…"), task.id),
                TaskOutcome::Failed(_) => format!(
                    "  {} {}   {}",
                    style.red("✖"),
                    task.id,
                    style.red("← failed here")
                ),
                TaskOutcome::Skipped(reason) => format!(
                    "  {} {}   {}",
                    style.dim("○"),
                    task.id,
                    style.dim(&format!("skipped: {reason}"))
                ),
            };
            out.push_str(&line);
            out.push('\n');
        }
        out
    }

    fn render_footer(
        &self,
        combination: &CombinationReport,
        style: &Style,
        namespace_kept: bool,
    ) -> String {
        let mut out = String::new();

        if let Some(namespace) = &combination.namespace {
            let note = if namespace_kept {
                format!("{namespace}  (kept — kubectl delete ns {namespace})")
            } else {
                format!("{namespace}  (deleted — rerun with --cleanup=on-success to keep it)")
            };
            out.push_str(&format!("\n  {}  {note}\n", style.dim("namespace")));
        }

        // Re-running one combination out of N is otherwise a matter of working out which --set
        // flags reproduce it.
        let sets = combination
            .dimensions
            .iter()
            .map(|(k, v)| format!(" --set {k}={v}"))
            .collect::<String>();
        out.push_str(&format!(
            "  {}  bbq run --case {}{sets}\n",
            style.dim("reproduce"),
            self.case
        ));

        out
    }
}

fn find_task<'a>(entry: &'a mut CombinationReport, task_id: &str) -> Option<&'a mut TaskRecord> {
    entry.tasks.iter_mut().rev().find(|t| t.id == task_id)
}

/// The events worth keeping as failure context. Bookkeeping events are noise in a report.
fn detail_line(event: &Event) -> Option<String> {
    match event {
        // The rendered diff already names the resource.
        Event::AssertionFailed { diff, .. } => Some(diff.trim_end().to_string()),
        Event::RunStarted { command, .. } => {
            Some(format!("$ {}", command.lines().next().unwrap_or(command)))
        }
        Event::RunCompleted { stdout, stderr, .. } | Event::RunFailed { stdout, stderr, .. } => {
            let mut lines = Vec::new();
            for (label, stream) in [("out", stdout), ("err", stderr)] {
                for line in stream.lines().filter(|l| !l.trim().is_empty()) {
                    lines.push(format!("{label} | {line}"));
                }
            }
            (!lines.is_empty()).then(|| lines.join("\n"))
        }
        Event::AssertStarted { command, .. } => Some(format!(
            "assert: {}",
            command.lines().next().unwrap_or(command)
        )),
        Event::AssertFailed { stdout, stderr, .. } => {
            let mut lines = Vec::new();
            for (label, stream) in [("out", stdout), ("err", stderr)] {
                for line in stream.lines().filter(|l| !l.trim().is_empty()) {
                    lines.push(format!("{label} | {line}"));
                }
            }
            (!lines.is_empty()).then(|| lines.join("\n"))
        }
        _ => None,
    }
}
