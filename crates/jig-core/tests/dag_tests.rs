use std::collections::HashMap;

use jig_core::{
    config::{Step, Task},
    dag::TaskDag,
};

fn task(id: &str, needs: &[&str], steps: Vec<Step>) -> Task {
    Task {
        id: id.to_string(),
        needs: needs.iter().map(std::string::ToString::to_string).collect(),
        timeout: None,
        steps,
        if_condition: None,
        vars: HashMap::default(),
    }
}

#[test]
fn build_linear_dag() {
    let tasks = vec![
        task("a", &[], vec![]),
        task("b", &["a"], vec![]),
        task("c", &["b"], vec![]),
    ];
    let dag = TaskDag::build(&tasks).unwrap();
    let ready = dag.ready_tasks();
    assert_eq!(ready, vec!["a"]);
}

#[test]
fn build_parallel_dag() {
    let tasks = vec![
        task("a", &[], vec![]),
        task("b", &[], vec![]),
        task("c", &["a", "b"], vec![]),
    ];
    let dag = TaskDag::build(&tasks).unwrap();
    let mut ready = dag.ready_tasks();
    ready.sort();
    assert_eq!(ready, vec!["a", "b"]);
}

#[test]
fn detect_cycle() {
    let tasks = vec![task("a", &["b"], vec![]), task("b", &["a"], vec![])];
    let result = TaskDag::build(&tasks);
    assert!(result.is_err());
    let err = format!("{}", result.unwrap_err());
    assert!(err.contains("cycle"));
}

#[test]
fn detect_missing_dependency() {
    let tasks = vec![task("a", &["nonexistent"], vec![])];
    let result = TaskDag::build(&tasks);
    assert!(result.is_err());
}

#[test]
fn mark_complete_unblocks_dependents() {
    let tasks = vec![task("a", &[], vec![]), task("b", &["a"], vec![])];
    let mut dag = TaskDag::build(&tasks).unwrap();
    assert_eq!(dag.ready_tasks(), vec!["a"]);
    dag.mark_completed("a");
    assert_eq!(dag.ready_tasks(), vec!["b"]);
}

#[test]
fn mark_failed_skips_dependents() {
    let tasks = vec![
        task("a", &[], vec![]),
        task("b", &["a"], vec![]),
        task("c", &["b"], vec![]),
    ];
    let mut dag = TaskDag::build(&tasks).unwrap();
    dag.mark_failed("a");
    assert!(dag.ready_tasks().is_empty());
    assert!(dag.is_skipped("b"));
    assert!(dag.is_skipped("c"));
}

#[test]
fn diamond_dependency() {
    let tasks = vec![
        task("a", &[], vec![]),
        task("b", &["a"], vec![]),
        task("c", &["a"], vec![]),
        task("d", &["b", "c"], vec![]),
    ];
    let mut dag = TaskDag::build(&tasks).unwrap();
    assert_eq!(dag.ready_tasks(), vec!["a"]);
    dag.mark_completed("a");
    let mut ready = dag.ready_tasks();
    ready.sort();
    assert_eq!(ready, vec!["b", "c"]);
    dag.mark_completed("b");
    assert_eq!(dag.ready_tasks(), vec!["c"]); // d still blocked by c
    dag.mark_completed("c");
    assert_eq!(dag.ready_tasks(), vec!["d"]);
}

/// Unblocked tasks run in the order the scenario declares them, not alphabetically.
///
/// Sorting by id put `install-opa` before `install-postgres` for no reason a reader could name,
/// while the live view listed them the other way round because it shows file order — so the ticks
/// lit up in an order that did not match the list they were in.
#[test]
fn ready_tasks_come_back_in_declaration_order() {
    let tasks = vec![
        task("zebra", &[], vec![]),
        task("apple", &[], vec![]),
        task("mango", &[], vec![]),
    ];
    let dag = TaskDag::build(&tasks).unwrap();

    assert_eq!(dag.ready_tasks(), vec!["zebra", "apple", "mango"]);
}

/// Declaration order applies to whatever is unblocked *now*, so a task whose dependency finishes
/// late still takes its declared position among the tasks it is ready alongside.
#[test]
fn declaration_order_survives_dependencies_completing() {
    let tasks = vec![
        task("zebra", &["gate"], vec![]),
        task("gate", &[], vec![]),
        task("apple", &["gate"], vec![]),
    ];
    let mut dag = TaskDag::build(&tasks).unwrap();

    assert_eq!(dag.ready_tasks(), vec!["gate"]);
    dag.mark_completed("gate");
    assert_eq!(dag.ready_tasks(), vec!["zebra", "apple"]);
}

/// Two tasks with one id is a copy-paste error the DAG cannot represent: `states` and `declared`
/// are keyed by id, so the second collapses into the first's bookkeeping while `graph` keeps two
/// nodes. The executor then resolves the id with `.find()`, runs the first task, marks the single
/// state entry done, and reports a pass for a task that never ran.
#[test]
fn two_tasks_with_the_same_id_are_rejected() {
    let tasks = vec![task("install", &[], vec![]), task("install", &[], vec![])];

    let error = TaskDag::build(&tasks).expect_err("a duplicate id must be rejected");
    let message = error.to_string();
    assert!(
        message.contains("install"),
        "the error must name the duplicated id: {message}"
    );
}
