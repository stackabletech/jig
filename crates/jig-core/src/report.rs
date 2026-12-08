//! What happened, kept for the end of the run.
//!
//! Retention is per task and outcome-aware, not a global byte cap, so a long successful step cannot
//! evict the failure being looked for:
//!
//! * the running task keeps everything,
//! * a task that passes drops its detail unless `verbose`,
//! * a failed task is frozen and never evicted,
//! * one task's output can grow unbounded, capped head+tail with a count of what was dropped.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use k8s_openapi::jiff::Timestamp;
use serde::Serialize;

use crate::{
    config::CommandLineValues,
    events::{Event, KnownDefectOutcome, KnownDefectVerdict, StepOutcome},
    reactor::{NamespaceCondition, Remaining},
    style::Style,
};

/// Where a retained entry came from. The report colours assertion diffs by their leading `-`/`+`,
/// and must not do the same to captured command output: a shell line beginning with a dash is
/// ordinary text, not a removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    Diff,
    Output,
}

/// Entries kept from the head and tail of one task, with the middle elided if it grows too big.
#[derive(Debug, Default, Clone)]
pub struct BoundedLog {
    head: Vec<(Detail, String)>,
    tail: std::collections::VecDeque<(Detail, String)>,
    elided: usize,
}

impl BoundedLog {
    const HEAD: usize = 20;
    const TAIL: usize = 60;

    pub fn push(&mut self, kind: Detail, entry: String) {
        if self.head.len() < Self::HEAD {
            self.head.push((kind, entry));
            return;
        }
        self.tail.push_back((kind, entry));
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
    ///
    /// Entries, not lines: one entry is one event's detail, and an assertion diff is many lines.
    pub fn entries(&self) -> Vec<(Detail, String)> {
        let mut out = self.head.clone();
        if self.elided > 0 {
            out.push((
                Detail::Output,
                format!("... {} events elided ...", self.elided),
            ));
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
    /// Stopped by an interrupt, carrying what it was doing.
    Cancelled(String),
}

#[derive(Debug, Clone)]
pub struct TaskRecord {
    pub id: String,
    pub outcome: TaskOutcome,
    pub log: BoundedLog,
    /// Each request a `rejected:` step sent, in order. Kept for a passed task too, since each one
    /// is a claim the run made.
    pub rejections: Vec<RejectionSummary>,
    /// Each step that ran with `as:`, by its index, with the account as written.
    pub service_accounts: Vec<StepAccount>,
    /// Each step that started, in the order it did.
    pub steps: Vec<StepRecord>,
    /// The index of the step running or last run, for the `as` of a rejection.
    step: Option<usize>,
}

/// When a step started and ended, as the report saw the events.
#[derive(Debug, Clone)]
pub struct StepRecord {
    /// From 0, as `--otlp` counts steps.
    pub index: usize,
    pub label: String,
    /// The wall clock, to say when. The duration comes from `started_monotonic`, so a clock step
    /// during the step cannot make it negative.
    pub started: Timestamp,
    pub started_monotonic: Instant,
    /// How long it took, and how it ended. `None` while it runs, and for a step an interrupted
    /// run left without an outcome.
    pub finished: Option<(Duration, StepOutcome)>,
}

/// A step that ran as a ServiceAccount.
#[derive(Debug, Clone, Serialize)]
pub struct StepAccount {
    /// From 0, as `--otlp` counts steps.
    pub step: usize,
    /// As `as:` writes it.
    pub service_account: String,
}

/// A request a `rejected:` step sent, and how the API server answered it or the command exited.
#[derive(Debug, Clone, Serialize)]
pub struct RejectionSummary {
    /// `apply <path>`, `patch Kind/name`, or `run`/`check` and the command's first line.
    pub request: String,
    /// As [`crate::config::Refusal::declared`] puts it.
    pub expected: String,
    /// `rejected`, `accepted` or `rejected-otherwise`. `None` when no answer came, as when the
    /// request or the command timed out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<&'static str>,
    /// What the API server said when it refused, or for a command the line with the text, or how
    /// it exited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The ServiceAccount the request was made as, from the step's `as:`.
    #[serde(rename = "as", skip_serializing_if = "Option::is_none")]
    pub service_account: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CombinationOutcome {
    Running,

    Passed,

    /// A task failed, so the combination reached a verdict and the verdict was no.
    Failed,

    /// The combination never reached a verdict: something outside the tasks failed, so there is no
    /// failed task to point at and the error is carried here instead.
    Errored(String),

    /// Never ran to completion: abandoned by fail-fast, or by an interrupt. Distinct from
    /// `Failed` because nothing was tested, and from `Running` because nothing more will happen.
    Skipped(String),

    /// A task failed in a combination the case's `known_defect:` covers. Counts as passed.
    ExpectedFailure,

    /// Every task passed in a combination the case's `known_defect:` covers. Counts as failed.
    UnexpectedPass,
}

impl CombinationOutcome {
    /// Failed, errored or passed unexpectedly: the outcomes the failure report and the closing
    /// table spell out.
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Failed | Self::Errored(_) | Self::UnexpectedPass)
    }

    /// Every task passed, or failed as the case's `known_defect:` expects, so teardown treats it as
    /// a pass.
    fn torn_down_as_passed(&self) -> bool {
        matches!(
            self,
            Self::Passed | Self::ExpectedFailure | Self::UnexpectedPass
        )
    }

    /// The name `--report-json` uses.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Errored(_) => "errored",
            Self::Skipped(_) => "skipped",
            Self::Running => "running",
            Self::ExpectedFailure => "expected_failure",
            Self::UnexpectedPass => "unexpected_pass",
        }
    }
}

/// How a combination's teardown ended.
#[derive(Debug, Clone)]
enum Teardown {
    /// Not run, or not finished yet: `--cleanup never`, a kept failure, or an interrupt.
    NotRun,
    Completed,
    /// Failed before it deleted the namespace, so the namespace is there and nothing deletes it.
    FailedBeforeDelete,
    /// Deleted the namespace, then failed removing the case's operators.
    FailedAfterDelete,
    /// Deleted the namespace, which was still there, held by these conditions, with these objects
    /// in it.
    Terminating {
        conditions: Vec<NamespaceCondition>,
        remaining: Remaining,
    },
}

#[derive(Debug, Clone)]
pub struct CombinationReport {
    pub index: usize,
    pub dimensions: Vec<(String, String)>,
    pub namespace: Option<String>,
    /// The case's `namespaces:` that were created, by the name it declares, in declaration order.
    /// Kept and deleted together with `namespace`.
    pub namespaces: Vec<(String, String)>,
    pub tasks: Vec<TaskRecord>,
    pub outcome: CombinationOutcome,
    pub elapsed: Option<Duration>,
    /// The namespace was found empty after a failure and torn down, so it is not kept.
    pub namespace_deleted_empty: bool,
    namespace_found_empty: bool,
    teardown: Teardown,
    /// Where `--dump-dir` wrote the namespace's state.
    pub state_dump: Option<String>,
    /// What teardown could not do and carried on past. Whatever it names may be on the cluster.
    pub cleanup_warnings: Vec<String>,
    /// Why teardown failed. A combination whose every task passed and that failed anyway failed
    /// here, under `teardown: must_succeed`.
    pub teardown_error: Option<String>,
    /// Dimension to the custom image `--image` gave it.
    pub(crate) custom_images: BTreeMap<String, String>,
    /// What the pods ran, from `Event::PodImages`.
    pod_images: BTreeMap<String, BTreeSet<String>>,
    /// Which attempt of its combination this is, under `--repeat` above 1.
    pub attempt: Option<Attempt>,
    /// `--pause-on-failure` stopped before its teardown, so a teardown that never ran was the
    /// answer at the prompt, whatever the cleanup mode.
    paused: bool,
    /// The case's `known_defect:` covered the combination and it reached a verdict.
    pub known_defect: Option<KnownDefectOutcome>,
}

/// One run of a combination that `--repeat` runs several times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    /// From 1.
    pub number: usize,
    pub of: usize,
}

/// `label` with the attempt appended when the combination runs more than once, because two rows
/// with the same dimension values otherwise read as a duplicate.
pub fn with_attempt(label: &str, attempt: usize, repeat: usize) -> String {
    match (repeat > 1, label.is_empty()) {
        (false, _) => label.to_string(),
        (true, true) => format!("attempt {attempt}/{repeat}"),
        (true, false) => format!("{label}, attempt {attempt}/{repeat}"),
    }
}

