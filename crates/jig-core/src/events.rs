//! Everything a run says about itself, as it happens.
//!
//! Three things consume this stream and each is a separate path: [`crate::output`] for a plain run,
//! [`crate::live`] for the live view and [`crate::telemetry`] for spans. Adding a variant means
//! visiting all three, and two of them will fail to compile until you do: [`crate::live`] is the
//! exception, because a row's subtree is built from the events it recognises and has to ignore the
//! rest. That is the one to check by hand.
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use crate::reactor::{NamespaceCondition, Remaining};

/// How a step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    Passed,
    Failed,
    /// Stopped by the interrupt, so it reached no verdict. The task it belongs to is cancelled.
    Cancelled,
}

/// What a combination the case's `known_defect:` covers came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownDefectVerdict {
    /// A task failed, as the defect predicts. The combination passes.
    ExpectedFailure,
    /// Every task passed, so the defect may be fixed. The combination fails.
    UnexpectedPass,
}

impl KnownDefectVerdict {
    /// The name `--report-json` and `--otlp` use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExpectedFailure => "expected_failure",
            Self::UnexpectedPass => "unexpected_pass",
        }
    }
}

/// A combination's [`KnownDefectVerdict`], with the defect it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownDefectOutcome {
    /// `None` for an expected failure whose teardown then failed it under `teardown:
    /// must_succeed`, which is an ordinary failure.
    pub verdict: Option<KnownDefectVerdict>,
    pub reference: String,
    pub reason: String,
}

/// How the API server answered a request a `rejected:` step expected it to refuse, or how the
/// step's command exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectionOutcome {
    /// Refused, with the expected text. The step passes.
    Rejected,
    /// The request went through, or the command exited 0.
    Accepted,
    /// Refused, or exited non-zero, without the expected text.
    RejectedOtherwise,
}

impl RejectionOutcome {
    /// The name `--report-json` and `--otlp` use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rejected => "rejected",
            Self::Accepted => "accepted",
            Self::RejectedOtherwise => "rejected-otherwise",
        }
    }
}

/// What an `http:` step's request got back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpAnswer {
    Status {
        code: u16,
        /// The first [`crate::http::BODY_PREVIEW_CHARS`] characters.
        body: String,
    },
    /// No HTTP answer.
    NoAnswer {
        /// jig's name for the failure, as `rejected:` takes it. `None` for one it has no name for.
        failure: Option<String>,
        /// What the client said.
        raw: String,
    },
}

