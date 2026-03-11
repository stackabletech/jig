use crate::events::Event;
use std::collections::HashMap;
use std::time::Duration;

struct CombinationState {
    task_results: Vec<TaskResult>,
    current_task: Option<String>,
}

struct TaskResult {
    task_id: String,
    outcome: TaskOutcome,
}

enum TaskOutcome {
    Passed(Duration),
    Failed(String),
    Skipped(String),
}

pub struct CiRenderer {
    combinations: HashMap<String, CombinationState>,
}

impl CiRenderer {
    pub fn new() -> Self {
        Self {
            combinations: HashMap::new(),
        }
    }

    pub fn on_event(&mut self, label: &str, event: &Event) {
        let state = self
            .combinations
            .entry(label.to_string())
            .or_insert_with(|| CombinationState {
                task_results: Vec::new(),
                current_task: None,
            });

        match event {
            Event::TaskStarted { task_id } => {
                state.current_task = Some(task_id.clone());
            }
            Event::TaskCompleted { task_id } => {
                state.task_results.push(TaskResult {
                    task_id: task_id.clone(),
                    outcome: TaskOutcome::Passed(Duration::ZERO),
                });
                state.current_task = None;
            }
            Event::TaskFailed { task_id, error } => {
                state.task_results.push(TaskResult {
                    task_id: task_id.clone(),
                    outcome: TaskOutcome::Failed(error.clone()),
                });
                state.current_task = None;
            }
            Event::TaskSkipped { task_id, reason } => {
                state.task_results.push(TaskResult {
                    task_id: task_id.clone(),
                    outcome: TaskOutcome::Skipped(reason.clone()),
                });
            }
            _ => {}
        }
    }

    pub fn finish_combination(&self, label: &str) -> String {
        let mut output = String::new();
        output.push_str(&format!("=== {label} ===\n"));

        if let Some(state) = self.combinations.get(label) {
            for result in &state.task_results {
                match &result.outcome {
                    TaskOutcome::Passed(_) => {
                        output.push_str(&format!("  {} ✓\n", result.task_id));
                    }
                    TaskOutcome::Failed(error) => {
                        output.push_str(&format!("  {} ✗\n", result.task_id));
                        for line in error.lines() {
                            output.push_str(&format!("    {line}\n"));
                        }
                    }
                    TaskOutcome::Skipped(reason) => {
                        output.push_str(&format!("  {} ○ skipped: {reason}\n", result.task_id));
                    }
                }
            }

            let any_failed = state
                .task_results
                .iter()
                .any(|r| matches!(r.outcome, TaskOutcome::Failed(_)));
            if any_failed {
                output.push_str("  FAILED\n");
            } else {
                output.push_str("  PASSED\n");
            }
        }

        output
    }

    pub fn format_summary(&self, passed: usize, failed: usize) -> String {
        format!("\n=== Summary: {passed} passed, {failed} failed ===\n")
    }
}
