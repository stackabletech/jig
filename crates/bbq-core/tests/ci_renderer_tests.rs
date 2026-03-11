use bbq_core::ci_renderer::CiRenderer;
use bbq_core::events::Event;
use std::time::Duration;

#[test]
fn ci_renderer_formats_passed_combination() {
    let mut renderer = CiRenderer::new();

    let label = "zk-smoke [use_tls=false]".to_string();
    renderer.on_event(&label, &Event::ScenarioStarted {
        name: "zk-smoke".to_string(),
        namespace: "bbq-zk-smoke-abc".to_string(),
    });
    renderer.on_event(&label, &Event::TaskStarted {
        task_id: "setup".to_string(),
    });
    renderer.on_event(&label, &Event::TaskCompleted {
        task_id: "setup".to_string(),
    });
    renderer.on_event(&label, &Event::ScenarioCompleted {
        passed: true,
        elapsed: Duration::from_secs_f64(2.5),
    });

    let output = renderer.finish_combination(&label);
    assert!(output.contains("zk-smoke [use_tls=false]"));
    assert!(output.contains("setup"));
    assert!(output.contains("PASSED"));
}

#[test]
fn ci_renderer_formats_failed_combination() {
    let mut renderer = CiRenderer::new();

    let label = "zk-smoke [use_tls=true]".to_string();
    renderer.on_event(&label, &Event::ScenarioStarted {
        name: "zk-smoke".to_string(),
        namespace: "bbq-zk-smoke-def".to_string(),
    });
    renderer.on_event(&label, &Event::TaskStarted {
        task_id: "install-zk".to_string(),
    });
    renderer.on_event(&label, &Event::TaskFailed {
        task_id: "install-zk".to_string(),
        error: "assertion timeout".to_string(),
    });
    renderer.on_event(&label, &Event::ScenarioCompleted {
        passed: false,
        elapsed: Duration::from_secs_f64(60.0),
    });

    let output = renderer.finish_combination(&label);
    assert!(output.contains("FAILED"));
    assert!(output.contains("assertion timeout"));
}

#[test]
fn ci_renderer_summary() {
    let renderer = CiRenderer::new();
    let summary = renderer.format_summary(3, 1);
    assert!(summary.contains("3 passed"));
    assert!(summary.contains("1 failed"));
}