#[derive(Debug, Clone)]
pub enum Event {
    ScenarioStarted {
        name: String,
        namespace: String,
    },
    /// One of the case's `namespaces:`, created after the run's own and with its labels.
    NamespaceCreated {
        /// As `namespaces:` declares it.
        name: String,
        namespace: String,
    },
    TaskStarted {
        task_id: String,
    },
    TaskCompleted {
        task_id: String,
    },
    TaskFailed {
        task_id: String,
        error: String,
    },
    /// A task ran *because* its `if:` held. The skip case is already reported. Without this the
    /// passing case is invisible, so "why did this run" has no answer in the output.
    TaskConditionMet {
        task_id: String,
        condition: String,
    },
    TaskSkipped {
        task_id: String,
        reason: String,
    },
    /// The task was running when the run was interrupted, and stopped because of it.
    ///
    /// Neither failed nor skipped, and its dependents are never reported: the run starts nothing
    /// after it. `reason` is what the task was doing when it stopped.
    TaskCancelled {
        task_id: String,
        reason: String,
    },
    /// A step began. Carries its position so the live view can mark the right row rather than
    /// inferring which step an event belongs to.
    StepStarted {
        task_id: String,
        index: usize,
        label: String,
    },
    /// A step with `as:` got its ServiceAccount's token, and makes its requests and runs its
    /// commands with it from here on. Follows `StepStarted`.
    ActingAs {
        task_id: String,
        index: usize,
        /// As `as:` writes it, such as `tenant/intruder`.
        account: String,
        /// The ServiceAccount's namespace, as created.
        namespace: String,
    },
    /// How many assertions a `manifests:` step turned out to hold. Separate from `StepStarted`
    /// because it is only known after the file is parsed, and a step row that says `12/17` is the
    /// difference between progress and a row that reads "running" for three minutes.
    StepItems {
        task_id: String,
        index: usize,
        total: usize,
    },
    StepFinished {
        task_id: String,
        index: usize,
        outcome: StepOutcome,
    },
    ManifestApplying {
        task_id: String,
        path: String,
    },
    ManifestApplied {
        task_id: String,
        path: String,
    },
    /// An assertion has not come true yet, with what is currently wrong.
    ///
    /// Emitted while polling, and re-emitted only when the detail changes, so a converging value
    /// shows progress while a stuck one says itself once.
    AssertionRetrying {
        task_id: String,
        detail: String,
    },
    Patched {
        task_id: String,
        /// `Kind/name`, as the step labelled it.
        target: String,
    },
    /// A step with `rejected:` is sending a request the API server has to refuse, or running a
    /// command that has to fail. For a command it follows `RunStarted` or `CheckStarted`.
    RejectionExpected {
        task_id: String,
        /// `apply <path>`, `patch Kind/name`, or `run`/`check` and the command's first line.
        request: String,
        expected: crate::config::Refusal,
    },
    /// The API server answered the request of a `RejectionExpected`, or the command exited.
    ///
    /// Never sent for a command the deadline ended, or for a request that got no answer: neither is
    /// a refusal, nor an acceptance.
    RejectionAnswered {
        task_id: String,
        /// `Kind/name` of the object the request was for. `None` for a command, which its
        /// `RunStarted` or `CheckStarted` named.
        object: Option<String>,
        outcome: RejectionOutcome,
        /// The API server's answer, or for a command the first line of its output that has the
        /// text, or else how it exited. For an `http:` request, jig's name for how it got no
        /// answer, or the `HTTP <status>` it got. `None` when an API request or a command went
        /// through.
        message: Option<String>,
    },
    /// A `delete:` step deleted these objects of one kind. `window` is how long each has to come
    /// back, when the step expects that, and a `Recreated` follows for each one that does.
    Deleted {
        task_id: String,
        kind: String,
        names: Vec<String>,
        window: Option<Duration>,
    },
    /// An object a `delete:` step deleted exists again under its name, with a new UID.
    Recreated {
        task_id: String,
        kind: String,
        name: String,
        /// Since the deletion.
        elapsed: Duration,
    },
    /// An apply is held until the cluster serves its kind, for at most `limit`. Sent only when
    /// the first check finds the kind missing, and followed by `KindServed` unless the step fails.
    KindWaiting {
        task_id: String,
        api_version: String,
        kind: String,
        limit: Duration,
    },
    KindServed {
        task_id: String,
        api_version: String,
        kind: String,
        elapsed: Duration,
    },
    AssertionPolling {
        task_id: String,
        kind: String,
        name: String,
    },
    AssertionMatched {
        task_id: String,
        kind: String,
        name: String,
        elapsed: Duration,
    },
    /// A `vars:` binding was read. Printed because a run that behaves differently for a value it
    /// never mentioned is the same failure mode cluster facts were made to avoid.
    VarBound {
        task_id: String,
        name: String,
        value: String,
    },
    /// A step's `bind:` bound its command's output. Follows the step's `RunCompleted` or
    /// `CheckPassed`.
    ValueBound {
        task_id: String,
        name: String,
        /// `None` for a secret.
        value: Option<String>,
    },
    /// A task reads a value bound by a task it needs. Sent before the task's first step, once per
    /// value its scenario entry or its manifest files read.
    ValueCarried {
        task_id: String,
        name: String,
        /// `None` for a secret.
        value: Option<String>,
        /// The task whose step bound it.
        from_task: String,
    },
    /// A `remains:` window has started. Emitted so the live view does not sit silent for it: with
    /// nothing printed, holding for thirty seconds is indistinguishable from being stuck.
    Holding {
        task_id: String,
        what: String,
        window: Duration,
    },
    /// A `remains:` window elapsed with the claim still true. Worth its own line on a *passing*
    /// run: without it there is no way to tell the hold happened from `remains:` being ignored.
    Held {
        task_id: String,
        what: String,
        window: Duration,
    },
    /// A `helm:` step started. Charts are slow and helm prints nothing until it finishes, so
    /// without this the live view sits silent through the longest step in the task.
    HelmInstalling {
        task_id: String,
        release: String,
        chart: String,
    },
    HelmInstalled {
        task_id: String,
        release: String,
        elapsed: Duration,
    },
    /// An `operators:` step found each operator running the version its release names, after
    /// running stackablectl, which `RunStarted` and `RunCompleted` report.
    OperatorsReady {
        task_id: String,
        release: String,
        /// By operator, as stackablectl names it.
        versions: BTreeMap<String, String>,
        /// Since the step started, the stackablectl call included.
        elapsed: Duration,
    },
    /// An `operator:` step scaled an operator's Deployment to 0 and found its pods gone.
    OperatorStopped {
        task_id: String,
        /// As the step names it, the Service of its conversion webhook.
        operator: String,
        namespace: String,
        deployment: String,
        /// What the Deployment had before, which a start restores.
        replicas: i64,
    },
    /// An operator a task stopped runs again: by an `operator: {start: X}` step, or at the end of
    /// the task that stopped it.
    OperatorStarted {
        task_id: String,
        operator: String,
        namespace: String,
        deployment: String,
        replicas: i64,
        /// How the task ended, for a start at its end: `passed`, `failed` or `cancelled`. `None`
        /// for a `start:` step.
        restored_after: Option<String>,
        /// Set when something else changed `spec.replicas` while it was stopped, which the start
        /// left as it was.
        changed: Option<i64>,
        /// Whether it waited until the Deployment was available. A start after an interrupt only
        /// sends the patch.
        waited: bool,
    },
    AssertionFailed {
        task_id: String,
        kind: String,
        name: String,
        diff: String,
    },
    /// An `http:` step's request was answered, or got no answer. Follows its `RunStarted` or
    /// `CheckStarted`, and for a `check:` covers only the attempt that ended it: the attempts before
    /// are its `AssertionRetrying`.
    HttpAnswered {
        task_id: String,
        /// The `control:` request, which is sent before the step's own.
        control: bool,
        method: String,
        /// As rendered. jig refuses a URL carrying credentials.
        url: String,
        answer: HttpAnswer,
    },
    /// A `log:` step read one container's log. Follows its `RunStarted` or `CheckStarted`, one
    /// per container, and for a `check:` covers only the attempt that ended it.
    LogRead {
        task_id: String,
        pod: String,
        container: String,
        lines: usize,
        /// The log went on past [`crate::log::LOG_CAP_BYTES`], and the rest was not read.
        cut: bool,
    },
    /// A command's `control:` ran, before the step's own command. Follows its `RunStarted` or
    /// `CheckStarted`, and for a `check:` covers only the attempt that ended it.
    ControlRan {
        task_id: String,
        /// As rendered, with the variables the control sets.
        command: String,
        /// Who it ran as when not as the step: a ServiceAccount as `as:` writes it, or `jig` for
        /// `as: null`.
        account: Option<String>,
        exit_code: i32,
        stdout: String,
        stderr: String,
    },
    RunStarted {
        task_id: String,
        command: String,
    },
    RunCompleted {
        task_id: String,
        exit_code: i32,
        stdout: String,
        stderr: String,
    },
    RunFailed {
        task_id: String,
        error: String,
        stdout: String,
        stderr: String,
    },
    CheckStarted {
        task_id: String,
        command: String,
    },
    /// `stdout`/`stderr` are from the attempt that passed.
    CheckPassed {
        task_id: String,
        command: String,
        elapsed: Duration,
        stdout: String,
        stderr: String,
    },
    /// `stdout`/`stderr` are from the last attempt before the deadline, or the attempt that broke a
    /// `remains:` window.
    CheckFailed {
        task_id: String,
        command: String,
        error: String,
        elapsed: Duration,
        stdout: String,
        stderr: String,
    },
    /// `cancelled` as in `RunResult`: an interrupted scenario is never `passed`, and it did not
    /// fail either. `known_defect` as in `RunResult`.
    ScenarioCompleted {
        passed: bool,
        cancelled: bool,
        elapsed: Duration,
        known_defect: Option<KnownDefectOutcome>,
    },
    /// Under `--pause-on-failure`: a task failed, every task has ended, and the scenario waits
    /// before teardown for an answer at the terminal. `namespaces` is the run's own first.
    /// `failed` is each failed task with its error.
    Paused {
        namespaces: Vec<String>,
        failed: Vec<(String, String)>,
    },
    /// The scenario failed and its namespace holds nothing the run created, so `--cleanup
    /// on-success` deletes it rather than keeping it. Always followed by `CleanupStarted`.
    NamespaceEmpty,
    /// What the namespace's pods ran when the tasks were done, read before teardown: each image as
    /// a container status names it, to the `imageID`s it resolved to. Not sent when the pods could
    /// not be read or there were none.
    PodImages {
        images: BTreeMap<String, BTreeSet<String>>,
    },
    /// The scenario failed and `--dump-dir` is set, so the namespace's state is being written to
    /// `path` before teardown. Always followed by `StateDumped`.
    StateDumpStarted {
        path: String,
    },
    /// `problems` names what could not be written, including a dump stopped by its time limit. The
    /// rest is in `path`, which is `None` when the directory could not be created at all.
    StateDumped {
        path: Option<String>,
        elapsed: Duration,
        problems: Vec<String>,
    },
    CleanupStarted,
    /// Timed separately from the scenario: `ScenarioCompleted.elapsed` is how long the *test* took
    /// and stays comparable between runs, but teardown is a large enough share of the wall clock
    /// (15.3s of 37.6s on `zk-smoke`) that leaving it out of the output loses it entirely.
    CleanupCompleted {
        elapsed: Duration,
    },
    CleanupFailed {
        error: String,
        /// `Some` when teardown had deleted the namespace and it was still terminating, carrying
        /// what the namespace controller said holds it.
        terminating: Option<Vec<NamespaceCondition>>,
        /// `Some` alongside `terminating`: what was still in the namespace.
        remaining: Option<Remaining>,
        /// The namespaces are gone, and what failed came after them: removing the operators of the
        /// case's `operators:`.
        namespace_gone: bool,
    },
    /// Something teardown could not do but carried on past, such as a delete the cluster refused.
    /// Whatever it names may be left on the cluster.
    CleanupWarning {
        message: String,
    },
}

