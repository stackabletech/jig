use std::time::Duration;

#[derive(Debug, Clone)]
pub enum Event {
    ScenarioStarted {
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
    /// A task ran *because* its `if:` held. The skip case is already reported; without this the
    /// passing case is invisible, so "why did this run" has no answer in the output.
    TaskConditionMet {
        task_id: String,
        condition: String,
    },
    TaskSkipped {
        task_id: String,
        reason: String,
    },
    ManifestApplying {
        task_id: String,
        path: String,
    },
    ManifestApplied {
        task_id: String,
        path: String,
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
    /// A `remains:` window has started. Emitted so the live view does not sit silent for it — with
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
    AssertionFailed {
        task_id: String,
        kind: String,
        name: String,
        diff: String,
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
    AssertStarted {
        task_id: String,
        command: String,
    },
    /// `stdout`/`stderr` are from the attempt that passed.
    AssertPassed {
        task_id: String,
        command: String,
        elapsed: Duration,
        stdout: String,
        stderr: String,
    },
    /// `stdout`/`stderr` are from the last attempt before the deadline.
    AssertFailed {
        task_id: String,
        command: String,
        error: String,
        elapsed: Duration,
        stdout: String,
        stderr: String,
    },
    ScenarioCompleted {
        passed: bool,
        elapsed: Duration,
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
    },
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
}
