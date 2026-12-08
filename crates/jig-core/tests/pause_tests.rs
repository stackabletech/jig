use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario, Task},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    pause::{PauseGate, Resume},
    reactor::MockReactor,
};
use rstest::rstest;
use tokio::sync::mpsc;

fn opts(cleanup: CleanupMode, gate: Option<Arc<PauseGate>>) -> RunOptions {
    RunOptions {
        pause_on_failure: gate,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    }
}

fn config() -> RunConfig {
    RunConfig::from(Config {
        operators: std::collections::BTreeMap::new(),
        teardown: None,
        consts: HashMap::new(),
        dimensions: HashMap::new(),
        presets: HashMap::new(),
        default_preset: None,
        namespace: jig_core::config::NamespaceConfig::default(),
        cluster_scoped: jig_core::config::ClusterScopedConfig::default(),
        unserved_kinds: jig_core::config::UnservedKindsConfig::default(),
    })
}

/// `broken` fails without a command: its `if:` cannot be evaluated. `fine` passes.
fn scenario(broken: bool) -> Scenario {
    Scenario {
        teardown: None,
        exclusive: false,
        namespaces: vec![],
        dimensions: vec![],
        consts: HashMap::default(),
        tasks: vec![Task {
            id: if broken { "broken" } else { "fine" }.to_string(),
            needs: vec![],
            timeout: None,
            steps: vec![],
            if_condition: broken.then(|| "dimensions.nosuch | length > 0".to_string()),
            vars: HashMap::default(),
        }],
        known_defect: None,
    }
}

/// Runs the scenario and answers its pause with `resume`, returning the events and how many
/// namespaces were deleted while it waited.
async fn run_and_answer(
    cleanup: CleanupMode,
    resume: Resume,
) -> (Vec<Event>, usize, Arc<MockReactor>) {
    let reactor = Arc::new(MockReactor::new());
    let gate = Arc::new(PauseGate::default());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = {
        let (reactor, gate) = (reactor.clone(), gate.clone());
        tokio::spawn(async move {
            Runner::new(reactor)
                .run_scenario(
                    "test",
                    &scenario(true),
                    &config(),
                    Path::new("."),
                    &opts(cleanup, Some(gate)),
                    &HashMap::new(),
                    &jig_core::facts::ClusterFacts::detect(&[]),
                    tx,
                )
                .await
        })
    };

    let mut events = Vec::new();
    loop {
        let event = rx.recv().await.expect("the scenario must pause");
        let paused = matches!(event, Event::Paused { .. });
        events.push(event);
        if paused {
            break;
        }
    }
    // Nothing happens until the answer, however long that takes.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(gate.is_waiting());
    assert!(
        rx.try_recv().is_err(),
        "nothing may happen during the pause"
    );
    let deleted_while_paused = reactor.deleted_namespaces().len();

    gate.answer(resume);
    let result = run
        .await
        .expect("the scenario task must not panic")
        .expect("the scenario must run");
    assert!(!result.passed);
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    (events, deleted_while_paused, reactor)
}

#[tokio::test]
async fn a_failed_scenario_pauses_before_teardown_and_says_where_and_what() {
    let (events, deleted_while_paused, _) =
        run_and_answer(CleanupMode::Always, Resume::TearDown).await;
    assert_eq!(deleted_while_paused, 0);
    let Some(Event::Paused { namespaces, failed }) =
        events.iter().find(|e| matches!(e, Event::Paused { .. }))
    else {
        unreachable!()
    };
    assert_eq!(namespaces.len(), 1);
    assert!(namespaces[0].starts_with("jig-test-"), "{namespaces:?}");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].0, "broken");
    assert!(failed[0].1.contains("if condition"), "{}", failed[0].1);
    let paused_at = events
        .iter()
        .position(|e| matches!(e, Event::Paused { .. }))
        .unwrap();
    let cleanup_at = events
        .iter()
        .position(|e| matches!(e, Event::CleanupStarted))
        .expect("Enter tears down");
    assert!(paused_at < cleanup_at);
}

#[rstest]
#[case::enter(Resume::TearDown, 1)]
#[case::end_of_input(Resume::Keep, 0)]
#[case::ctrl_c(Resume::KeepAndStop, 0)]
#[tokio::test]
async fn the_answer_decides_whether_cleanup_always_deletes(
    #[case] resume: Resume,
    #[case] deleted: usize,
) {
    let (events, _, reactor) = run_and_answer(CleanupMode::Always, resume).await;
    assert_eq!(reactor.deleted_namespaces().len(), deleted);
    assert_eq!(
        events.iter().any(|e| matches!(e, Event::CleanupStarted)),
        deleted == 1
    );
}

#[tokio::test]
async fn a_passing_scenario_does_not_pause() {
    let reactor = Arc::new(MockReactor::new());
    let gate = Arc::new(PauseGate::default());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor.clone())
        .run_scenario(
            "test",
            &scenario(false),
            &config(),
            Path::new("."),
            &opts(CleanupMode::Always, Some(gate.clone())),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .unwrap();
    assert!(result.passed);
    assert!(!gate.is_waiting());
    while let Ok(event) = rx.try_recv() {
        assert!(!matches!(event, Event::Paused { .. }));
    }
    assert_eq!(reactor.deleted_namespaces().len(), 1);
}

/// A combination whose teardown the prompt kept is reported as kept, under `--cleanup always` too.
#[tokio::test]
async fn the_report_names_a_namespace_kept_at_the_pause() {
    let (events, _, _) = run_and_answer(CleanupMode::Always, Resume::KeepAndStop).await;
    let mut report = jig_core::report::RunReport::new("test", Path::new("tests"), false);
    report.plan(0, Vec::new());
    for event in &events {
        report.observe(0, event);
    }
    report.finish(0, false, Duration::from_secs(1));
    assert_eq!(report.kept_namespaces(false), 1);
    let rendered = report.render(&jig_core::style::Style::plain(), false, false);
    assert!(
        !rendered.contains("deleted by --cleanup=always"),
        "{rendered}"
    );
}