impl Event {
    /// Which task this event belongs to, where that is meaningful.
    ///
    /// Scenario- and cleanup-level events belong to no task and return `None`.
    pub fn task_id(&self) -> Option<&str> {
        match self {
            Self::TaskStarted { task_id }
            | Self::TaskCompleted { task_id }
            | Self::TaskFailed { task_id, .. }
            | Self::TaskConditionMet { task_id, .. }
            | Self::TaskSkipped { task_id, .. }
            | Self::TaskCancelled { task_id, .. }
            | Self::StepStarted { task_id, .. }
            | Self::ActingAs { task_id, .. }
            | Self::StepItems { task_id, .. }
            | Self::StepFinished { task_id, .. }
            | Self::ManifestApplying { task_id, .. }
            | Self::ManifestApplied { task_id, .. }
            | Self::AssertionRetrying { task_id, .. }
            | Self::Patched { task_id, .. }
            | Self::RejectionExpected { task_id, .. }
            | Self::RejectionAnswered { task_id, .. }
            | Self::Deleted { task_id, .. }
            | Self::Recreated { task_id, .. }
            | Self::KindWaiting { task_id, .. }
            | Self::KindServed { task_id, .. }
            | Self::AssertionPolling { task_id, .. }
            | Self::AssertionMatched { task_id, .. }
            | Self::AssertionFailed { task_id, .. }
            | Self::VarBound { task_id, .. }
            | Self::ValueBound { task_id, .. }
            | Self::ValueCarried { task_id, .. }
            | Self::Holding { task_id, .. }
            | Self::Held { task_id, .. }
            | Self::HelmInstalling { task_id, .. }
            | Self::HelmInstalled { task_id, .. }
            | Self::OperatorsReady { task_id, .. }
            | Self::OperatorStopped { task_id, .. }
            | Self::OperatorStarted { task_id, .. }
            | Self::HttpAnswered { task_id, .. }
            | Self::LogRead { task_id, .. }
            | Self::ControlRan { task_id, .. }
            | Self::RunStarted { task_id, .. }
            | Self::RunCompleted { task_id, .. }
            | Self::RunFailed { task_id, .. }
            | Self::CheckStarted { task_id, .. }
            | Self::CheckPassed { task_id, .. }
            | Self::CheckFailed { task_id, .. } => Some(task_id),
            Self::ScenarioStarted { .. }
            | Self::NamespaceCreated { .. }
            | Self::ScenarioCompleted { .. }
            | Self::NamespaceEmpty
            | Self::Paused { .. }
            | Self::PodImages { .. }
            | Self::StateDumpStarted { .. }
            | Self::StateDumped { .. }
            | Self::CleanupStarted
            | Self::CleanupCompleted { .. }
            | Self::CleanupFailed { .. }
            | Self::CleanupWarning { .. } => None,
        }
    }
}

