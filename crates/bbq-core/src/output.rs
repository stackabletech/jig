use crate::events::Event;

pub fn format_event(event: &Event) -> String {
    match event {
        Event::ScenarioStarted { name, namespace } => {
            format!("[{name}] Starting (namespace: {namespace})")
        }
        Event::TaskStarted { task_id } => {
            format!("[{task_id}] Starting")
        }
        Event::TaskCompleted { task_id } => {
            format!("[{task_id}] Done")
        }
        Event::TaskFailed { task_id, error } => {
            format!("[{task_id}] FAILED: {error}")
        }
        Event::TaskSkipped { task_id, reason } => {
            format!("[{task_id}] Skipped: {reason}")
        }
        Event::ManifestApplying { task_id, path } => {
            format!("[{task_id}] Applying {path}...")
        }
        Event::ManifestApplied { task_id, path } => {
            format!("[{task_id}] Applied {path}")
        }
        Event::AssertionPolling {
            task_id,
            kind,
            name,
        } => {
            format!("[{task_id}] Asserting {kind}/{name}...")
        }
        Event::AssertionMatched {
            task_id,
            kind,
            name,
            elapsed,
        } => {
            format!(
                "[{task_id}] Asserting {kind}/{name}... ok ({:.1}s)",
                elapsed.as_secs_f64()
            )
        }
        Event::AssertionFailed {
            task_id,
            kind,
            name,
            diff,
        } => {
            format!("[{task_id}] Asserting {kind}/{name}... FAILED\n{diff}")
        }
        Event::RunStarted { task_id, command } => {
            let short = command.lines().next().unwrap_or(command);
            format!("[{task_id}] Running: {short}")
        }
        Event::RunCompleted {
            task_id,
            exit_code,
        } => {
            format!("[{task_id}] Command exited {exit_code}")
        }
        Event::RunFailed { task_id, error } => {
            format!("[{task_id}] Command FAILED: {error}")
        }
        Event::ScenarioCompleted { passed, elapsed } => {
            let status = if *passed { "PASSED" } else { "FAILED" };
            format!("Scenario {status} ({:.1}s)", elapsed.as_secs_f64())
        }
        Event::CleanupStarted => "Cleaning up...".to_string(),
        Event::CleanupCompleted => "Cleanup done".to_string(),
    }
}