impl CombinationReport {
    /// `namespace` and the case's other namespaces, separated by spaces, as one `kubectl get ns`
    /// or `kubectl delete ns` takes them.
    pub fn every_namespace(&self, namespace: &str) -> String {
        std::iter::once(namespace)
            .chain(self.namespaces.iter().map(|(_, full)| full.as_str()))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// A combination that has not started.
    fn new(
        index: usize,
        dimensions: Vec<(String, String)>,
        custom_images: BTreeMap<String, String>,
    ) -> Self {
        Self {
            index,
            dimensions,
            namespace: None,
            namespaces: Vec::new(),
            tasks: Vec::new(),
            outcome: CombinationOutcome::Running,
            elapsed: None,
            namespace_deleted_empty: false,
            namespace_found_empty: false,
            teardown: Teardown::NotRun,
            state_dump: None,
            cleanup_warnings: Vec::new(),
            teardown_error: None,
            custom_images,
            pod_images: BTreeMap::new(),
            attempt: None,
            paused: false,
            known_defect: None,
        }
    }

    /// The dimension values, with a dimension given a custom image marked, because the version
    /// alone reads as the released image, and the attempt under `--repeat`.
    pub fn label(&self) -> String {
        let label = self
            .dimensions
            .iter()
            .map(|(name, value)| {
                if self.custom_images.contains_key(name) {
                    format!("{name}={value} (custom image)")
                } else {
                    format!("{name}={value}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        match self.attempt {
            Some(attempt) => with_attempt(&label, attempt.number, attempt.of),
            None => label,
        }
    }

    /// A combination that passed and whose namespace is still there: `--cleanup never`, or a
    /// teardown that failed, possibly after deleting it.
    pub(crate) fn passed_and_left(&self) -> bool {
        self.outcome.torn_down_as_passed()
            && self.namespace.is_some()
            && !matches!(self.teardown, Teardown::Completed)
    }

    /// Teardown ran and failed before it deleted the namespace, so the namespace is there whatever
    /// the cleanup mode.
    fn teardown_left_it(&self) -> bool {
        matches!(self.teardown, Teardown::FailedBeforeDelete) && self.namespace.is_some()
    }

    /// The interrupt stopped the combination and teardown did not run: `--cleanup never`, or a task
    /// that failed before the signal under `on-success`.
    fn interrupted_and_left(&self) -> bool {
        matches!(self.outcome, CombinationOutcome::Skipped(_))
            && matches!(self.teardown, Teardown::NotRun)
            && self.namespace.is_some()
    }

    /// Kept at a `--pause-on-failure` prompt, which skips the teardown the cleanup mode would run.
    fn kept_at_pause(&self) -> bool {
        self.paused && matches!(self.teardown, Teardown::NotRun) && self.namespace.is_some()
    }

    /// A combination that passed and whose namespace is still there and not being deleted.
    fn passed_and_kept(&self) -> bool {
        self.passed_and_left() && self.terminating().is_none()
    }

    /// The namespace is still there and nothing is deleting it. `namespace_kept` is whether the
    /// cleanup mode keeps a failed combination's namespace.
    ///
    /// A failed combination keeps its namespace only if something was created in it. An errored one
    /// counts: whatever failed happened outside the tasks, so teardown may not have run at all, and
    /// pointing the reader at a namespace that is gone beats leaving one they never look for.
    pub(crate) fn kept(&self, namespace_kept: bool) -> bool {
        self.passed_and_kept()
            || self.teardown_left_it()
            || self.interrupted_and_left()
            || self.kept_at_pause()
            || (namespace_kept
                && !self.namespace_deleted_empty
                && self.terminating().is_none()
                && !matches!(self.teardown, Teardown::FailedAfterDelete)
                && self.outcome.is_failure()
                && !self.outcome.torn_down_as_passed())
    }

    /// The conditions holding the namespace, when teardown deleted it and it was still there.
    pub(crate) fn terminating(&self) -> Option<&[NamespaceCondition]> {
        match &self.teardown {
            Teardown::Terminating { conditions, .. } => Some(conditions),
            _ => None,
        }
    }

    /// What was still in the namespace, when teardown deleted it and it was still there.
    pub(crate) fn remaining(&self) -> Option<&Remaining> {
        match &self.teardown {
            Teardown::Terminating { remaining, .. } => Some(remaining),
            _ => None,
        }
    }

    pub fn failed_task(&self) -> Option<&TaskRecord> {
        self.failed_tasks().next()
    }

    /// The teardown error, when the combination failed with every task passed, so teardown is what
    /// failed it.
    pub(crate) fn failed_by_teardown(&self) -> Option<&str> {
        if self.outcome == CombinationOutcome::Failed && self.failed_task().is_none() {
            self.teardown_error.as_deref()
        } else {
            None
        }
    }

    /// Every failed task, not only the first.
    ///
    /// A DAG fans out, so two tasks with no dependency between them can both fail in one
    /// combination. Reporting one of them presents the other's absence as "it did not fail".
    pub fn failed_tasks(&self) -> impl Iterator<Item = &TaskRecord> {
        self.tasks
            .iter()
            .filter(|task| matches!(task.outcome, TaskOutcome::Failed(_)))
    }
}

pub struct RunReport {
    pub(crate) case: String,
    test_directory: PathBuf,
    test_directory_given: bool,
    verbose: bool,
    pub(crate) command_line: CommandLineValues,
    /// `--config` as given, when it was.
    config: Option<PathBuf>,
    fact_flags: String,
    max_timeout: Option<Duration>,
    pub(crate) combinations: BTreeMap<usize, CombinationReport>,
}

impl RunReport {
    pub fn new(case: &str, test_directory: &Path, verbose: bool) -> Self {
        Self {
            case: case.to_string(),
            test_directory: test_directory.to_path_buf(),
            test_directory_given: false,
            verbose,
            command_line: CommandLineValues::default(),
            config: None,
            fact_flags: String::new(),
            max_timeout: None,
            combinations: BTreeMap::new(),
        }
    }

    /// Puts the `--add`, `--image` and const `--set` flags into every reproduce command, and lists
    /// what they supplied under each combination in the JSON report. `command_line` must be the
    /// case's own, from [`crate::config::RunConfig::command_line_for`].
    #[must_use]
    pub fn with_command_line(mut self, command_line: &CommandLineValues) -> Self {
        self.command_line = command_line.clone();
        self
    }

    /// Puts `--test-directory` into every reproduce command when the run was given one. A run
    /// that found its test directory by searching leaves it out, because the same search from the
    /// same directory finds it again.
    #[must_use]
    pub fn with_test_directory_given(mut self, given: bool) -> Self {
        self.test_directory_given = given;
        self
    }

    /// Puts `--config` into every reproduce command, since another config runs something else.
    #[must_use]
    pub fn with_config(mut self, config: Option<&Path>) -> Self {
        self.config = config.map(Path::to_path_buf);
        self
    }

    /// Puts the `--fact` flags that overrode a fact into every reproduce command.
    #[must_use]
    pub fn with_facts(mut self, facts: &crate::facts::ClusterFacts) -> Self {
        self.fact_flags = facts.override_flags();
        self
    }

    /// Puts `--max-timeout` into every reproduce command when the run was given one, because a
    /// reproduce reruns the same run and a deliberately broken one would otherwise wait out every
    /// deadline.
    #[must_use]
    pub fn with_max_timeout(mut self, max_timeout: Option<Duration>) -> Self {
        self.max_timeout = max_timeout;
        self
    }

    pub fn plan(&mut self, index: usize, dimensions: Vec<(String, String)>) {
        let custom_images = self.command_line.images_for(&dimensions);
        self.combinations.insert(
            index,
            CombinationReport::new(index, dimensions, custom_images),
        );
    }

    /// Marks `index` as attempt `number` of `of`, for a combination `--repeat` runs more than once.
    /// Nothing for `of` of 1, so a run without `--repeat` reports no attempt at all.
    pub fn set_attempt(&mut self, index: usize, number: usize, of: usize) {
        if of > 1
            && let Some(entry) = self.combinations.get_mut(&index)
        {
            entry.attempt = Some(Attempt { number, of });
        }
    }

    /// Records `event` as arriving now, which is when a step it starts or ends is timed from.
    pub fn observe(&mut self, index: usize, event: &Event) {
        self.observe_at(index, event, Timestamp::now(), Instant::now());
    }

    /// [`Self::observe`] with the time the event arrived given, as the wall clock and the
    /// monotonic clock read it.
    pub fn observe_at(&mut self, index: usize, event: &Event, wall: Timestamp, monotonic: Instant) {
        let entry = self
            .combinations
            .entry(index)
            .or_insert_with(|| CombinationReport::new(index, Vec::new(), BTreeMap::new()));

        match event {
            Event::ScenarioStarted { namespace, .. } => {
                entry.namespace = Some(namespace.clone());
            }
            Event::NamespaceCreated { name, namespace } => {
                entry.namespaces.push((name.clone(), namespace.clone()));
            }
            Event::NamespaceEmpty => entry.namespace_found_empty = true,
            Event::Paused { .. } => entry.paused = true,
            Event::PodImages { images } => entry.pod_images.clone_from(images),
            Event::StateDumped { path, .. } => entry.state_dump.clone_from(path),
            // Only a teardown that finished deleted it. One that failed leaves it there.
            Event::CleanupCompleted { .. } => {
                entry.teardown = Teardown::Completed;
                entry.namespace_deleted_empty = entry.namespace_found_empty;
            }
            // Sanitized because it quotes the API server or helm.
            Event::CleanupWarning { message } => {
                entry
                    .cleanup_warnings
                    .push(crate::output::sanitize(message));
            }
            Event::CleanupFailed {
                error,
                terminating,
                remaining,
                namespace_gone,
            } => {
                entry.teardown_error = Some(crate::output::sanitize(error));
                entry.teardown = match terminating {
                    Some(conditions) => Teardown::Terminating {
                        conditions: conditions.clone(),
                        remaining: remaining.clone().unwrap_or_default(),
                    },
                    None if *namespace_gone => Teardown::FailedAfterDelete,
                    None => Teardown::FailedBeforeDelete,
                };
            }
            Event::TaskStarted { task_id } => {
                entry.tasks.push(TaskRecord {
                    id: task_id.clone(),
                    outcome: TaskOutcome::Running,
                    log: BoundedLog::default(),
                    rejections: Vec::new(),
                    service_accounts: Vec::new(),
                    steps: Vec::new(),
                    step: None,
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
                // Sanitized where it is stored rather than where it is printed: a failed `run:`
                // step quotes its own stderr in this error, and it leaves here for
                // both the rendered report and the JSON one.
                if let Some(task) = find_task(entry, task_id) {
                    task.outcome = TaskOutcome::Failed(crate::output::sanitize(error));
                }
                entry.outcome = CombinationOutcome::Failed;
            }
            Event::RejectionExpected {
                task_id,
                request,
                expected,
            } => {
                if let Some(task) = find_task(entry, task_id) {
                    let service_account = task
                        .service_accounts
                        .last()
                        .filter(|account| Some(account.step) == task.step)
                        .map(|account| account.service_account.clone());
                    task.rejections.push(RejectionSummary {
                        request: request.clone(),
                        expected: crate::output::sanitize(&expected.declared()),
                        outcome: None,
                        message: None,
                        service_account,
                    });
                }
            }
            Event::StepStarted {
                task_id,
                index,
                label,
            } => {
                if let Some(task) = find_task(entry, task_id) {
                    task.step = Some(*index);
                    task.steps.push(StepRecord {
                        index: *index,
                        label: crate::output::sanitize(label),
                        started: wall,
                        started_monotonic: monotonic,
                        finished: None,
                    });
                }
            }
            Event::StepFinished {
                task_id,
                index,
                outcome,
            } => {
                if let Some(step) = find_task(entry, task_id)
                    .and_then(|task| task.steps.iter_mut().rev().find(|s| s.index == *index))
                {
                    step.finished = Some((
                        monotonic.saturating_duration_since(step.started_monotonic),
                        *outcome,
                    ));
                }
            }
            Event::ActingAs {
                task_id,
                index,
                account,
                ..
            } => {
                if let Some(task) = find_task(entry, task_id) {
                    task.service_accounts.push(StepAccount {
                        step: *index,
                        service_account: account.clone(),
                    });
                    task.log.push(Detail::Output, format!("as {account}"));
                }
            }
            // Sanitized because it quotes the API server.
            Event::RejectionAnswered {
                task_id,
                outcome,
                message,
                ..
            } => {
                if let Some(rejection) =
                    find_task(entry, task_id).and_then(|task| task.rejections.last_mut())
                {
                    rejection.outcome = Some(outcome.as_str());
                    rejection.message = message.as_deref().map(crate::output::sanitize);
                }
            }
            Event::TaskSkipped { task_id, reason } => {
                entry.tasks.push(TaskRecord {
                    id: task_id.clone(),
                    outcome: TaskOutcome::Skipped(reason.clone()),
                    log: BoundedLog::default(),
                    rejections: Vec::new(),
                    service_accounts: Vec::new(),
                    steps: Vec::new(),
                    step: None,
                });
            }
            // Sanitized for the same reason as a failure: an interrupted wait quotes what the
            // cluster or its command last said.
            Event::TaskCancelled { task_id, reason } => {
                if let Some(task) = find_task(entry, task_id) {
                    task.outcome = TaskOutcome::Cancelled(crate::output::sanitize(reason));
                }
            }
            Event::ScenarioCompleted {
                known_defect: Some(defect),
                ..
            } => entry.known_defect = Some(defect.clone()),
            other => {
                if let (Some((kind, entry_text)), Some(task)) =
                    (detail_line(other), entry.tasks.last_mut())
                {
                    task.log.push(kind, entry_text);
                }
            }
        }
    }

    pub fn finish(&mut self, index: usize, passed: bool, elapsed: Duration) {
        if let Some(entry) = self.combinations.get_mut(&index) {
            entry.elapsed = Some(elapsed);
            let verdict = entry
                .known_defect
                .as_ref()
                .and_then(|defect| defect.verdict);
            entry.outcome = match (passed, verdict) {
                (true, Some(KnownDefectVerdict::ExpectedFailure)) => {
                    CombinationOutcome::ExpectedFailure
                }
                (true, _) => CombinationOutcome::Passed,
                (false, Some(KnownDefectVerdict::UnexpectedPass)) => {
                    CombinationOutcome::UnexpectedPass
                }
                (false, _) => CombinationOutcome::Failed,
            };
        }
    }

    /// Records a combination that never reached a verdict.
    ///
    /// Every exit path needs one of these, or the entry planted by `plan` stays `Running` and a run
    /// that exits 1 leaves a report reading as a pass.
    pub fn error(&mut self, index: usize, error: &str) {
        if let Some(entry) = self.combinations.get_mut(&index) {
            entry.outcome = CombinationOutcome::Errored(crate::output::sanitize(error));
        }
    }

    /// Records a combination that was abandoned rather than run.
    pub fn skip(&mut self, index: usize, reason: String) {
        if let Some(entry) = self.combinations.get_mut(&index) {
            entry.outcome = CombinationOutcome::Skipped(reason);
        }
    }

    /// Every combination that needs reporting: one that failed a task, and one that never got far
    /// enough to have a task fail.
    pub fn failures(&self) -> Vec<&CombinationReport> {
        self.combinations
            .values()
            .filter(|c| c.outcome.is_failure())
            .collect()
    }

    /// The full report for every failed combination, then the namespaces of passed combinations
    /// that were kept. Empty when everything passed and was torn down.
    ///
    /// When the case kept more than one namespace, a failed combination's footer says `(kept)`
    /// without a delete command, because [`render_run`] gives one for the whole run. Without
    /// `timeline`, a combination's task list is left out, for a caller that has just printed it.
    pub fn render(&self, style: &Style, namespace_kept: bool, timeline: bool) -> String {
        let delete_hint = self.kept_namespaces(namespace_kept) <= 1;
        let mut out = String::new();
        for combination in self.failures() {
            out.push_str(&self.render_combination(
                combination,
                *style,
                namespace_kept,
                delete_hint,
                timeline,
                self.same_failure_as(combination),
            ));
        }

        out.push_str(&self.render_kept(*style));
        out.push_str(&self.render_cleanup_warnings(*style));
        out
    }

    /// What teardown could not do for a passed combination. A failed one has it in its footer.
    fn render_cleanup_warnings(&self, style: Style) -> String {
        let warned: Vec<&CombinationReport> = self
            .combinations
            .values()
            .filter(|c| {
                matches!(
                    c.outcome,
                    CombinationOutcome::Passed | CombinationOutcome::ExpectedFailure
                ) && !c.cleanup_warnings.is_empty()
            })
            .collect();
        let total = self.combinations.len();
        let mut out = String::new();
        if warned.is_empty() {
            return out;
        }
        if total == 1 {
            out.push('\n');
            for warning in warned.iter().flat_map(|c| &c.cleanup_warnings) {
                let _ = writeln!(out, "  {}    {warning}", style.yellow("cleanup"));
            }
            return out;
        }
        let _ = writeln!(out, "\n  {}", style.dim("passed, teardown warned:"));
        for combination in warned {
            let label = combination.label();
            for warning in &combination.cleanup_warnings {
                let _ = writeln!(
                    out,
                    "    [{}/{total}] {}{warning}",
                    combination.index + 1,
                    if label.is_empty() {
                        String::new()
                    } else {
                        format!("{label}  ")
                    }
                );
            }
        }
        out
    }

    /// How many combinations left a namespace on the cluster that nothing is deleting.
    pub fn kept_namespaces(&self, namespace_kept: bool) -> usize {
        self.combinations
            .values()
            .filter(|c| c.namespace.is_some() && c.kept(namespace_kept))
            .count()
    }

    /// One failed or errored combination's section of the failure report. Without `delete_hint`,
    /// a kept namespace is named without the command that deletes it. With `same_as`, the index of
    /// an earlier combination that failed the same way, its task list and failure are left out.
    pub(crate) fn render_combination(
        &self,
        combination: &CombinationReport,
        style: Style,
        namespace_kept: bool,
        delete_hint: bool,
        timeline: bool,
        same_as: Option<usize>,
    ) -> String {
        let total = self.combinations.len();
        let mut out = String::new();
        out.push('\n');
        // A case with no dimensions has no combination label, and the trailing separator around
        // an empty one reads as a value that failed to render.
        let label = combination.label();
        // ERRORED rather than FAILED, because the two want different first moves from the
        // reader: a failure is the product's, an error is usually the suite's or the cluster's.
        let verdict = match combination.outcome {
            CombinationOutcome::Errored(_) => "ERRORED",
            CombinationOutcome::UnexpectedPass => "PASSED UNEXPECTEDLY",
            _ => "FAILED",
        };
        let heading = if label.is_empty() {
            format!("━━━ [{}/{}] {verdict} ━━━\n", combination.index + 1, total)
        } else {
            format!(
                "━━━ [{}/{}] {verdict} ━━━ {label} ━━━\n",
                combination.index + 1,
                total
            )
        };
        out.push_str(&style.red(&heading));
        if let Some(first) = same_as {
            let _ = writeln!(out, "\n  same failure as [{}/{total}]", first + 1);
        } else {
            if timeline {
                out.push('\n');
                out.push_str(&Self::render_timeline(combination, style));
            }
            out.push_str(&Self::render_failure(combination, style));
        }

        out.push_str(&self.render_footer(combination, style, namespace_kept, delete_hint));
        out
    }

    /// The index of the first combination before `combination` whose failure reads the same, once
    /// each one's namespace is taken out.
    fn same_failure_as(&self, combination: &CombinationReport) -> Option<usize> {
        let failure = |c: &CombinationReport| {
            let rendered = Self::render_failure(c, Style::plain());
            match &c.namespace {
                Some(namespace) => rendered.replace(namespace.as_str(), "<namespace>"),
                None => rendered,
            }
        };
        let this = failure(combination);
        self.failures()
            .into_iter()
            .take_while(|c| c.index < combination.index)
            .find(|c| failure(c) == this)
            .map(|c| c.index)
    }

    /// Why a combination failed: its error, or each failed task with its reason and log.
    fn render_failure(combination: &CombinationReport, style: Style) -> String {
        let mut out = String::new();
        // An errored combination has no failed task to point at, so the error is the report.
        if let CombinationOutcome::Errored(error) = &combination.outcome {
            let _ = write!(out, "\n  {}\n", style.bold("error:"));
            for line in error.lines() {
                let _ = writeln!(out, "  {line}");
            }
        }

        if let (CombinationOutcome::UnexpectedPass, Some(defect)) =
            (&combination.outcome, &combination.known_defect)
        {
            let _ = write!(
                out,
                "\n  {}\n  {}\n",
                style.bold("known_defect:"),
                crate::output::unexpected_pass_message(&defect.reference)
            );
        }

        if let Some(error) = combination.failed_by_teardown() {
            let _ = write!(
                out,
                "\n  {}\n  every task passed, and teardown failed:\n",
                style.bold("teardown:")
            );
            for line in error.lines() {
                let _ = writeln!(out, "  {line}");
            }
        }

        for task in combination.failed_tasks() {
            let TaskOutcome::Failed(error) = &task.outcome else {
                continue;
            };
            let logged = task.log.entries();
            // A failed assertion's error is a summary of the diffs below it: the count first, then
            // one line per assertion. Only the count is left, since every line after it restates a
            // diff.
            let has_diff = logged.iter().any(|(kind, _)| *kind == Detail::Diff);
            let reason = if has_diff { headline(error) } else { error };
            let _ = write!(out, "\n  {}\n", style.bold(&format!("{}:", task.id)));
            for line in reason.lines() {
                let _ = writeln!(out, "  {line}");
            }

            let entries: Vec<(Detail, &str)> = logged
                .iter()
                .map(|(kind, entry)| match kind {
                    Detail::Diff => (*kind, without_reason(entry, headline(error))),
                    Detail::Output => (*kind, entry.as_str()),
                })
                .filter(|(_, entry)| !entry.is_empty())
                .collect();
            // No heading: each entry says what it is, with `$`, `check:`, `out |`, `err |` or
            // `Assertion failed:`.
            if !entries.is_empty() {
                out.push('\n');
            }
            for (kind, entry) in entries {
                // Indent every line, not only the entry's first: one entry is one event's detail,
                // and an assertion diff is many lines.
                for line in entry.lines() {
                    let rendered = match (kind, line.trim_start().chars().next()) {
                        (Detail::Diff, Some('-')) => style.red(line),
                        (Detail::Diff, Some('+')) => style.green(line),
                        _ => line.to_string(),
                    };
                    let _ = writeln!(out, "    {rendered}");
                }
            }
        }
        out
    }

    /// What became of each namespace, for an interrupted run, which prints no failure report.
    ///
    /// Names every combination the interrupt stopped, and every other one whose namespace is still
    /// there or whose teardown warned, each with its teardown's warnings. A combination that
    /// finished and was torn down cleanly before the signal is left out.
    pub fn render_interrupted(&self, style: Style) -> String {
        let total = self.combinations.len();
        let mut out = String::new();
        for combination in self.combinations.values() {
            let Some(namespace) = &combination.namespace else {
                continue;
            };
            let interrupted = matches!(combination.outcome, CombinationOutcome::Skipped(_));
            let note = match &combination.teardown {
                Teardown::Completed if !interrupted && combination.cleanup_warnings.is_empty() => {
                    continue;
                }
                Teardown::Completed | Teardown::FailedAfterDelete => style.green("(deleted)"),
                Teardown::Terminating { conditions, .. } => {
                    left_behind(&combination.every_namespace(namespace), Some(conditions))
                }
                Teardown::NotRun | Teardown::FailedBeforeDelete => {
                    left_behind(&combination.every_namespace(namespace), None)
                }
            };
            let label = combination.label();
            let tag = if total == 1 {
                style.dim("namespace")
            } else if label.is_empty() {
                format!("[{}/{total}]", combination.index + 1)
            } else {
                format!("[{}/{total}] {label}", combination.index + 1)
            };
            let _ = writeln!(out, "  {tag}  {namespace}  {note}");
            if let Some(remaining) = combination.remaining() {
                out.push_str(&remaining_lines(remaining, "    ", style));
            }
            if let (Teardown::FailedAfterDelete, Some(error)) =
                (&combination.teardown, &combination.teardown_error)
            {
                let _ = writeln!(out, "    {}  {error}", style.red("cleanup"));
            }
            for warning in &combination.cleanup_warnings {
                let _ = writeln!(out, "    {}  {warning}", style.yellow("cleanup"));
            }
        }
        out
    }

    /// One line in the failure footer's shape for a single combination, and a list for several,
    /// where a `kubectl` command per row would wrap every row.
    fn render_kept(&self, style: Style) -> String {
        let left: Vec<&CombinationReport> = self
            .combinations
            .values()
            .filter(|c| c.passed_and_left())
            .collect();
        let total = self.combinations.len();
        let mut out = String::new();
        if let [combination] = left.as_slice()
            && total == 1
            && let Some(namespace) = &combination.namespace
        {
            let _ = writeln!(
                out,
                "\n  {}  {namespace}  {}",
                style.dim("namespace"),
                left_behind(
                    &combination.every_namespace(namespace),
                    combination.terminating()
                )
            );
            out.push_str(&extra_namespace_lines(combination));
            if let Some(remaining) = combination.remaining() {
                out.push_str(&remaining_lines(remaining, "  ", style));
            }
            return out;
        }

        let (terminating, kept): (Vec<&CombinationReport>, Vec<&CombinationReport>) =
            left.into_iter().partition(|c| c.terminating().is_some());
        for (heading, combinations) in [
            ("passed, namespace kept:", kept),
            ("passed, namespace still terminating:", terminating),
        ] {
            if combinations.is_empty() {
                continue;
            }
            let _ = writeln!(out, "\n  {}", style.dim(heading));
            for combination in combinations {
                let label = combination.label();
                let namespace = combination.namespace.as_deref().unwrap_or_default();
                let held_by = combination
                    .terminating()
                    .filter(|conditions| !conditions.is_empty())
                    .map_or_default(|conditions| format!("  {}", held_by(conditions)));
                let _ = writeln!(
                    out,
                    "    [{}/{total}] {}{namespace}{held_by}",
                    combination.index + 1,
                    if label.is_empty() {
                        String::new()
                    } else {
                        format!("{label}  ")
                    }
                );
                if let Some(remaining) = combination.remaining() {
                    out.push_str(&remaining_lines(remaining, "      ", style));
                }
            }
        }
        out
    }

    pub(crate) fn render_timeline(combination: &CombinationReport, style: Style) -> String {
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
                TaskOutcome::Cancelled(reason) => format!(
                    "  {} {}   {}",
                    style.yellow("○"),
                    task.id,
                    style.yellow(&format!(
                        "cancelled: {}",
                        reason.lines().next().unwrap_or_default()
                    ))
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
        style: Style,
        namespace_kept: bool,
        delete_hint: bool,
    ) -> String {
        let mut out = String::new();

        if let Some(namespace) = &combination.namespace {
            let note = if combination.namespace_deleted_empty {
                format!("{namespace}  (deleted: nothing was created in it)")
            } else if !delete_hint && combination.kept(namespace_kept) {
                format!("{namespace}  (kept)")
            } else if namespace_kept
                || combination.terminating().is_some()
                || combination.teardown_left_it()
                || combination.kept_at_pause()
            {
                format!(
                    "{namespace}  {}",
                    left_behind(
                        &combination.every_namespace(namespace),
                        combination.terminating()
                    )
                )
            } else {
                format!("{namespace}  (deleted by --cleanup=always: on-success or never keeps it)")
            };
            let _ = writeln!(out, "\n  {}  {note}", style.dim("namespace"));
            out.push_str(&extra_namespace_lines(combination));
            if let Some(remaining) = combination.remaining() {
                out.push_str(&remaining_lines(remaining, "  ", style));
            }
        }
        if let Some(path) = &combination.state_dump {
            let _ = writeln!(out, "  {}      {path}", style.dim("state"));
        }
        for warning in &combination.cleanup_warnings {
            let _ = writeln!(out, "  {}    {warning}", style.yellow("cleanup"));
        }

        let _ = writeln!(
            out,
            "  {}  {}",
            style.dim("reproduce"),
            self.reproduce_command(combination)
        );

        out
    }
}

/// The last line of a run: its id, and the one command that removes every namespace it kept when
/// it kept more than one.
///
/// The command also removes the failed combinations' namespaces, so the line says how many of them
/// it holds.
pub fn render_run(
    run_id: &str,
    reports: &[RunReport],
    namespace_kept: bool,
    style: Style,
) -> String {
    let kept: Vec<&CombinationReport> = reports
        .iter()
        .flat_map(|report| report.combinations.values())
        .filter(|c| c.namespace.is_some() && c.kept(namespace_kept))
        .collect();
    let failed = kept
        .iter()
        .filter(|c| !c.outcome.torn_down_as_passed())
        .count();
    let hint = match (kept.len(), failed) {
        (0 | 1, _) => String::new(),
        (all, 0) => format!("  ({all} namespaces kept: jig cleanup --run {run_id})"),
        (all, failed) => format!(
            "  ({all} namespaces kept, {failed} of them failed. Once debugged: jig cleanup --run \
             {run_id})"
        ),
    };
    format!("  {}  {run_id}{hint}\n", style.dim("run"))
}

/// The one line of a failure that belongs in an end-of-run recap.
///
/// `summarise_diff` puts its count on the first line and the fields under it, so that line ends in
/// a colon. Keeping the first line alone leaves a sentence promising a list that was dropped. The
/// colon goes with the list.
fn headline(error: &str) -> &str {
    error
        .lines()
        .next()
        .unwrap_or(error)
        .trim_end()
        .trim_end_matches(':')
}

/// `diff` without a first line that only repeats `reason`, which the report has just printed.
///
/// An assertion with nothing structured to diff, such as an object that was never created, has its
/// error as its diff.
fn without_reason<'a>(diff: &'a str, reason: &str) -> &'a str {
    match diff.split_once('\n') {
        Some((first, rest)) if first.trim_end().trim_end_matches(':') == reason => {
            rest.trim_start_matches('\n')
        }
        None if diff.trim_end().trim_end_matches(':') == reason => "",
        _ => diff,
    }
}

/// One row per combination of the run with its outcome, duration and dimension values: failed and
/// errored ones first, each with why and the command that runs it again, then the rest in the order
/// the run planned them. A failure that reads the same as an earlier one of its case names that one
/// instead.
///
/// Empty for a run of one combination, whose failure report and closing line already say all of
/// it. With `failures_only`, passed and skipped rows are left out, for the live view, whose record
/// of each case already lists them.
pub fn render_combinations(reports: &[RunReport], failures_only: bool, style: Style) -> String {
    let combinations = || reports.iter().flat_map(|r| r.combinations.values());
    let total = combinations().count();
    let expected_failure = |c: &CombinationReport| c.outcome == CombinationOutcome::ExpectedFailure;
    if total == 0 || (total == 1 && !combinations().any(expected_failure)) {
        return String::new();
    }
    let several_cases = reports.len() > 1;
    let (failed, rest): (Vec<_>, Vec<_>) = reports
        .iter()
        .flat_map(|report| report.combinations.values().map(move |c| (report, c)))
        .partition(|(_, c)| c.outcome.is_failure());
    // An expected failure is listed even under `failures_only`, so the defect's reference stays on
    // screen.
    let rows: Vec<_> = if failures_only {
        failed
            .into_iter()
            .chain(rest.into_iter().filter(|(_, c)| expected_failure(c)))
            .collect()
    } else {
        failed.into_iter().chain(rest).collect()
    };
    let durations: Vec<String> = rows
        .iter()
        .map(|(_, c)| {
            c.elapsed
                .map_or_default(|e| format!("{:.1}s", e.as_secs_f64()))
        })
        .collect();
    let width = durations.iter().map(String::len).max().unwrap_or_default();
    // Under the combination's name, past the verdict and the duration.
    let indent = " ".repeat(2 + "ERRORED".len() + 2 + width + 2);

    let mut out = String::new();
    for ((report, combination), duration) in rows.iter().zip(&durations) {
        let verdict = match combination.outcome {
            CombinationOutcome::Passed => style.green("PASSED "),
            CombinationOutcome::Failed => style.red("FAILED "),
            CombinationOutcome::Errored(_) => style.red("ERRORED"),
            CombinationOutcome::Skipped(_) => style.dim("SKIPPED"),
            CombinationOutcome::Running => style.yellow("RUNNING"),
            CombinationOutcome::ExpectedFailure => style.yellow("XFAILED"),
            CombinationOutcome::UnexpectedPass => style.red("XPASSED"),
        };
        let mut name = Vec::new();
        if several_cases {
            name.push(report.case.clone());
        }
        let in_case = report.combinations.len();
        if in_case > 1 {
            name.push(format!("[{}/{in_case}]", combination.index + 1));
        }
        name.push(combination.label());
        if let CombinationOutcome::Skipped(reason) = &combination.outcome {
            name.push(style.dim(&format!("({reason})")));
        }
        let name: Vec<String> = name.into_iter().filter(|part| !part.is_empty()).collect();
        let _ = writeln!(out, "  {verdict}  {duration:>width$}  {}", name.join(" "));

        // The report above has this combination's reproduce command, and the first of the
        // combinations that failed alike is the one to rerun.
        if combination.outcome.is_failure()
            && let Some(first) = report.same_failure_as(combination)
        {
            let same = format!("same failure as [{}/{in_case}]", first + 1);
            let _ = writeln!(out, "{indent}{}", style.dim(&same));
            continue;
        }
        if let CombinationOutcome::Errored(error) = &combination.outcome {
            let _ = writeln!(out, "{indent}{}", style.dim(headline(error)));
        }
        if let Some(defect) = &combination.known_defect {
            let line = match combination.outcome {
                CombinationOutcome::ExpectedFailure => {
                    format!(
                        "known defect: {}",
                        crate::output::sanitize(&defect.reference)
                    )
                }
                CombinationOutcome::UnexpectedPass => {
                    crate::output::unexpected_pass_message(&defect.reference)
                }
                _ => String::new(),
            };
            if !line.is_empty() {
                let _ = writeln!(out, "{indent}{}", style.dim(&line));
            }
            // The defect is the reason, so its tasks' errors are not repeated here.
            if combination.outcome == CombinationOutcome::ExpectedFailure {
                continue;
            }
        }
        for task in combination.failed_tasks() {
            if let TaskOutcome::Failed(error) = &task.outcome {
                let reason = format!("task '{}': {}", task.id, headline(error));
                let _ = writeln!(out, "{indent}{}", style.dim(&reason));
            }
        }
        if combination.outcome.is_failure() {
            let _ = writeln!(
                out,
                "{indent}{}  {}",
                style.dim("reproduce"),
                report.reproduce_command(combination)
            );
        }
    }
    if out.is_empty() {
        return out;
    }
    format!("\n{out}")
}

/// How the attempts of one combination came out, under `--repeat` above 1.
#[derive(Debug, Clone, Serialize)]
pub struct RepeatCount {
    pub dimensions: BTreeMap<String, String>,
    /// The attempts planned, `--repeat`.
    pub attempts: usize,
    pub passed: usize,
    /// Failed, errored, or without an outcome, as `render_counts` counts them.
    pub failed: usize,
    pub skipped: usize,
    #[serde(skip)]
    label: String,
}

impl RunReport {
    /// One entry per combination that ran more than once, in the order the run planned them.
    /// Empty without `--repeat`.
    pub fn repeat_counts(&self) -> Vec<RepeatCount> {
        let mut counts: Vec<RepeatCount> = Vec::new();
        for combination in self.combinations.values() {
            let Some(attempt) = combination.attempt else {
                continue;
            };
            let dimensions: BTreeMap<String, String> =
                combination.dimensions.iter().cloned().collect();
            let position = counts.iter().position(|c| c.dimensions == dimensions);
            let position = position.unwrap_or_else(|| {
                // The label without the attempt, which is the same for every attempt.
                let mut unmarked = combination.clone();
                unmarked.attempt = None;
                counts.push(RepeatCount {
                    dimensions,
                    attempts: attempt.of,
                    passed: 0,
                    failed: 0,
                    skipped: 0,
                    label: unmarked.label(),
                });
                counts.len() - 1
            });
            let count = &mut counts[position];
            match combination.outcome {
                CombinationOutcome::Passed | CombinationOutcome::ExpectedFailure => {
                    count.passed += 1;
                }
                CombinationOutcome::Skipped(_) => count.skipped += 1,
                CombinationOutcome::Failed
                | CombinationOutcome::Errored(_)
                | CombinationOutcome::Running
                | CombinationOutcome::UnexpectedPass => count.failed += 1,
            }
        }
        counts
    }
}

/// One line per combination that ran more than once: how many of its attempts failed. Empty
/// without `--repeat`.
///
/// The combinations with a failed attempt come first, as in [`render_combinations`], so a flake
/// among many combinations does not have to be found between the lines that passed. A combination
/// none of whose attempts ran, as in a case `--fail-fast` never started, has no line.
pub fn render_repeats(reports: &[RunReport], style: Style) -> String {
    let several_cases = reports.len() > 1;
    let (failed, passed): (Vec<_>, Vec<_>) = reports
        .iter()
        .flat_map(|report| report.repeat_counts().into_iter().map(move |c| (report, c)))
        .filter(|(_, count)| count.passed + count.failed > 0)
        .partition(|(_, count)| count.failed > 0);
    let verdicts: Vec<String> = failed
        .iter()
        .chain(&passed)
        .map(|(_, count)| format!("{} of {} failed", count.failed, count.passed + count.failed))
        .collect();
    let width = verdicts.iter().map(String::len).max().unwrap_or_default();

    let mut out = String::new();
    for ((report, count), verdict) in failed.iter().chain(&passed).zip(&verdicts) {
        let verdict = format!("{verdict:<width$}");
        let verdict = if count.failed > 0 {
            style.red(&verdict)
        } else {
            style.green(&verdict)
        };
        let mut name = Vec::new();
        // A case without dimensions has no label, and the line has to name something.
        if several_cases || count.label.is_empty() {
            name.push(report.case.clone());
        }
        if !count.label.is_empty() {
            name.push(count.label.clone());
        }
        if count.skipped > 0 {
            name.push(style.dim(&format!("({} skipped)", count.skipped)));
        }
        let _ = writeln!(out, "  {verdict}  {}", name.join(" "));
    }
    if out.is_empty() {
        return out;
    }
    format!("\n{out}")
}

/// The run's closing count of combinations. A run of one combination also gets its duration, and
/// `cleanup`, how long its teardown took, when it ran.
pub fn render_counts(reports: &[RunReport], cleanup: Option<Duration>) -> String {
    let combinations: Vec<&CombinationReport> = reports
        .iter()
        .flat_map(|report| report.combinations.values())
        .collect();
    let (mut passed, mut failed, mut skipped, mut expected) = (0, 0, 0, 0);
    for combination in &combinations {
        match combination.outcome {
            CombinationOutcome::Passed => passed += 1,
            CombinationOutcome::Skipped(_) => skipped += 1,
            CombinationOutcome::ExpectedFailure => expected += 1,
            // Never reached a verdict, which a matrix run counts as failed too.
            CombinationOutcome::Failed
            | CombinationOutcome::Errored(_)
            | CombinationOutcome::Running
            | CombinationOutcome::UnexpectedPass => failed += 1,
        }
    }
    let total = combinations.len();
    // Under `--repeat` every entry is one attempt, and "of 6 combinations" for three combinations
    // run twice each would misstate what was tested.
    let unit = if combinations.iter().any(|c| c.attempt.is_some()) {
        "attempt"
    } else {
        "combination"
    };
    let expected = match expected {
        0 => String::new(),
        1 => ", 1 expected failure".to_string(),
        n => format!(", {n} expected failures"),
    };
    let mut line = format!(
        "  {passed} passed, {failed} failed{expected}, {skipped} skipped of {total} {unit}{}",
        if total == 1 { "" } else { "s" }
    );
    // The duration is the test's, not the command's. Cleanup is named separately so it stays out
    // of the number compared between runs while still accounting for the wall clock.
    if let [combination] = combinations.as_slice()
        && let Some(elapsed) = combination.elapsed
    {
        let cleanup = cleanup.map_or_default(|c| format!(", cleanup {:.1}s", c.as_secs_f64()));
        let _ = write!(line, " ({:.1}s{cleanup})", elapsed.as_secs_f64());
    }
    line.push('\n');
    line
}

/// What a namespace still on the cluster needs from the reader, given what teardown found holding
/// it, if it deleted it.
///
/// A namespace that is already terminating ignores another delete, so it gets a command that shows
/// its conditions instead. `kubectl describe` does not print a namespace's conditions.
/// One line per namespace of the case's `namespaces:`, under the footer's `namespace` line and
/// lined up with the run's namespace on it.
fn extra_namespace_lines(combination: &CombinationReport) -> String {
    let mut out = String::new();
    for (name, namespace) in &combination.namespaces {
        let _ = writeln!(out, "             {namespace}  ({name})");
    }
    out
}

pub fn left_behind(namespace: &str, terminating: Option<&[NamespaceCondition]>) -> String {
    match terminating {
        None => format!("(kept: kubectl delete ns {namespace})"),
        Some([]) => format!("(terminating: kubectl get ns {namespace} -o yaml)"),
        Some(conditions) => format!(
            "(terminating, {}: kubectl get ns {namespace} -o yaml)",
            held_by(conditions)
        ),
    }
}

/// How many of the objects left in a stuck namespace the text output shows. `--report-json` has
/// up to [`crate::teardown::MAX_REMAINING`].
pub const SHOWN_REMAINING: usize = 10;

/// What is still in a namespace that will not finish terminating, under `indent`: one line per
/// object, its finalizers and whether anything has deleted it yet, then what could not be listed.
/// Empty when nothing was found and nothing failed.
pub fn remaining_lines(remaining: &Remaining, indent: &str, style: Style) -> String {
    use crate::output::sanitize;

    let mut out = String::new();
    let heading = style.dim("still in it");
    let pad = " ".repeat("still in it".len());
    for (i, object) in remaining.objects.iter().take(SHOWN_REMAINING).enumerate() {
        let mut line = sanitize(&format!("{}/{}", object.kind, object.name));
        if !object.finalizers.is_empty() {
            let _ = write!(
                line,
                "  finalizers: {}",
                sanitize(&object.finalizers.join(", "))
            );
        }
        if object.deletion_timestamp.is_none() {
            line.push_str("  not deleted yet");
        }
        let lead = if i == 0 {
            heading.as_str()
        } else {
            pad.as_str()
        };
        let _ = writeln!(out, "{indent}{lead}  {line}");
    }
    let shown = remaining.objects.len().min(SHOWN_REMAINING);
    if remaining.total > shown {
        let lead = if shown == 0 {
            heading.as_str()
        } else {
            pad.as_str()
        };
        let _ = writeln!(out, "{indent}{lead}  and {} more", remaining.total - shown);
    }
    for problem in &remaining.problems {
        let _ = writeln!(
            out,
            "{indent}{}   {}",
            style.yellow("not listed"),
            sanitize(problem)
        );
    }
    out
}

fn held_by(conditions: &[NamespaceCondition]) -> String {
    let names: Vec<&str> = conditions.iter().map(|c| c.condition.as_str()).collect();
    format!("held by {}", names.join(", "))
}

/// Machine-readable results.
///
/// Carries the namespace, the failed task and the failing step structurally, so a retry harness
/// needs no regex over console prose.
#[derive(Debug, Serialize)]
pub struct RunSummary {
    /// Bumped on any incompatible change, so consumers can be strict about what they parse.
    pub schema: u32,
    /// The value of the `jig.stackable.tech/run` label on everything the run created.
    pub run_id: String,
    pub passed: bool,
    /// Set when the run stopped for a reason outside the test, after a combination failed or before
    /// the first one started.
    pub stopped: Option<StopSummary>,
    /// The operators serving the CRDs the run applies, read once before the first combination.
    /// Absent when they could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operators: Option<crate::operators::RunOperators>,
    /// `--shard` as `i/n`, when the run is one part of a sharded run, so the parts' files can be
    /// told apart and merged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shard: Option<String>,
    /// `--release`, the SDP release whose versions the run installed `jig.yaml`'s `operators:` at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    pub cases: Vec<CaseSummary>,
}

#[derive(Debug, Serialize)]
pub struct StopSummary {
    pub reason: String,
    /// Cases the run never reached, which have no entry under `cases`. Combinations of the case
    /// that stopped the run and that never started are there, as `skipped`.
    pub cases_not_started: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct CaseSummary {
    pub case: String,
    pub combinations: Vec<CombinationSummary>,
    /// Per combination, how its attempts came out. Only under `--repeat` above 1.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repeats: Vec<RepeatCount>,
}

#[derive(Debug, Serialize)]
pub struct KnownDefectSummary {
    #[serde(rename = "ref")]
    pub reference: String,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct CombinationSummary {
    pub index: usize,
    pub dimensions: BTreeMap<String, String>,
    /// Which attempt of its combination this is, from 1. Only under `--repeat` above 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<usize>,
    pub namespace: Option<String>,
    /// The case's `namespaces:`, from the name it declares to the namespace created for it. They
    /// share `namespace_kept`, `namespace_terminating` and `state_dump` with `namespace`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub namespaces: BTreeMap<String, String>,
    /// The namespace is still there and nothing is deleting it.
    pub namespace_kept: bool,
    /// Teardown deleted the namespace and it was still terminating. It goes without a further
    /// delete once what `namespace_conditions` names clears.
    pub namespace_terminating: bool,
    /// The conditions the namespace controller had set to True on a terminating namespace.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub namespace_conditions: Vec<NamespaceCondition>,
    /// What was still in a terminating namespace, as far as it could be listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace_remaining: Option<Remaining>,
    /// The directory `--dump-dir` wrote this combination's state to.
    pub state_dump: Option<String>,
    /// What teardown could not do, such as a delete the cluster refused. Whatever it names may be
    /// left on the cluster.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cleanup_warnings: Vec<String>,
    /// Why teardown failed, whether or not that failed the combination.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub teardown_error: Option<String>,
    /// `passed`, `failed`, `errored`, `skipped`, `running`, `expected_failure` or
    /// `unexpected_pass`.
    pub outcome: &'static str,
    /// The defect behind an `expected_failure` or `unexpected_pass`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_defect: Option<KnownDefectSummary>,
    pub elapsed_seconds: Option<f64>,
    pub failed_task: Option<String>,
    pub error: Option<String>,
    pub tasks: Vec<TaskSummary>,
    pub reproduce: String,
    /// Dimension to the value `--add` supplied, for the dimensions of this combination whose value
    /// `jig.yaml` does not declare.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub added: BTreeMap<String, String>,
    /// Dimension to the custom image `--image` supplied.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub images: BTreeMap<String, String>,
    /// Const to the value `--set` replaced it with.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub consts: BTreeMap<String, String>,
    /// Each image the namespace's containers ran, as the pod spec names it, to the `imageID`s it
    /// resolved to. Read before teardown, so a combination interrupted or whose pods could not be
    /// read has none.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub pod_images: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Serialize)]
pub struct TaskSummary {
    pub id: String,
    pub outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// What the failure report prints under the task's error: the commands, their `out |` and
    /// `err |` lines and the assertion diffs, with the middle elided past 80 events. A passed task
    /// has none unless the run is `--verbose`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rejections: Vec<RejectionSummary>,
    /// Each step that ran as a ServiceAccount, from its `as:`.
    #[serde(rename = "as", skip_serializing_if = "Vec::is_empty")]
    pub service_accounts: Vec<StepAccount>,
    /// Each step that started, in the order it did.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepSummary>,
}

#[derive(Debug, Serialize)]
pub struct StepSummary {
    pub index: usize,
    pub label: String,
    /// `passed`, `failed`, `cancelled`, or `running` for a step that never reported an end.
    pub outcome: &'static str,
    /// RFC 3339, when jig saw the step start.
    pub started: String,
    /// `None` for a step that never reported an end.
    pub elapsed_seconds: Option<f64>,
}

impl RunSummary {
    /// Not passed when `stopped` is set, whatever the combinations say: a run stopped before its
    /// first combination has none, and all of none passed.
    pub fn from_reports(
        run_id: &str,
        reports: &[RunReport],
        namespace_kept: bool,
        stopped: Option<StopSummary>,
        operators: Option<crate::operators::RunOperators>,
    ) -> Self {
        let cases: Vec<CaseSummary> = reports
            .iter()
            .map(|report| CaseSummary {
                case: report.case.clone(),
                combinations: report
                    .combinations
                    .values()
                    .map(|c| report.summarise(c, namespace_kept))
                    .collect(),
                repeats: report.repeat_counts(),
            })
            .collect();

        // Every combination must have passed, rather than merely not have failed. A retry harness
        // reads this field to decide whether to retry, so an errored, skipped or still-`running`
        // combination reading as a pass is the one answer it must never get.
        let passed = stopped.is_none()
            && cases.iter().all(|case| {
                case.combinations
                    .iter()
                    .all(|c| matches!(c.outcome, "passed" | "expected_failure"))
            });

        Self {
            schema: 2,
            run_id: run_id.to_string(),
            passed,
            stopped,
            operators,
            shard: None,
            release: None,
            cases,
        }
    }
}

impl RunReport {
    fn summarise(&self, c: &CombinationReport, namespace_kept: bool) -> CombinationSummary {
        let failed = c.failed_task();
        CombinationSummary {
            index: c.index,
            dimensions: c.dimensions.iter().cloned().collect(),
            attempt: c.attempt.map(|attempt| attempt.number),
            namespace: c.namespace.clone(),
            namespaces: c.namespaces.iter().cloned().collect(),
            namespace_kept: c.kept(namespace_kept),
            namespace_terminating: c.terminating().is_some(),
            namespace_conditions: c.terminating().map_or_default(<[_]>::to_vec),
            namespace_remaining: c.remaining().cloned(),
            state_dump: c.state_dump.clone(),
            cleanup_warnings: c.cleanup_warnings.clone(),
            teardown_error: c.teardown_error.clone(),
            outcome: c.outcome.as_str(),
            known_defect: c.known_defect.as_ref().map(|defect| KnownDefectSummary {
                reference: defect.reference.clone(),
                reason: defect.reason.clone(),
            }),
            elapsed_seconds: c.elapsed.map(|e| e.as_secs_f64()),
            failed_task: failed.map(|t| t.id.clone()),
            // A failed task's error, the combination's own when it never reached a task, or the
            // teardown's when that is what failed it.
            error: match &c.outcome {
                CombinationOutcome::Errored(error) => Some(error.clone()),
                CombinationOutcome::Skipped(reason) => Some(reason.clone()),
                _ => failed
                    .and_then(|t| match &t.outcome {
                        TaskOutcome::Failed(error) => Some(error.clone()),
                        _ => None,
                    })
                    .or_else(|| c.failed_by_teardown().map(str::to_string)),
            },
            tasks: c
                .tasks
                .iter()
                .map(|task| TaskSummary {
                    id: task.id.clone(),
                    outcome: match task.outcome {
                        TaskOutcome::Passed => "passed",
                        TaskOutcome::Failed(_) => "failed",
                        TaskOutcome::Skipped(_) => "skipped",
                        TaskOutcome::Cancelled(_) => "cancelled",
                        TaskOutcome::Running => "running",
                    },
                    error: match &task.outcome {
                        TaskOutcome::Failed(error) => Some(error.clone()),
                        _ => None,
                    },
                    reason: match &task.outcome {
                        TaskOutcome::Skipped(reason) | TaskOutcome::Cancelled(reason) => {
                            Some(reason.clone())
                        }
                        _ => None,
                    },
                    output: (!task.log.is_empty()).then(|| {
                        task.log
                            .entries()
                            .into_iter()
                            .map(|(_, entry)| entry)
                            .collect::<Vec<_>>()
                            .join("\n")
                    }),
                    rejections: task.rejections.clone(),
                    service_accounts: task.service_accounts.clone(),
                    steps: task
                        .steps
                        .iter()
                        .map(|step| StepSummary {
                            index: step.index,
                            label: step.label.clone(),
                            outcome: match step.finished {
                                Some((_, StepOutcome::Passed)) => "passed",
                                Some((_, StepOutcome::Failed)) => "failed",
                                Some((_, StepOutcome::Cancelled)) => "cancelled",
                                None => "running",
                            },
                            started: step.started.to_string(),
                            elapsed_seconds: step
                                .finished
                                .map(|(elapsed, _)| elapsed.as_secs_f64()),
                        })
                        .collect(),
                })
                .collect(),
            reproduce: self.reproduce_command(c),
            added: c
                .dimensions
                .iter()
                .filter(|(name, value)| self.command_line.is_added(name, value))
                .cloned()
                .collect(),
            images: self.command_line.images_for(&c.dimensions),
            consts: self.command_line.consts.clone(),
            pod_images: c.pod_images.clone(),
        }
    }

    /// The command that runs this one combination again, as the failure report prints it and
    /// `--report-json` records it.
    pub(crate) fn reproduce_command(&self, c: &CombinationReport) -> String {
        let directory = if self.test_directory_given {
            format!(" --test-directory {}", self.test_directory.display())
        } else {
            String::new()
        };

        // Re-running one combination out of N is otherwise a matter of working out which --set
        // flags reproduce it. One comma-separated value, the same spelling `jig list` prints, so
        // what you read in a failure is what you paste.
        let sets = match crate::plan::reproduce_flags(&c.dimensions, &self.command_line) {
            flags if flags.is_empty() => String::new(),
            flags => format!(" {flags}"),
        };

        let config = match &self.config {
            Some(path) => format!(" --config {}", path.display()),
            None => String::new(),
        };

        let release = match &self.command_line.release {
            Some(release) => format!(" --release {release}"),
            None => String::new(),
        };

        format!(
            "jig run --case {}{directory}{config}{sets}{release}{}{}",
            self.case,
            self.fact_flags,
            crate::plan::max_timeout_flag(self.max_timeout)
        )
    }
}

fn find_task<'a>(entry: &'a mut CombinationReport, task_id: &str) -> Option<&'a mut TaskRecord> {
    entry.tasks.iter_mut().rev().find(|t| t.id == task_id)
}

/// The events worth keeping as failure context.
///
/// Everything retained here is replayed to the terminal after the run, and all of it comes from
/// outside jig, so **every branch must sanitize**. An escape sequence surviving to the report leaves
/// the shell wiped once jig exits.
fn detail_line(event: &Event) -> Option<(Detail, String)> {
    match event {
        // The rendered diff already names the resource. It is plain text (the report colours it by
        // leading `-`/`+` at print time) so there is no styling of jig's own here to protect.
        Event::AssertionFailed { diff, .. } => {
            Some((Detail::Diff, crate::output::sanitize(diff.trim_end())))
        }
        Event::HttpAnswered {
            control,
            method,
            url,
            answer,
            ..
        } => {
            let who = if *control { "control " } else { "" };
            let request = crate::output::sanitize(&format!("{who}{method} {url}"));
            Some((
                Detail::Output,
                match answer {
                    crate::events::HttpAnswer::Status { code, body } if body.is_empty() => {
                        format!("{request}: HTTP {code}")
                    }
                    crate::events::HttpAnswer::Status { code, body } => format!(
                        "{request}: HTTP {code}\nbody | {}",
                        crate::output::sanitize(body)
                            .lines()
                            .collect::<Vec<_>>()
                            .join("\nbody | ")
                    ),
                    crate::events::HttpAnswer::NoAnswer { failure, raw } => format!(
                        "{request}: no answer: {} ({})",
                        crate::output::sanitize(failure.as_deref().unwrap_or("unnamed")),
                        crate::output::sanitize(raw)
                    ),
                },
            ))
        }
        Event::LogRead {
            pod,
            container,
            lines,
            cut,
            ..
        } => Some((
            Detail::Output,
            crate::output::sanitize(&format!(
                "log of {pod}/{container}: {lines} lines read{}",
                if *cut {
                    format!(", cut at {}", crate::log::LOG_CAP)
                } else {
                    String::new()
                }
            )),
        )),
        Event::ControlRan {
            command,
            account,
            exit_code,
            stdout,
            stderr,
            ..
        } => {
            let who = account
                .as_deref()
                .map_or_default(|account| format!(" as {}", crate::output::sanitize(account)));
            let mut text = format!(
                "{}\ncontrol exited {exit_code}",
                whole_command(&format!("control{who}: $ "), command)
            );
            let streams = labelled_streams(stdout, stderr);
            if !streams.is_empty() {
                text.push('\n');
                text.push_str(&streams);
            }
            Some((Detail::Output, text))
        }
        Event::RunStarted { command, .. } => Some((Detail::Output, whole_command("$ ", command))),
        Event::CheckStarted { command, .. } => {
            Some((Detail::Output, whole_command("check: ", command)))
        }
        Event::RunCompleted { stdout, stderr, .. }
        | Event::RunFailed { stdout, stderr, .. }
        | Event::CheckFailed { stdout, stderr, .. } => {
            let streams = labelled_streams(stdout, stderr);
            (!streams.is_empty()).then_some((Detail::Output, streams))
        }
        // A value carried from an earlier task is the first suspect when a task reading it fails,
        // so its source is kept with it.
        Event::ValueCarried {
            name,
            value,
            from_task,
            ..
        } => Some((
            Detail::Output,
            format!(
                "read {name}{} from task {}",
                crate::output::bound_value(value.as_deref()),
                crate::output::sanitize(from_task)
            ),
        )),
        Event::ValueBound { name, value, .. } => Some((
            Detail::Output,
            format!(
                "bound {name}{}",
                crate::output::bound_value(value.as_deref())
            ),
        )),
        // Which operator was not running, and from when it ran again, explains what the cluster
        // did and did not do during the task, and that the kept namespace has seen it since.
        Event::OperatorStopped {
            operator, replicas, ..
        } => Some((
            Detail::Output,
            format!("stopped {operator} ({replicas} → 0 replicas)"),
        )),
        Event::OperatorStarted {
            operator,
            replicas,
            restored_after,
            ..
        } => Some((
            Detail::Output,
            match restored_after {
                Some(outcome) => format!(
                    "restored {operator} ({replicas} {}) after the task {outcome}",
                    if *replicas == 1 {
                        "replica"
                    } else {
                        "replicas"
                    }
                ),
                None => format!("started {operator} (0 → {replicas} replicas)"),
            },
        )),
        // What the operators ran is the first question about a failure after an upgrade.
        Event::OperatorsReady {
            release, versions, ..
        } => Some((
            Detail::Output,
            format!(
                "operators at release {}: {}",
                crate::output::sanitize(release),
                versions
                    .iter()
                    .map(|(operator, version)| format!("{operator} {version}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
        _ => None,
    }
}

/// The whole rendered command behind a prefix. The log shows only its first line, so the report is
/// the one place a multi-line script that failed can be read as it ran.
fn whole_command(prefix: &str, command: &str) -> String {
    format!("{prefix}{}", crate::output::sanitize(command).trim_end())
}

/// Both streams as `out |` / `err |` lines, blank lines dropped.
fn labelled_streams(stdout: &str, stderr: &str) -> String {
    crate::output::stream_lines(stdout, stderr)
        .iter()
        .map(|(label, line)| format!("{label} | {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}
