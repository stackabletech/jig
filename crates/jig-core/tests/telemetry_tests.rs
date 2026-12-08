use std::time::Duration;

use jig_core::{events::Event, telemetry::Telemetry};
use opentelemetry::trace::Status;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};

/// A telemetry sink whose spans can be read back, so the tree is asserted rather than eyeballed in a
/// collector.
fn sink(case: &str) -> (Telemetry, InMemorySpanExporter) {
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    (Telemetry::with_provider(case, provider), exporter)
}

fn spans(exporter: &InMemorySpanExporter) -> Vec<SpanData> {
    exporter
        .get_finished_spans()
        .expect("the exporter must be readable")
}

#[expect(
    clippy::panic,
    reason = "a helper that cannot find the span under test has to fail loudly"
)]
fn named<'a>(spans: &'a [SpanData], name: &str) -> &'a SpanData {
    spans
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no span named {name:?}; got {:?}", names(spans)))
}

fn names(spans: &[SpanData]) -> Vec<String> {
    spans.iter().map(|s| s.name.to_string()).collect()
}

fn attribute(span: &SpanData, key: &str) -> Option<String> {
    span.attributes
        .iter()
        .find(|kv| kv.key.as_str() == key)
        .map(|kv| kv.value.to_string())
}

/// One passing task, to pin the shape of the tree everything else hangs off.
#[test]
fn a_run_nests_step_inside_task_inside_combination_inside_case() {
    let (telemetry, exporter) = sink("zk-smoke");
    telemetry.plan(0, vec![("zookeeper_version".into(), "3.9.4".into())]);

    telemetry.record(
        Some(0),
        &Event::ScenarioStarted {
            name: "zk-smoke".into(),
            namespace: "jig-zk-smoke-1234".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::TaskStarted {
            task_id: "install".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::StepStarted {
            task_id: "install".into(),
            index: 0,
            label: "manifests zookeeper.yaml".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::StepFinished {
            task_id: "install".into(),
            index: 0,
            outcome: jig_core::events::StepOutcome::Passed,
        },
    );
    telemetry.record(
        Some(0),
        &Event::TaskCompleted {
            task_id: "install".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::ScenarioCompleted {
            passed: true,
            cancelled: false,
            elapsed: Duration::from_secs(12),
            known_defect: None,
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let case = named(&spans, "case zk-smoke");
    let combination = named(&spans, "combination zookeeper_version=3.9.4");
    let task = named(&spans, "task install");
    let step = named(&spans, "step manifests zookeeper.yaml");

    assert_eq!(
        step.parent_span_id,
        task.span_context.span_id(),
        "step under task"
    );
    assert_eq!(
        task.parent_span_id,
        combination.span_context.span_id(),
        "task under combination"
    );
    assert_eq!(
        combination.parent_span_id,
        case.span_context.span_id(),
        "combination under case"
    );
    // One trace, so a collector shows the run as a single waterfall.
    assert_eq!(step.span_context.trace_id(), case.span_context.trace_id());
}

/// An expected failure is a pass to `test.case.result.status`, so the verdict and the defect are
/// jig's own attributes.
#[test]
fn a_known_defect_puts_its_verdict_and_ref_on_the_combination() {
    let (telemetry, exporter) = sink("trino-tls");
    telemetry.plan(0, vec![("use_internal_tls".into(), "true".into())]);
    telemetry.record(
        Some(0),
        &Event::ScenarioStarted {
            name: "trino-tls".into(),
            namespace: "jig-trino-tls-abcd".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::ScenarioCompleted {
            passed: true,
            cancelled: false,
            elapsed: Duration::from_secs(1),
            known_defect: Some(jig_core::events::KnownDefectOutcome {
                verdict: Some(jig_core::events::KnownDefectVerdict::ExpectedFailure),
                reference: "trino internal TLS".into(),
                reason: "not enforced".into(),
            }),
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let combination = named(&spans, "combination use_internal_tls=true");
    assert_eq!(
        attribute(combination, "jig.known_defect").as_deref(),
        Some("expected_failure")
    );
    assert_eq!(
        attribute(combination, "jig.known_defect.ref").as_deref(),
        Some("trino internal TLS")
    );
    assert_eq!(
        attribute(combination, "test.case.result.status").as_deref(),
        Some("pass")
    );
}

#[test]
fn a_combination_carries_its_dimensions_and_namespace() {
    let (telemetry, exporter) = sink("zk-smoke");
    telemetry.plan(
        0,
        vec![
            ("zookeeper_version".into(), "3.9.5".into()),
            ("use_server_tls".into(), "true".into()),
        ],
    );
    telemetry.record(
        Some(0),
        &Event::ScenarioStarted {
            name: "zk-smoke".into(),
            namespace: "jig-zk-smoke-abcd".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::ScenarioCompleted {
            passed: true,
            cancelled: false,
            elapsed: Duration::from_secs(1),
            known_defect: None,
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let combination = named(
        &spans,
        "combination zookeeper_version=3.9.5, use_server_tls=true",
    );
    assert_eq!(
        attribute(combination, "jig.dimension.zookeeper_version").as_deref(),
        Some("3.9.5")
    );
    assert_eq!(
        attribute(combination, "jig.dimension.use_server_tls").as_deref(),
        Some("true")
    );
    assert_eq!(
        attribute(combination, "k8s.namespace.name").as_deref(),
        Some("jig-zk-smoke-abcd")
    );
    assert_eq!(
        attribute(combination, "test.case.result.status").as_deref(),
        Some("pass")
    );
}

/// The question this feature exists to answer: which assertion failed, and what was wrong with it.
#[test]
fn a_failed_assertion_is_an_error_span_carrying_its_diff() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(
        None,
        &Event::TaskStarted {
            task_id: "check".into(),
        },
    );
    telemetry.record(
        None,
        &Event::StepStarted {
            task_id: "check".into(),
            index: 0,
            label: "manifests config.yaml".into(),
        },
    );
    telemetry.record(
        None,
        &Event::AssertionPolling {
            task_id: "check".into(),
            kind: "ConfigMap".into(),
            name: "demo-config".into(),
        },
    );
    telemetry.record(
        None,
        &Event::AssertionFailed {
            task_id: "check".into(),
            kind: "ConfigMap".into(),
            name: "demo-config".into(),
            diff: "data.variant is a, expected b".into(),
        },
    );
    telemetry.record(
        None,
        &Event::StepFinished {
            task_id: "check".into(),
            index: 0,
            outcome: jig_core::events::StepOutcome::Failed,
        },
    );
    telemetry.record(
        None,
        &Event::TaskFailed {
            task_id: "check".into(),
            error: "ConfigMap/demo-config never matched".into(),
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let assertion = named(&spans, "assert ConfigMap/demo-config");

    assert!(
        matches!(assertion.status, Status::Error { .. }),
        "a failed assertion must be an error span, or a trace cannot be filtered for failures"
    );
    assert_eq!(
        attribute(assertion, "jig.diff").as_deref(),
        Some("data.variant is a, expected b"),
        "the diff travels with the span, so the trace answers the question on its own"
    );
    assert_eq!(
        attribute(assertion, "error.type").as_deref(),
        Some("assertion_failed")
    );

    // And the failure propagates outward, so a filter on the task or step finds it too.
    assert!(matches!(
        named(&spans, "step manifests config.yaml").status,
        Status::Error { .. }
    ));
    assert!(matches!(
        named(&spans, "task check").status,
        Status::Error { .. }
    ));
}

#[test]
fn a_passing_assertion_records_how_long_it_waited() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(
        None,
        &Event::AssertionPolling {
            task_id: "install".into(),
            kind: "StatefulSet".into(),
            name: "test-zk".into(),
        },
    );
    telemetry.record(
        None,
        &Event::AssertionMatched {
            task_id: "install".into(),
            kind: "StatefulSet".into(),
            name: "test-zk".into(),
            elapsed: Duration::from_millis(8500),
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let assertion = named(&spans, "assert StatefulSet/test-zk");
    assert!(matches!(assertion.status, Status::Unset | Status::Ok));
    assert_eq!(
        attribute(assertion, "jig.elapsed_ms").as_deref(),
        Some("8500")
    );
}

#[test]
fn a_failed_scenario_marks_its_combination() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(
        Some(1),
        &Event::ScenarioStarted {
            name: "smoke".into(),
            namespace: "ns".into(),
        },
    );
    telemetry.record(
        Some(1),
        &Event::ScenarioCompleted {
            passed: false,
            cancelled: false,
            elapsed: Duration::from_secs(30),
            known_defect: None,
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let combination = named(&spans, "combination");
    assert!(matches!(combination.status, Status::Error { .. }));
    assert_eq!(
        attribute(combination, "test.case.result.status").as_deref(),
        Some("fail")
    );
}

/// Runner actions become span events rather than spans: they are instants, and a span per applied
/// manifest would bury the ones that have duration.
#[test]
fn runner_actions_are_recorded_as_span_events() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(
        None,
        &Event::TaskStarted {
            task_id: "install".into(),
        },
    );
    telemetry.record(
        None,
        &Event::StepStarted {
            task_id: "install".into(),
            index: 0,
            label: "manifests zk.yaml".into(),
        },
    );
    telemetry.record(
        None,
        &Event::ManifestApplying {
            task_id: "install".into(),
            path: "zk.yaml".into(),
        },
    );
    telemetry.record(
        None,
        &Event::KindWaiting {
            task_id: "install".into(),
            api_version: "zookeeper.stackable.tech/v1alpha1".into(),
            kind: "ZookeeperCluster".into(),
            limit: std::time::Duration::from_secs(30),
        },
    );
    telemetry.record(
        None,
        &Event::KindServed {
            task_id: "install".into(),
            api_version: "zookeeper.stackable.tech/v1alpha1".into(),
            kind: "ZookeeperCluster".into(),
            elapsed: std::time::Duration::from_secs(4),
        },
    );
    telemetry.record(
        None,
        &Event::Patched {
            task_id: "install".into(),
            target: "ZookeeperCluster/test-zk".into(),
        },
    );
    telemetry.record(
        None,
        &Event::VarBound {
            task_id: "install".into(),
            name: "chroot".into(),
            value: "/znode-1".into(),
        },
    );
    telemetry.record(
        None,
        &Event::ValueBound {
            task_id: "install".into(),
            name: "token".into(),
            value: None,
        },
    );
    telemetry.record(
        None,
        &Event::ValueCarried {
            task_id: "install".into(),
            name: "uid".into(),
            value: Some("1234-abcd".into()),
            from_task: "record".into(),
        },
    );
    telemetry.record(
        None,
        &Event::Deleted {
            task_id: "install".into(),
            kind: "ConfigMap".into(),
            names: vec!["a".into(), "b".into()],
            window: Some(std::time::Duration::from_secs(30)),
        },
    );
    telemetry.record(
        None,
        &Event::Recreated {
            task_id: "install".into(),
            kind: "ConfigMap".into(),
            name: "a".into(),
            elapsed: std::time::Duration::from_secs(2),
        },
    );
    telemetry.record(
        None,
        &Event::OperatorsReady {
            task_id: "install".into(),
            release: "26.7".into(),
            versions: [("zookeeper".to_string(), "26.7.0".to_string())].into(),
            elapsed: std::time::Duration::from_secs(40),
        },
    );
    telemetry.record(
        None,
        &Event::OperatorStopped {
            task_id: "install".into(),
            operator: "commons-operator".into(),
            namespace: "stackable-operators".into(),
            deployment: "commons-operator-deployment".into(),
            replicas: 1,
        },
    );
    telemetry.record(
        None,
        &Event::OperatorStarted {
            task_id: "install".into(),
            operator: "commons-operator".into(),
            namespace: "stackable-operators".into(),
            deployment: "commons-operator-deployment".into(),
            replicas: 1,
            restored_after: Some("failed".into()),
            changed: None,
            waited: true,
        },
    );
    telemetry.record(
        None,
        &Event::StepFinished {
            task_id: "install".into(),
            index: 0,
            outcome: jig_core::events::StepOutcome::Passed,
        },
    );
    telemetry.finish();

    let step = spans(&exporter)
        .into_iter()
        .find(|s| s.name == "step manifests zk.yaml")
        .expect("the step span must have been exported");
    let events: Vec<String> = step.events.iter().map(|e| e.name.to_string()).collect();
    assert!(
        events.contains(&"manifest.applying".to_string()),
        "{events:?}"
    );
    assert!(events.contains(&"patch.applied".to_string()), "{events:?}");
    assert!(events.contains(&"var.bound".to_string()), "{events:?}");
    assert_eq!(
        events.iter().filter(|e| *e == "object.deleted").count(),
        2,
        "one span event per deleted object: {events:?}"
    );
    assert!(
        events.contains(&"object.recreated".to_string()),
        "{events:?}"
    );
    let event_attribute = |name: &str, key: &str| {
        step.events
            .iter()
            .find(|e| e.name == name)
            .and_then(|e| e.attributes.iter().find(|kv| kv.key.as_str() == key))
            .map(|kv| kv.value.to_string())
    };
    for name in ["kind.waiting", "kind.served"] {
        assert_eq!(
            event_attribute(name, "jig.resource.kind").as_deref(),
            Some("ZookeeperCluster"),
            "{name}"
        );
        assert_eq!(
            event_attribute(name, "jig.resource.api_version").as_deref(),
            Some("zookeeper.stackable.tech/v1alpha1"),
            "{name}"
        );
    }
    assert_eq!(
        event_attribute("kind.waiting", "jig.wait.limit_ms").as_deref(),
        Some("30000")
    );
    assert_eq!(
        event_attribute("kind.served", "jig.elapsed_ms").as_deref(),
        Some("4000")
    );
    assert_eq!(
        event_attribute("object.deleted", "jig.wait.limit_ms").as_deref(),
        Some("30000")
    );
    assert_eq!(
        event_attribute("object.recreated", "jig.resource.name").as_deref(),
        Some("a")
    );
    assert_eq!(
        event_attribute("value.bound", "jig.var.name").as_deref(),
        Some("token")
    );
    assert_eq!(
        event_attribute("value.bound", "jig.var.value"),
        None,
        "a secret has no value on the trace"
    );
    assert_eq!(
        event_attribute("value.carried", "jig.var.from_task").as_deref(),
        Some("record")
    );
    assert_eq!(
        event_attribute("value.carried", "jig.var.value").as_deref(),
        Some("1234-abcd")
    );
    assert_eq!(
        event_attribute("operators.ready", "jig.operators.versions").as_deref(),
        Some("zookeeper=26.7.0")
    );
    for name in ["operator.stopped", "operator.started"] {
        assert_eq!(
            event_attribute(name, "k8s.deployment.name").as_deref(),
            Some("commons-operator-deployment"),
            "{name}"
        );
        assert_eq!(
            event_attribute(name, "jig.operator.replicas").as_deref(),
            Some("1"),
            "{name}"
        );
    }
    assert_eq!(
        event_attribute("operator.started", "jig.operator.restored_after").as_deref(),
        Some("failed")
    );
}

/// A skipped task has no duration to measure, but it must still be visible: absent from the trace, it
/// is indistinguishable from a task that never existed.
#[test]
fn a_skipped_task_is_visible_on_the_combination() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(
        None,
        &Event::TaskSkipped {
            task_id: "patch-namespace".into(),
            reason: "condition 'facts.cluster.openshift' is false".into(),
        },
    );
    telemetry.finish();

    let combination = spans(&exporter)
        .into_iter()
        .find(|s| s.name == "combination")
        .expect("the combination span must have been exported");
    let skipped = combination
        .events
        .iter()
        .find(|e| e.name == "task.skipped")
        .expect("a skip event must have been emitted");
    assert!(
        skipped
            .attributes
            .iter()
            .any(|kv| kv.key.as_str() == "jig.skip.reason")
    );
}

#[test]
fn cleanup_is_its_own_span_under_the_combination() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(None, &Event::CleanupStarted);
    telemetry.record(
        None,
        &Event::CleanupCompleted {
            elapsed: Duration::from_millis(15200),
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let cleanup = named(&spans, "cleanup");
    let combination = named(&spans, "combination");
    assert_eq!(cleanup.parent_span_id, combination.span_context.span_id());
    assert_eq!(
        attribute(cleanup, "jig.elapsed_ms").as_deref(),
        Some("15200")
    );
}

#[test]
fn a_cleanup_warning_is_an_event_on_the_cleanup_span() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(None, &Event::CleanupStarted);
    telemetry.record(
        None,
        &Event::CleanupWarning {
            message: "deleting Pod/stuck failed: forbidden".to_string(),
        },
    );
    telemetry.record(
        None,
        &Event::CleanupCompleted {
            elapsed: Duration::from_millis(100),
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let cleanup = named(&spans, "cleanup");
    let warning = cleanup
        .events
        .iter()
        .find(|event| event.name == "cleanup.warning")
        .expect("the warning must be recorded on the cleanup span");
    assert!(
        warning
            .attributes
            .iter()
            .any(|kv| kv.value.as_str().contains("Pod/stuck"))
    );
}

/// Interrupt leaves spans open. They have to be closed at shutdown or the trace is missing exactly
/// the task that was running when the run stopped.
#[test]
fn spans_still_open_at_shutdown_are_ended() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(
        None,
        &Event::TaskStarted {
            task_id: "install".into(),
        },
    );
    telemetry.record(
        None,
        &Event::StepStarted {
            task_id: "install".into(),
            index: 0,
            label: "helm minio".into(),
        },
    );
    telemetry.record(
        None,
        &Event::AssertionPolling {
            task_id: "install".into(),
            kind: "Pod".into(),
            name: "minio-0".into(),
        },
    );
    // No finish events at all, as after Ctrl+C.
    telemetry.finish();

    let span_names = names(&spans(&exporter));
    for name in [
        "case smoke",
        "combination",
        "task install",
        "step helm minio",
        "assert Pod/minio-0",
    ] {
        assert!(
            span_names.contains(&name.to_string()),
            "{name} was left open and never exported; got {span_names:?}"
        );
    }
}

/// Two combinations interleave on one channel, which is why spans cannot be scope-based. Their
/// subtrees must not cross.
#[test]
fn interleaved_combinations_keep_their_own_subtrees() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.plan(0, vec![("variant".into(), "a".into())]);
    telemetry.plan(1, vec![("variant".into(), "b".into())]);

    telemetry.record(
        Some(0),
        &Event::TaskStarted {
            task_id: "check".into(),
        },
    );
    telemetry.record(
        Some(1),
        &Event::TaskStarted {
            task_id: "check".into(),
        },
    );
    telemetry.record(
        Some(1),
        &Event::TaskCompleted {
            task_id: "check".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::TaskFailed {
            task_id: "check".into(),
            error: "nope".into(),
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let a = named(&spans, "combination variant=a");
    let b = named(&spans, "combination variant=b");
    let tasks: Vec<&SpanData> = spans.iter().filter(|s| s.name == "task check").collect();
    assert_eq!(tasks.len(), 2, "one task span per combination");

    let failed = tasks
        .iter()
        .find(|s| matches!(s.status, Status::Error { .. }))
        .expect("one task must have failed");
    let passed = tasks
        .iter()
        .find(|s| !matches!(s.status, Status::Error { .. }))
        .expect("one task must have passed");
    assert_eq!(failed.parent_span_id, a.span_context.span_id());
    assert_eq!(passed.parent_span_id, b.span_context.span_id());
}

/// A span that names none of these cannot be grouped until the run ends: see
/// `standing_attributes` for why the attributes are repeated rather than inherited.
#[test]
fn every_span_carries_the_case_the_combination_and_the_namespace() {
    let (telemetry, exporter) = sink("zk-smoke");
    telemetry.plan(0, vec![("zookeeper_version".into(), "3.9.4".into())]);

    telemetry.record(
        Some(0),
        &Event::ScenarioStarted {
            name: "zk-smoke".into(),
            namespace: "jig-zk-smoke-1234".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::TaskStarted {
            task_id: "install".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::StepStarted {
            task_id: "install".into(),
            index: 0,
            label: "manifests zookeeper.yaml".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::AssertionPolling {
            task_id: "install".into(),
            kind: "StatefulSet".into(),
            name: "zk-server".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::AssertionMatched {
            task_id: "install".into(),
            kind: "StatefulSet".into(),
            name: "zk-server".into(),
            elapsed: Duration::from_secs(3),
        },
    );
    telemetry.record(
        Some(0),
        &Event::StepFinished {
            task_id: "install".into(),
            index: 0,
            outcome: jig_core::events::StepOutcome::Passed,
        },
    );
    telemetry.record(
        Some(0),
        &Event::TaskCompleted {
            task_id: "install".into(),
        },
    );
    telemetry.record(Some(0), &Event::CleanupStarted);
    telemetry.record(
        Some(0),
        &Event::CleanupCompleted {
            elapsed: Duration::from_secs(1),
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let mut found = names(&spans);
    found.sort();
    assert_eq!(
        found,
        [
            "assert StatefulSet/zk-server",
            "case zk-smoke",
            "cleanup",
            "combination zookeeper_version=3.9.4",
            "step manifests zookeeper.yaml",
            "task install",
        ]
    );
    for span in &spans {
        let name = span.name.clone();
        assert_eq!(
            attribute(span, "jig.case").as_deref(),
            Some("zk-smoke"),
            "span {name} does not name its case"
        );

        // The case root is the parent of every combination, so it belongs to no single one and has
        // no namespace of its own. Every span below it has both.
        if name == "case zk-smoke" {
            continue;
        }
        assert_eq!(
            attribute(span, "jig.combination.index").as_deref(),
            Some("0"),
            "span {name} does not name its combination"
        );
        assert_eq!(
            attribute(span, "k8s.namespace.name").as_deref(),
            Some("jig-zk-smoke-1234"),
            "span {name} does not name its namespace"
        );
    }
}

/// A cancelled task, its step, the assertion it was waiting on and its scenario all end without
/// an error status, since nothing failed. The scenario carries no `test.case.result.status`, whose
/// only values are `pass` and `fail`.
#[test]
fn a_cancelled_task_is_not_an_error() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(
        Some(0),
        &Event::ScenarioStarted {
            name: "smoke".into(),
            namespace: "ns".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::TaskStarted {
            task_id: "install-minio".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::StepStarted {
            task_id: "install-minio".into(),
            index: 0,
            label: "manifests minio.yaml".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::AssertionPolling {
            task_id: "install-minio".into(),
            kind: "Deployment".into(),
            name: "minio".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::StepFinished {
            task_id: "install-minio".into(),
            index: 0,
            outcome: jig_core::events::StepOutcome::Cancelled,
        },
    );
    telemetry.record(
        Some(0),
        &Event::TaskCancelled {
            task_id: "install-minio".into(),
            reason: "cancelled while installing helm release 'minio'".into(),
        },
    );
    telemetry.record(
        Some(0),
        &Event::ScenarioCompleted {
            passed: false,
            cancelled: true,
            elapsed: Duration::from_secs(4),
            known_defect: None,
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let task = named(&spans, "task install-minio");
    assert!(!matches!(task.status, Status::Error { .. }), "{task:?}");
    let cancelled = task
        .events
        .iter()
        .find(|e| e.name == "task.cancelled")
        .expect("a cancel event must have been emitted");
    assert!(
        cancelled
            .attributes
            .iter()
            .any(|kv| kv.key.as_str() == "jig.cancel.reason")
    );
    let step = named(&spans, "step manifests minio.yaml");
    assert!(!matches!(step.status, Status::Error { .. }), "{step:?}");
    assert!(
        step.events.iter().any(|e| e.name == "step.cancelled"),
        "{step:?}"
    );
    let assertion = named(&spans, "assert Deployment/minio");
    assert!(
        !matches!(assertion.status, Status::Error { .. }),
        "{assertion:?}"
    );
    let combination = named(&spans, "combination");
    assert!(
        !matches!(combination.status, Status::Error { .. }),
        "{combination:?}"
    );
    assert_eq!(attribute(combination, "test.case.result.status"), None);
}

#[test]
fn an_empty_namespace_is_an_event_on_the_combination() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(None, &Event::NamespaceEmpty);
    telemetry.finish();

    let spans = spans(&exporter);
    let combination = named(&spans, "combination");
    assert!(
        combination
            .events
            .iter()
            .any(|event| event.name == "namespace.empty"),
        "{:?}",
        combination.events
    );
}

#[test]
fn a_state_dump_is_its_own_span_with_what_it_could_not_save() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(
        None,
        &Event::StateDumpStarted {
            path: "dump/jig-c-1".to_string(),
        },
    );
    telemetry.record(
        None,
        &Event::StateDumped {
            path: Some("dump/jig-c-1".to_string()),
            elapsed: Duration::from_millis(2400),
            problems: vec!["stopped after 60s".to_string()],
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let dump = named(&spans, "state_dump");
    let combination = named(&spans, "combination");
    assert_eq!(dump.parent_span_id, combination.span_context.span_id());
    assert_eq!(
        attribute(dump, "file.directory").as_deref(),
        Some("dump/jig-c-1")
    );
    assert_eq!(attribute(dump, "jig.elapsed_ms").as_deref(), Some("2400"));
    assert!(dump.events.iter().any(|e| e.name == "state_dump.not_saved"));
}

/// OpenTelemetry has no name for the text a refusal has to show, so it is `jig.rejected`. How the
/// step failed is `error.type`.
#[test]
fn a_rejected_step_carries_the_expected_text_and_how_it_failed() {
    let (telemetry, exporter) = sink("topic");
    let step = |event: Event| telemetry.record(None, &event);
    step(Event::TaskStarted {
        task_id: "refuse".into(),
    });
    step(Event::StepStarted {
        task_id: "refuse".into(),
        index: 0,
        label: "manifests internal-topic.yaml".into(),
    });
    step(Event::RejectionExpected {
        task_id: "refuse".into(),
        request: "apply internal-topic.yaml".into(),
        expected: jig_core::config::Refusal::Text("internal to Kafka".into()),
    });
    step(Event::RejectionAnswered {
        task_id: "refuse".into(),
        object: Some("KafkaTopic/__consumer_offsets".into()),
        outcome: jig_core::events::RejectionOutcome::Accepted,
        message: None,
    });
    step(Event::StepFinished {
        task_id: "refuse".into(),
        index: 0,
        outcome: jig_core::events::StepOutcome::Failed,
    });
    telemetry.finish();

    let spans = spans(&exporter);
    let span = named(&spans, "step manifests internal-topic.yaml");
    assert_eq!(
        attribute(span, "jig.rejected").as_deref(),
        Some("internal to Kafka")
    );
    assert_eq!(attribute(span, "error.type").as_deref(), Some("accepted"));
    assert!(matches!(span.status, Status::Error { .. }));
    assert!(
        span.events
            .iter()
            .any(|event| event.name == "rejection.failed"),
        "{:?}",
        span.events
    );
}

/// The step's own request is on the step span under OpenTelemetry's HTTP client names, and its
/// control on a span event. A request a `rejected:` step expected to get no answer is not the
/// step's error.
#[test]
fn an_http_step_carries_its_request_under_the_http_client_names() {
    let (telemetry, exporter) = sink("health");
    let step = |event: Event| telemetry.record(None, &event);
    let answered = |control: bool, answer: jig_core::events::HttpAnswer| Event::HttpAnswered {
        task_id: "probe".into(),
        control,
        method: "GET".into(),
        url: "https://broker.ns.svc:8282/status/health".into(),
        answer,
    };
    step(Event::TaskStarted {
        task_id: "probe".into(),
    });
    for (index, (label, rejected)) in [("run GET /a", false), ("run GET /b", true)]
        .into_iter()
        .enumerate()
    {
        step(Event::StepStarted {
            task_id: "probe".into(),
            index,
            label: label.into(),
        });
        if rejected {
            step(Event::RejectionExpected {
                task_id: "probe".into(),
                request: "run GET".into(),
                expected: jig_core::config::Refusal::Text("connection refused".into()),
            });
        }
        step(answered(
            true,
            jig_core::events::HttpAnswer::Status {
                code: 200,
                body: String::new(),
            },
        ));
        step(answered(
            false,
            if rejected {
                jig_core::events::HttpAnswer::NoAnswer {
                    failure: Some("connection refused".into()),
                    raw: "curl: (7)".into(),
                }
            } else {
                jig_core::events::HttpAnswer::Status {
                    code: 401,
                    body: String::new(),
                }
            },
        ));
        step(Event::StepFinished {
            task_id: "probe".into(),
            index,
            outcome: jig_core::events::StepOutcome::Passed,
        });
    }
    telemetry.finish();

    let spans = spans(&exporter);
    let answered_step = named(&spans, "step run GET /a");
    assert_eq!(
        attribute(answered_step, "http.request.method").as_deref(),
        Some("GET")
    );
    assert_eq!(
        attribute(answered_step, "url.full").as_deref(),
        Some("https://broker.ns.svc:8282/status/health")
    );
    assert_eq!(
        attribute(answered_step, "server.address").as_deref(),
        Some("broker.ns.svc")
    );
    assert_eq!(
        attribute(answered_step, "server.port").as_deref(),
        Some("8282")
    );
    assert_eq!(
        attribute(answered_step, "http.response.status_code").as_deref(),
        Some("401")
    );
    let control = answered_step
        .events
        .iter()
        .find(|event| event.name == "http.control_answered")
        .expect("the control's span event");
    assert!(
        control
            .attributes
            .iter()
            .any(|kv| kv.key.as_str() == "http.response.status_code"
                && kv.value.to_string() == "200")
    );

    let refused_step = named(&spans, "step run GET /b");
    assert_eq!(attribute(refused_step, "error.type"), None);
    let answered_event = refused_step
        .events
        .iter()
        .find(|event| event.name == "http.answered")
        .expect("the request's span event");
    assert!(answered_event.attributes.iter().any(|kv| {
        kv.key.as_str() == "error.type" && kv.value.to_string() == "connection refused"
    }));
}

/// Each container a `log:` step read is a span event under OpenTelemetry's Kubernetes names.
#[test]
fn a_log_read_is_a_span_event_under_the_kubernetes_names() {
    let (telemetry, exporter) = sink("logs");
    let step = |event: Event| telemetry.record(None, &event);
    step(Event::TaskStarted {
        task_id: "logs".into(),
    });
    step(Event::StepStarted {
        task_id: "logs".into(),
        index: 0,
        label: "check log opa-0".into(),
    });
    step(Event::LogRead {
        task_id: "logs".into(),
        pod: "opa-0".into(),
        container: "opa".into(),
        lines: 12,
        cut: false,
    });
    step(Event::StepFinished {
        task_id: "logs".into(),
        index: 0,
        outcome: jig_core::events::StepOutcome::Passed,
    });
    telemetry.finish();

    let spans = spans(&exporter);
    let span = named(&spans, "step check log opa-0");
    let read = span
        .events
        .iter()
        .find(|event| event.name == "log.read")
        .expect("the read must be a span event");
    let value = |key: &str| {
        read.attributes
            .iter()
            .find(|attribute| attribute.key.as_str() == key)
            .map(|attribute| attribute.value.to_string())
    };
    assert_eq!(value("k8s.pod.name").as_deref(), Some("opa-0"));
    assert_eq!(value("k8s.container.name").as_deref(), Some("opa"));
    assert_eq!(value("jig.log.lines").as_deref(), Some("12"));
    assert_eq!(value("jig.log.cut").as_deref(), Some("false"));
}

/// The standing `k8s.namespace.name` of every span is the run's namespace, so each of the case's
/// others is named once, on the combination.
#[test]
fn each_of_the_case_s_namespaces_is_an_event_on_the_combination() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(
        None,
        &Event::ScenarioStarted {
            name: "smoke".into(),
            namespace: "jig-smoke-1".into(),
        },
    );
    telemetry.record(
        None,
        &Event::NamespaceCreated {
            name: "tenant".into(),
            namespace: "jig-smoke-1-tenant".into(),
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let combination = named(&spans, "combination");
    let created = combination
        .events
        .iter()
        .find(|event| event.name == "namespace.created")
        .expect("the namespace must be an event");
    let value = |key: &str| {
        created
            .attributes
            .iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.to_string())
    };
    assert_eq!(value("jig.namespace").as_deref(), Some("tenant"));
    assert_eq!(
        value("k8s.namespace.name").as_deref(),
        Some("jig-smoke-1-tenant")
    );
}

#[test]
fn a_step_run_as_a_service_account_names_it_on_its_span() {
    let (telemetry, exporter) = sink("smoke");
    telemetry.record(
        None,
        &Event::TaskStarted {
            task_id: "intrude".into(),
        },
    );
    telemetry.record(
        None,
        &Event::StepStarted {
            task_id: "intrude".into(),
            index: 0,
            label: "patch ConfigMap/settings as tenant/intruder".into(),
        },
    );
    telemetry.record(
        None,
        &Event::ActingAs {
            task_id: "intrude".into(),
            index: 0,
            account: "tenant/intruder".into(),
            namespace: "jig-smoke-1-tenant".into(),
        },
    );
    telemetry.record(
        None,
        &Event::StepFinished {
            task_id: "intrude".into(),
            index: 0,
            outcome: jig_core::events::StepOutcome::Passed,
        },
    );
    telemetry.finish();

    let spans = spans(&exporter);
    let step = named(&spans, "step patch ConfigMap/settings as tenant/intruder");
    assert_eq!(
        attribute(step, "jig.service_account").as_deref(),
        Some("tenant/intruder")
    );
}

/// A command's control is a span event under OpenTelemetry's process names, with the account it ran
/// as when that is not the step's.
#[test]
fn a_control_is_a_span_event_under_the_process_names() {
    let (telemetry, exporter) = sink("zk");
    let step = |event: Event| telemetry.record(None, &event);
    step(Event::TaskStarted {
        task_id: "plaintext".into(),
    });
    step(Event::StepStarted {
        task_id: "plaintext".into(),
        index: 0,
        label: "run zkcli.sh".into(),
    });
    step(Event::ControlRan {
        task_id: "plaintext".to_string(),
        command: "zkcli.sh 'tls' (in zk-0)".to_string(),
        account: Some("tenant/owner".to_string()),
        exit_code: 1,
        stdout: String::new(),
        stderr: "Connection refused".to_string(),
    });
    step(Event::StepFinished {
        task_id: "plaintext".into(),
        index: 0,
        outcome: jig_core::events::StepOutcome::Failed,
    });
    telemetry.finish();

    let spans = spans(&exporter);
    let control = named(&spans, "step run zkcli.sh")
        .events
        .iter()
        .find(|event| event.name == "command.control_ran")
        .expect("the control's span event");
    for (key, value) in [
        ("process.command_line", "zkcli.sh 'tls' (in zk-0)"),
        ("process.exit.code", "1"),
        ("jig.service_account", "tenant/owner"),
    ] {
        assert!(
            control
                .attributes
                .iter()
                .any(|kv| kv.key.as_str() == key && kv.value.to_string() == value),
            "{key}: {:?}",
            control.attributes
        );
    }
}
