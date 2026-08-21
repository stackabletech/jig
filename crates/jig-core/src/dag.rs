//! The task graph a case declares through `needs:`, and which task is runnable next.
//!
//! Rejects a dependency on a task nothing declares, and a cycle, before anything runs.
use std::collections::HashMap;

use anyhow::{Result, bail};
use petgraph::{
    algo::is_cyclic_directed,
    graph::{DiGraph, NodeIndex},
};

use crate::config::Task;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    Pending,
    Running,
    Completed,
    Failed,
    Skipped,
}

pub struct TaskDag {
    graph: DiGraph<String, ()>,
    node_indices: HashMap<String, NodeIndex>,
    states: HashMap<String, TaskState>,
    /// Where each task sits in the scenario file. Unblocked tasks run in this order.
    declared: HashMap<String, usize>,
}

impl std::fmt::Debug for TaskDag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Only the states: the graph, its indices and the declaration order are noise in a debug
        // print, and `finish_non_exhaustive` says there are more rather than implying not.
        f.debug_struct("TaskDag")
            .field("states", &self.states)
            .finish_non_exhaustive()
    }
}

impl TaskDag {
    pub fn build(tasks: &[Task]) -> Result<Self> {
        let mut graph = DiGraph::new();
        let mut node_indices = HashMap::new();
        let mut states = HashMap::new();

        let mut declared = HashMap::new();

        for (position, task) in tasks.iter().enumerate() {
            // A duplicate id cannot be represented: the maps below are keyed by it, so the second
            // task would collapse into the first's bookkeeping and never run, and the run would
            // report a pass for it.
            if node_indices.contains_key(&task.id) {
                bail!("two tasks share the id '{}'", task.id);
            }
            let idx = graph.add_node(task.id.clone());
            node_indices.insert(task.id.clone(), idx);
            states.insert(task.id.clone(), TaskState::Pending);
            declared.insert(task.id.clone(), position);
        }

        for task in tasks {
            let dependent_idx = node_indices[&task.id];
            for dep in &task.needs {
                let dep_idx = node_indices.get(dep).ok_or_else(|| {
                    anyhow::anyhow!(
                        "task '{}' depends on '{}' which does not exist",
                        task.id,
                        dep
                    )
                })?;
                graph.add_edge(*dep_idx, dependent_idx, ());
            }
        }

        if is_cyclic_directed(&graph) {
            bail!("task dependency graph contains a cycle");
        }

        Ok(Self {
            graph,
            node_indices,
            states,
            declared,
        })
    }

    pub fn ready_tasks(&self) -> Vec<String> {
        let mut ready = Vec::new();
        for (id, &state) in &self.states {
            if state != TaskState::Pending {
                continue;
            }
            let idx = self.node_indices[id];
            let all_deps_done = self
                .graph
                .neighbors_directed(idx, petgraph::Direction::Incoming)
                .all(|dep_idx| {
                    let dep_id = &self.graph[dep_idx];
                    matches!(
                        self.states[dep_id],
                        TaskState::Completed | TaskState::Skipped
                    )
                });
            if all_deps_done {
                ready.push(id.clone());
            }
        }
        // Declaration order, not alphabetical. A scenario is a written list, and running the
        // unblocked part of it in the order it is written is what a reader assumes — sorting by id
        // put `install-opa` before `install-postgres` for no reason anyone could name, while the
        // live view listed them the other way round because it shows file order.
        ready.sort_by_key(|id| self.declared.get(id).copied().unwrap_or(usize::MAX));
        ready
    }

    pub fn mark_running(&mut self, id: &str) {
        self.states.insert(id.to_string(), TaskState::Running);
    }

    pub fn mark_completed(&mut self, id: &str) {
        self.states.insert(id.to_string(), TaskState::Completed);
    }

    pub fn mark_failed(&mut self, id: &str) {
        self.states.insert(id.to_string(), TaskState::Failed);
        self.skip_dependents(id);
    }

    pub fn mark_skipped_conditional(&mut self, id: &str) {
        self.states.insert(id.to_string(), TaskState::Skipped);
        // Do NOT skip dependents — conditional skip is not failure
    }

    pub fn is_skipped(&self, id: &str) -> bool {
        self.states.get(id) == Some(&TaskState::Skipped)
    }

    pub fn is_done(&self) -> bool {
        self.states.values().all(|s| {
            matches!(
                s,
                TaskState::Completed | TaskState::Failed | TaskState::Skipped
            )
        })
    }

    pub fn summary(&self) -> (usize, usize, usize) {
        let mut passed = 0;
        let mut failed = 0;
        let mut skipped = 0;
        for state in self.states.values() {
            match state {
                TaskState::Completed => passed += 1,
                TaskState::Failed => failed += 1,
                TaskState::Skipped => skipped += 1,
                _ => {}
            }
        }
        (passed, failed, skipped)
    }

    fn skip_dependents(&mut self, id: &str) {
        let idx = self.node_indices[id];
        let dependents: Vec<NodeIndex> = self
            .graph
            .neighbors_directed(idx, petgraph::Direction::Outgoing)
            .collect();
        for dep_idx in dependents {
            let dep_id = self.graph[dep_idx].clone();
            if self.states[&dep_id] == TaskState::Pending {
                self.states.insert(dep_id.clone(), TaskState::Skipped);
                self.skip_dependents(&dep_id);
            }
        }
    }
}
