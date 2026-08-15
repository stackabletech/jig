use bbq_core::config::{Step, Task};
use bbq_core::dag::TaskDag;

fn task(id: &str, needs: &[&str], steps: Vec<Step>) -> Task {
    Task {
        id: id.to_string(),
        needs: needs.iter().map(|s| s.to_string()).collect(),
        timeout: None,
        steps,
        if_condition: None,
        vars: Default::default(),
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
    let tasks = vec![
        task("a", &["b"], vec![]),
        task("b", &["a"], vec![]),
    ];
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
    let tasks = vec![
        task("a", &[], vec![]),
        task("b", &["a"], vec![]),
    ];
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