impl Event {
    /// Applies `replace` to every text the event carries that came from outside jig's own
    /// vocabulary: commands, their output, errors and messages. For removing a secret's value
    /// before anything prints or keeps the event.
    ///
    /// Exhaustive, so a new variant cannot carry a secret past it unseen. The `rejected:` text and
    /// the namespace conditions and remaining objects of a failed teardown are left out: the first
    /// is the scenario's own, and the others are what the API server says about objects.
    pub fn replace_text(&mut self, replace: &dyn Fn(&mut String)) {
        let all = |texts: &mut [&mut String]| texts.iter_mut().for_each(|text| replace(text));
        match self {
            Self::ScenarioStarted { name, namespace }
            | Self::NamespaceCreated { name, namespace } => all(&mut [name, namespace]),
            Self::TaskStarted { task_id } | Self::TaskCompleted { task_id } => all(&mut [task_id]),
            Self::TaskFailed { task_id, error } => all(&mut [task_id, error]),
            Self::TaskConditionMet { task_id, condition } => all(&mut [task_id, condition]),
            Self::TaskSkipped { task_id, reason } | Self::TaskCancelled { task_id, reason } => {
                all(&mut [task_id, reason]);
            }
            Self::StepStarted { task_id, label, .. } => all(&mut [task_id, label]),
            Self::ActingAs {
                task_id,
                account,
                namespace,
                ..
            } => all(&mut [task_id, account, namespace]),
            Self::StepItems { task_id, .. } | Self::StepFinished { task_id, .. } => {
                all(&mut [task_id]);
            }
            Self::ManifestApplying { task_id, path } | Self::ManifestApplied { task_id, path } => {
                all(&mut [task_id, path]);
            }
            Self::AssertionRetrying { task_id, detail } => all(&mut [task_id, detail]),
            Self::Patched { task_id, target } => all(&mut [task_id, target]),
            Self::RejectionExpected {
                task_id, request, ..
            } => all(&mut [task_id, request]),
            Self::RejectionAnswered {
                task_id,
                object,
                message,
                ..
            } => {
                all(&mut [task_id]);
                object.iter_mut().chain(message).for_each(replace);
            }
            Self::Deleted {
                task_id,
                kind,
                names,
                ..
            } => {
                all(&mut [task_id, kind]);
                names.iter_mut().for_each(replace);
            }
            Self::Recreated {
                task_id,
                kind,
                name,
                ..
            }
            | Self::AssertionPolling {
                task_id,
                kind,
                name,
            }
            | Self::AssertionMatched {
                task_id,
                kind,
                name,
                ..
            } => all(&mut [task_id, kind, name]),
            Self::KindWaiting {
                task_id,
                api_version,
                kind,
                ..
            }
            | Self::KindServed {
                task_id,
                api_version,
                kind,
                ..
            } => all(&mut [task_id, api_version, kind]),
            Self::VarBound {
                task_id,
                name,
                value,
            } => all(&mut [task_id, name, value]),
            Self::ValueBound {
                task_id,
                name,
                value,
            } => {
                all(&mut [task_id, name]);
                value.iter_mut().for_each(replace);
            }
            Self::ValueCarried {
                task_id,
                name,
                value,
                from_task,
            } => {
                all(&mut [task_id, name, from_task]);
                value.iter_mut().for_each(replace);
            }
            Self::Holding { task_id, what, .. } | Self::Held { task_id, what, .. } => {
                all(&mut [task_id, what]);
            }
            Self::HelmInstalling {
                task_id,
                release,
                chart,
            } => all(&mut [task_id, release, chart]),
            Self::HelmInstalled {
                task_id, release, ..
            }
            | Self::OperatorsReady {
                task_id, release, ..
            } => all(&mut [task_id, release]),
            Self::OperatorStopped {
                task_id,
                operator,
                namespace,
                deployment,
                ..
            }
            | Self::OperatorStarted {
                task_id,
                operator,
                namespace,
                deployment,
                ..
            } => all(&mut [task_id, operator, namespace, deployment]),
            Self::AssertionFailed {
                task_id,
                kind,
                name,
                diff,
            } => all(&mut [task_id, kind, name, diff]),
            Self::HttpAnswered {
                task_id,
                method,
                url,
                answer,
                ..
            } => {
                all(&mut [task_id, method, url]);
                match answer {
                    HttpAnswer::Status { body, .. } => replace(body),
                    HttpAnswer::NoAnswer { failure, raw } => {
                        failure.iter_mut().for_each(replace);
                        replace(raw);
                    }
                }
            }
            Self::LogRead {
                task_id,
                pod,
                container,
                ..
            } => all(&mut [task_id, pod, container]),
            Self::RunStarted { task_id, command } | Self::CheckStarted { task_id, command } => {
                all(&mut [task_id, command]);
            }
            Self::RunCompleted {
                task_id,
                stdout,
                stderr,
                ..
            } => all(&mut [task_id, stdout, stderr]),
            Self::RunFailed {
                task_id,
                error,
                stdout,
                stderr,
            } => all(&mut [task_id, error, stdout, stderr]),
            Self::CheckPassed {
                task_id,
                command,
                stdout,
                stderr,
                ..
            }
            | Self::ControlRan {
                task_id,
                command,
                stdout,
                stderr,
                ..
            } => all(&mut [task_id, command, stdout, stderr]),
            Self::CheckFailed {
                task_id,
                command,
                error,
                stdout,
                stderr,
                ..
            } => all(&mut [task_id, command, error, stdout, stderr]),
            Self::StateDumpStarted { path } => all(&mut [path]),
            Self::StateDumped { path, problems, .. } => {
                path.iter_mut().chain(problems).for_each(replace);
            }
            Self::CleanupFailed { error, .. } => all(&mut [error]),
            Self::CleanupWarning { message } => all(&mut [message]),
            Self::Paused { failed, .. } => {
                for (task_id, error) in failed {
                    all(&mut [task_id, error]);
                }
            }
            Self::ScenarioCompleted { .. }
            | Self::NamespaceEmpty
            | Self::PodImages { .. }
            | Self::CleanupStarted
            | Self::CleanupCompleted { .. } => {}
        }
    }
}

