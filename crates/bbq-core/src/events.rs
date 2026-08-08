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
    },
    RunFailed {
        task_id: String,
        error: String,
    },
    AssertStarted {
        task_id: String,
        command: String,
    },
    AssertPassed {
        task_id: String,
        command: String,
        elapsed: Duration,
    },
    AssertFailed {
        task_id: String,
        command: String,
        error: String,
        elapsed: Duration,
    },
    ScenarioCompleted {
        passed: bool,
        elapsed: Duration,
    },
    CleanupStarted,
    CleanupCompleted,
    CleanupFailed {
        error: String,
    },
}