/// What a matrix run reports. Combinations run concurrently, so every event carries the index of
/// the combination it belongs to and the caller decides how to present the interleaving.
#[derive(Debug, Clone)]
pub enum MatrixEvent {
    /// Emitted once up front so the reader can map indices to dimension values.
    Planned {
        total: usize,
        /// Dimension values per combination, structured so a reader can rebuild --set flags
        /// rather than parsing a display label back apart.
        combinations: Vec<Vec<(String, String)>>,
        /// Which attempt of its combination each index is, from 1. Every entry is 1 unless
        /// `--repeat` is above 1, and then `combinations` lists each combination once per attempt.
        attempts: Vec<usize>,
        /// `--repeat`, at least 1.
        repeat: usize,
        parallel: usize,
    },
    CombinationStarted {
        index: usize,
    },
    /// A scenario event from one combination, forwarded as it happens.
    Scenario {
        index: usize,
        event: Event,
    },
    CombinationFinished {
        index: usize,
        passed: bool,
        /// The test's duration, the same as `ScenarioCompleted.elapsed`. Teardown is not in it.
        elapsed: Duration,
    },
    /// The scenario could not run at all (bad config, unreachable cluster).
    CombinationErrored {
        index: usize,
        error: String,
    },
    CombinationSkipped {
        index: usize,
        reason: String,
    },
    /// This combination failed for a reason outside the test, so no further combination starts.
    /// Those already running finish. Emitted once per run, after the combination's own outcome.
    Stopped {
        index: usize,
        reason: String,
    },
}
