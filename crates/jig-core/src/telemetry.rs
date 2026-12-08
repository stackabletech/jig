//! OpenTelemetry spans for a run, built from the event stream.
//!
//! Nests case, combination, task, step and assert, plus cleanup.
//!
//! Spans cannot be scope-based: matrix combinations run concurrently and interleave on one channel,
//! so there is no call stack to hang them off. Open spans live in a map keyed by what the events
//! carry, and close when the matching finish event arrives. Anything still open at shutdown is
//! ended there, so an interrupted run still exports a usable trace.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use anyhow::{Context as _, Result};
use opentelemetry::{
    Context, KeyValue,
    trace::{Status, TraceContextExt, Tracer, TracerProvider},
};
use opentelemetry_sdk::{
    Resource,
    trace::{SdkTracer, SdkTracerProvider},
};
use opentelemetry_semantic_conventions::attribute as semconv;

use crate::events::{Event, RejectionOutcome, StepOutcome};

/// Declares each name as a constant and collects every one into `ALL`, so a name cannot be added
/// without joining the list `docs/operations.md` is checked against.
macro_rules! names {
    ($($(#[$doc:meta])* $name:ident = $value:literal;)*) => {
        $($(#[$doc])* pub const $name: &str = $value;)*
        pub const ALL: &[&str] = &[$($name),*];
    };
}

/// Attribute names jig owns, which is only what OpenTelemetry has no convention for. Check
/// `semconv` before adding one here: `test.case.name`, `k8s.namespace.name`, `process.command_line`
/// and `file.path` all come from there.
mod attr {
    names! {
        CASE = "jig.case";
        COMBINATION = "jig.combination.index";
        /// A prefix: each dimension is `jig.dimension.<name>`.
        DIMENSION = "jig.dimension";
        TASK = "jig.task.id";
        STEP_INDEX = "jig.step.index";
        STEP_LABEL = "jig.step.label";
        /// How many assertions a `manifests:` step turned out to hold.
        STEP_ITEMS = "jig.step.items";
        RESOURCE_KIND = "jig.resource.kind";
        RESOURCE_NAME = "jig.resource.name";
        RESOURCE_API_VERSION = "jig.resource.api_version";
        WAIT_LIMIT_MS = "jig.wait.limit_ms";
        HELM_RELEASE = "jig.helm.release";
        HELM_CHART = "jig.helm.chart";
        /// The SDP release an `operators:` step installed or moved to.
        OPERATORS_RELEASE = "jig.operators.release";
        /// `<operator>=<version>`, comma-separated, as stackablectl names the operators.
        OPERATORS_VERSIONS = "jig.operators.versions";
        /// The operator an `operator:` step stopped or started, as the step names it.
        OPERATOR = "jig.operator";
        /// The replica count a stopped operator had, which a start restores.
        OPERATOR_REPLICAS = "jig.operator.replicas";
        /// How the task ended, for an operator started again at the end of the task that stopped
        /// it: `passed`, `failed` or `cancelled`.
        OPERATOR_RESTORED_AFTER = "jig.operator.restored_after";
        SKIP_REASON = "jig.skip.reason";
        CANCEL_REASON = "jig.cancel.reason";
        CONDITION = "jig.condition";
        VAR_NAME = "jig.var.name";
        VAR_VALUE = "jig.var.value";
        /// A step's `as:`, as written, such as `tenant/intruder`.
        SERVICE_ACCOUNT = "jig.service_account";
        /// The name a case's `namespaces:` gives one of its namespaces, such as `tenant`.
        NAMESPACE = "jig.namespace";
        /// The task whose `bind:` a carried value comes from.
        VAR_FROM_TASK = "jig.var.from_task";
        WINDOW_MS = "jig.remains.window_ms";
        DIFF = "jig.diff";
        DETAIL = "jig.detail";
        ELAPSED_MS = "jig.elapsed_ms";
        /// The text a `rejected:` step's refusal has to show.
        REJECTED = "jig.rejected";
        /// How many lines a `log:` step read of one container's log.
        LOG_LINES = "jig.log.lines";
        /// The log went on past what jig reads.
        LOG_CUT = "jig.log.cut";
        /// `expected_failure` or `unexpected_pass`, on a combination the case's `known_defect:`
        /// covers.
        KNOWN_DEFECT = "jig.known_defect";
        KNOWN_DEFECT_REF = "jig.known_defect.ref";
    }
}

/// The first word of each span's name. All but `state_dump` and `cleanup` are followed by what the
/// span is about.
mod span {
    names! {
        CASE = "case";
        COMBINATION = "combination";
        TASK = "task";
        STEP = "step";
        ASSERT = "assert";
        STATE_DUMP = "state_dump";
        CLEANUP = "cleanup";
    }
}

/// Span events: instants, which have no duration to give a span.
mod event {
    names! {
        SCENARIO_CANCELLED = "scenario.cancelled";
        TASK_CANCELLED = "task.cancelled";
        TASK_SKIPPED = "task.skipped";
        TASK_CONDITION_MET = "task.condition_met";
        STEP_CANCELLED = "step.cancelled";
        ASSERTION_FAILED = "assertion.failed";
        ASSERTION_RETRYING = "assertion.retrying";
        MANIFEST_APPLYING = "manifest.applying";
        MANIFEST_APPLIED = "manifest.applied";
        PATCH_APPLIED = "patch.applied";
        REQUEST_REJECTED = "request.rejected";
        REJECTION_FAILED = "rejection.failed";
        OBJECT_DELETED = "object.deleted";
        OBJECT_RECREATED = "object.recreated";
        VAR_BOUND = "var.bound";
        VALUE_BOUND = "value.bound";
        VALUE_CARRIED = "value.carried";
        REMAINS_HOLDING = "remains.holding";
        REMAINS_HELD = "remains.held";
        KIND_WAITING = "kind.waiting";
        KIND_SERVED = "kind.served";
        HELM_INSTALLING = "helm.installing";
        HELM_INSTALLED = "helm.installed";
        OPERATORS_READY = "operators.ready";
        /// An `operator:` step stopped an operator, with its Deployment's name and namespace.
        OPERATOR_STOPPED = "operator.stopped";
        /// An operator a task stopped was started again, by a step or at the task's end.
        OPERATOR_STARTED = "operator.started";
        /// An `http:` step's request was answered or got no answer, with its HTTP client
        /// attributes.
        HTTP_ANSWERED = "http.answered";
        /// The same for the request its `control:` sent.
        HTTP_CONTROL_ANSWERED = "http.control_answered";
        /// A `log:` step read one container's log.
        LOG_READ = "log.read";
        /// A command's `control:` ran, with its command line, its exit code and, when it ran as
        /// another identity than the step, `jig.service_account`.
        COMMAND_CONTROL_RAN = "command.control_ran";
        COMMAND_STARTED = "command.started";
        COMMAND_COMPLETED = "command.completed";
        COMMAND_FAILED = "command.failed";
        CHECK_PASSED = "check.passed";
        CHECK_FAILED = "check.failed";
        NAMESPACE_EMPTY = "namespace.empty";
        /// `--pause-on-failure` stopped before teardown to wait for an answer at the terminal.
        SCENARIO_PAUSED = "scenario.paused";
        /// One of the case's `namespaces:` was created, with its generated name under
        /// `k8s.namespace.name`.
        NAMESPACE_CREATED = "namespace.created";
        STATE_DUMP_NOT_SAVED = "state_dump.not_saved";
        CLEANUP_WARNING = "cleanup.warning";
    }
}

/// Every `jig.*` attribute name.
pub const ATTRIBUTES: &[&str] = attr::ALL;
/// The first word of every span name.
pub const SPANS: &[&str] = span::ALL;
/// Every span event name.
pub const SPAN_EVENTS: &[&str] = event::ALL;

/// Which span an event belongs on: the innermost one open for its combination.
///
/// A combination with no running task still has a combination span, so there is always somewhere
/// to put an event and nothing is silently dropped.
#[derive(Default)]
struct Open {
    combination: Option<Context>,
    /// Keyed by task id: tasks within a combination do not run concurrently today, but keying by id
    /// costs nothing and does not assume that.
    tasks: HashMap<String, Context>,
    /// Keyed by step index within the task.
    steps: HashMap<usize, Context>,
    /// One per asserted object, opened by `AssertionPolling` and closed when it matches or fails.
    assertions: HashMap<String, Context>,
    state_dump: Option<Context>,
    cleanup: Option<Context>,
    /// The task whose step subtree is open, so a step event with no index still attaches to
    /// the right place.
    current_task: Option<String>,
    /// Known from `ScenarioStarted`, which arrives before any task span, and repeated onto every
    /// span below it: see `standing_attributes`.
    namespace: Option<String>,
    /// The running step has `rejected:`, so a request that got no answer is its claim rather than
    /// its error.
    rejection_expected: bool,
}

pub struct Telemetry {
    provider: SdkTracerProvider,
    state: Mutex<State>,
}

struct State {
    /// The provider's own tracer, not the global one. Every span in a run has to come from the
    /// provider this `Telemetry` owns, or a caller that never registered a global (a test, or a
    /// second run in one process) would silently emit into a different pipeline.
    tracer: SdkTracer,
    /// The root span, parent of every combination.
    case: Context,
    case_name: String,
    combinations: HashMap<usize, Open>,
    /// Dimension values per combination, from `plan`.
    dimensions: HashMap<usize, Vec<(String, String)>>,
}

/// Append the OTLP/HTTP traces path when the endpoint is a bare base URL.
///
/// The exporter appends `/v1/traces` only to `OTEL_EXPORTER_OTLP_ENDPOINT`, never to an endpoint
/// passed programmatically. A path the caller wrote themselves is left alone.
fn traces_url(endpoint: &str) -> String {
    let trimmed = endpoint.trim_end_matches('/');
    match endpoint.split_once("://") {
        // No scheme to reason about. Hand it over untouched and let the exporter complain.
        None => endpoint.to_string(),
        Some((_, rest)) => {
            if rest.contains('/') {
                endpoint.to_string()
            } else {
                format!("{trimmed}/v1/traces")
            }
        }
    }
}

impl Telemetry {
    /// Build an exporter pointing at `endpoint`, or at whatever `OTEL_EXPORTER_OTLP_ENDPOINT` says
    /// when that is `None`.
    ///
    /// Errors rather than falling back to a no-op.
    pub fn new(case: &str, endpoint: Option<&str>) -> Result<Self> {
        let exporter = span_exporter(endpoint)?;

        Ok(Self::with_provider(
            case,
            SdkTracerProvider::builder()
                .with_batch_exporter(exporter)
                .with_resource(
                    Resource::builder()
                        .with_attributes([KeyValue::new(semconv::SERVICE_NAME, "jig")])
                        .build(),
                )
                .build(),
        ))
    }

    /// Fails where `new` would, without starting a span or exporting anything.
    pub fn check_endpoint(endpoint: Option<&str>) -> Result<()> {
        span_exporter(endpoint).map(drop)
    }

    /// As `new`, against a provider the caller built. The seam tests use, and the reason nothing
    /// here touches the global provider.
    pub fn with_provider(case: &str, provider: SdkTracerProvider) -> Self {
        let tracer = provider.tracer("jig");
        let span = tracer
            .span_builder(format!("{} {case}", span::CASE))
            .with_attributes([
                KeyValue::new(attr::CASE, case.to_string()),
                KeyValue::new(semconv::TEST_SUITE_NAME, case.to_string()),
                KeyValue::new(semconv::TEST_CASE_NAME, case.to_string()),
            ])
            .start(&tracer);

        Self {
            provider,
            state: Mutex::new(State {
                tracer,
                case: Context::new().with_span(span),
                case_name: case.to_string(),
                combinations: HashMap::new(),
                dimensions: HashMap::new(),
            }),
        }
    }

    /// Record a combination's dimension values, so its span can be named and attributed by them.
    ///
    /// The dimensions arrive in `MatrixEvent::Planned` and never on a scenario event, so this must
    /// be called from where the report is planned.
    pub fn plan(&self, combination: usize, dimensions: Vec<(String, String)>) {
        if let Ok(mut state) = self.state.lock() {
            state.dimensions.insert(combination, dimensions);
        }
    }

    /// Fold one event into the span tree.
    pub fn record(&self, combination: Option<usize>, event: &Event) {
        let index = combination.unwrap_or(0);
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.observe(index, event);
    }

    /// End every span still open, then flush and tear the exporter down.
    pub fn shutdown(&self) {
        self.finish();
        if let Err(error) = self.provider.shutdown() {
            crate::errln!("warning: exporting traces failed: {error}");
        }
    }

    /// End every span still open, leaving the exporter running.
    ///
    /// Must run on the interrupt path too: a span left open is never exported, so the trace would
    /// be missing the task that was running.
    pub fn finish(&self) {
        if let Ok(mut state) = self.state.lock() {
            let indices: Vec<usize> = state.combinations.keys().copied().collect();
            for index in indices {
                if let Some(open) = state.combinations.get_mut(&index) {
                    for (_, cx) in open.assertions.drain() {
                        cx.span().end();
                    }
                    for (_, cx) in open.steps.drain() {
                        cx.span().end();
                    }
                    for (_, cx) in open.tasks.drain() {
                        cx.span().end();
                    }
                    if let Some(cx) = open.state_dump.take() {
                        cx.span().end();
                    }
                    if let Some(cx) = open.cleanup.take() {
                        cx.span().end();
                    }
                    if let Some(cx) = open.combination.take() {
                        cx.span().end();
                    }
                }
            }
            state.case.span().end();
        }
    }
}

impl State {
    /// The combination's span, started on first use so an event arriving before `ScenarioStarted`
    /// still has a parent.
    fn combination(&mut self, index: usize) -> Context {
        if let Some(open) = self.combinations.get(&index)
            && let Some(cx) = &open.combination
        {
            return cx.clone();
        }

        let dimensions = self.dimensions.get(&index).cloned().unwrap_or_default();
        let label = dimensions
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ");
        let name = if label.is_empty() {
            span::COMBINATION.to_string()
        } else {
            format!("{} {label}", span::COMBINATION)
        };

        let tracer = self.tracer.clone();
        let mut attributes = self.standing_attributes(index);
        for (key, value) in &dimensions {
            attributes.push(KeyValue::new(
                format!("{}.{key}", attr::DIMENSION),
                value.clone(),
            ));
        }
        let span = tracer
            .span_builder(name)
            .with_attributes(attributes)
            .start_with_context(&tracer, &self.case);
        let cx = self.case.clone().with_span(span);
        self.combinations.entry(index).or_default().combination = Some(cx.clone());
        cx
    }

    /// The innermost open span for a combination: an assertion, else a step, else a task, else the
    /// combination itself.
    fn innermost(&mut self, index: usize) -> Context {
        let parent = self.combination(index);
        let Some(open) = self.combinations.get(&index) else {
            return parent;
        };
        if let Some(cx) = open.assertions.values().next() {
            return cx.clone();
        }
        if let Some(task) = &open.current_task
            && let Some(step) = open.steps.values().next()
        {
            let _ = task;
            return step.clone();
        }
        if let Some(task) = &open.current_task
            && let Some(cx) = open.tasks.get(task)
        {
            return cx.clone();
        }
        parent
    }

    /// The attributes every span in a combination carries, whatever its depth.
    ///
    /// OpenTelemetry does not inherit attributes, and a child span is exported as soon as it ends
    /// while its ancestors stay open until the run finishes. A task or step span without these
    /// cannot be grouped by case, by combination or by namespace until the whole run is over.
    fn standing_attributes(&self, index: usize) -> Vec<KeyValue> {
        let mut attributes = vec![
            KeyValue::new(attr::CASE, self.case_name.clone()),
            KeyValue::new(semconv::TEST_CASE_NAME, self.case_name.clone()),
            KeyValue::new(attr::COMBINATION, i64::try_from(index).unwrap_or(i64::MAX)),
        ];
        // The namespace is what connects a span to `kubectl`, so it is worth repeating once it is
        // known. Absent only for spans opened before `ScenarioStarted`.
        if let Some(namespace) = self
            .combinations
            .get(&index)
            .and_then(|o| o.namespace.as_ref())
        {
            attributes.push(KeyValue::new(
                semconv::K8S_NAMESPACE_NAME,
                namespace.clone(),
            ));
        }
        attributes
    }

    fn observe(&mut self, index: usize, event: &Event) {
        match event {
            Event::ScenarioStarted { namespace, .. } => {
                // Recorded before the span opens, or `standing_attributes` has nothing to put on it.
                self.combinations.entry(index).or_default().namespace = Some(namespace.clone());
                // Opened here rather than at the first task, so the span spans the whole scenario.
                self.combination(index);
            }
            // On the combination's span directly, since the standing `k8s.namespace.name` of any
            // inner span is the run's namespace.
            Event::NamespaceCreated { name, namespace } => {
                self.combination(index).span().add_event(
                    event::NAMESPACE_CREATED,
                    vec![
                        KeyValue::new(attr::NAMESPACE, name.clone()),
                        KeyValue::new(semconv::K8S_NAMESPACE_NAME, namespace.clone()),
                    ],
                );
            }
            Event::ScenarioCompleted {
                passed,
                cancelled,
                elapsed,
                known_defect,
            } => {
                let cx = self.combination(index);
                let span = cx.span();
                span.set_attribute(KeyValue::new(attr::ELAPSED_MS, elapsed.as_millis() as i64));
                if let Some(defect) = known_defect {
                    if let Some(verdict) = defect.verdict {
                        span.set_attribute(KeyValue::new(attr::KNOWN_DEFECT, verdict.as_str()));
                    }
                    span.set_attribute(KeyValue::new(
                        attr::KNOWN_DEFECT_REF,
                        defect.reference.clone(),
                    ));
                }
                // `test.case.result.status` knows only `pass` and `fail`, and a cancelled scenario
                // is neither, so it carries no result.
                if *cancelled {
                    span.add_event(event::SCENARIO_CANCELLED, vec![]);
                } else {
                    span.set_attribute(KeyValue::new(
                        semconv::TEST_CASE_RESULT_STATUS,
                        if *passed { "pass" } else { "fail" },
                    ));
                    if !*passed {
                        span.set_status(Status::error("scenario failed"));
                    }
                }
            }

            Event::TaskStarted { task_id } => {
                let parent = self.combination(index);
                let mut attributes = self.standing_attributes(index);
                attributes.push(KeyValue::new(attr::TASK, task_id.clone()));
                let tracer = self.tracer.clone();
                let span = tracer
                    .span_builder(format!("{} {task_id}", span::TASK))
                    .with_attributes(attributes)
                    .start_with_context(&tracer, &parent);
                let cx = parent.with_span(span);
                let open = self.combinations.entry(index).or_default();
                open.tasks.insert(task_id.clone(), cx);
                open.current_task = Some(task_id.clone());
            }
            Event::TaskCompleted { task_id } => self.end_task(index, task_id, None),
            Event::TaskFailed { task_id, error } => {
                self.end_task(index, task_id, Some(error.clone()));
            }
            // Ended without an error status, because the interrupt stopped the task.
            Event::TaskCancelled { task_id, reason } => {
                if let Some(cx) = self
                    .combinations
                    .get(&index)
                    .and_then(|open| open.tasks.get(task_id))
                {
                    cx.span().add_event(
                        event::TASK_CANCELLED,
                        vec![KeyValue::new(attr::CANCEL_REASON, reason.clone())],
                    );
                }
                self.end_task(index, task_id, None);
            }
            Event::TaskSkipped { task_id, reason } => {
                // A skip has no duration worth a span of its own, but it must be visible: a task
                // absent from a trace is indistinguishable from one that never ran.
                let cx = self.combination(index);
                cx.span().add_event(
                    event::TASK_SKIPPED,
                    vec![
                        KeyValue::new(attr::TASK, task_id.clone()),
                        KeyValue::new(attr::SKIP_REASON, reason.clone()),
                    ],
                );
            }
            Event::TaskConditionMet { task_id, condition } => {
                self.event(
                    index,
                    event::TASK_CONDITION_MET,
                    vec![
                        KeyValue::new(attr::TASK, task_id.clone()),
                        KeyValue::new(attr::CONDITION, condition.clone()),
                    ],
                );
            }

            Event::StepStarted {
                task_id,
                index: step,
                label,
            } => {
                let parent = self
                    .combinations
                    .get(&index)
                    .and_then(|open| open.tasks.get(task_id).cloned())
                    .unwrap_or_else(|| self.combination(index));
                let mut attributes = self.standing_attributes(index);
                attributes.extend([
                    KeyValue::new(attr::STEP_INDEX, i64::try_from(*step).unwrap_or(i64::MAX)),
                    KeyValue::new(attr::STEP_LABEL, label.clone()),
                    KeyValue::new(attr::TASK, task_id.clone()),
                ]);
                let tracer = self.tracer.clone();
                let span = tracer
                    .span_builder(format!("{} {label}", span::STEP))
                    .with_attributes(attributes)
                    .start_with_context(&tracer, &parent);
                let cx = parent.with_span(span);
                let open = self.combinations.entry(index).or_default();
                open.steps.insert(*step, cx);
                open.rejection_expected = false;
            }
            // On the step's span, whose standing `k8s.namespace.name` is the run's namespace, so the
            // ServiceAccount's namespace is in the account as written.
            Event::ActingAs {
                index: step,
                account,
                ..
            } => {
                if let Some(cx) = self
                    .combinations
                    .get(&index)
                    .and_then(|open| open.steps.get(step))
                {
                    cx.span()
                        .set_attribute(KeyValue::new(attr::SERVICE_ACCOUNT, account.clone()));
                }
            }
            Event::StepItems {
                index: step, total, ..
            } => {
                if let Some(cx) = self
                    .combinations
                    .get(&index)
                    .and_then(|open| open.steps.get(step))
                {
                    cx.span().set_attribute(KeyValue::new(
                        attr::STEP_ITEMS,
                        i64::try_from(*total).unwrap_or(i64::MAX),
                    ));
                }
            }
            Event::StepFinished {
                index: step,
                outcome,
                ..
            } => {
                if let Some(cx) = self
                    .combinations
                    .get_mut(&index)
                    .and_then(|open| open.steps.remove(step))
                {
                    let span = cx.span();
                    match outcome {
                        StepOutcome::Passed => {}
                        StepOutcome::Failed => span.set_status(Status::error("step failed")),
                        // Ended without an error status, like the cancelled task around it.
                        StepOutcome::Cancelled => span.add_event(event::STEP_CANCELLED, Vec::new()),
                    }
                    span.end();
                }
            }

            // One span per asserted object, which is the closest thing to a Kubernetes span jig can
            // emit itself without outside help: it covers exactly the wait for one object
            // to reach a declared shape, and that duration is the one we're often interested in.
            Event::AssertionPolling { kind, name, .. } => {
                let parent = self.innermost(index);
                let mut attributes = self.standing_attributes(index);
                attributes.extend([
                    KeyValue::new(attr::RESOURCE_KIND, kind.clone()),
                    KeyValue::new(attr::RESOURCE_NAME, name.clone()),
                ]);
                let tracer = self.tracer.clone();
                let span = tracer
                    .span_builder(format!("{} {kind}/{name}", span::ASSERT))
                    .with_attributes(attributes)
                    .start_with_context(&tracer, &parent);
                let cx = parent.with_span(span);
                self.combinations
                    .entry(index)
                    .or_default()
                    .assertions
                    .insert(format!("{kind}/{name}"), cx);
            }
            Event::AssertionMatched {
                kind,
                name,
                elapsed,
                ..
            } => {
                if let Some(cx) = self.take_assertion(index, kind, name) {
                    let span = cx.span();
                    span.set_attribute(KeyValue::new(attr::ELAPSED_MS, elapsed.as_millis() as i64));
                    span.end();
                }
            }
            Event::AssertionFailed {
                kind, name, diff, ..
            } => {
                match self.take_assertion(index, kind, name) {
                    Some(cx) => {
                        let span = cx.span();
                        span.set_attributes([
                            KeyValue::new(attr::DIFF, diff.clone()),
                            KeyValue::new(semconv::ERROR_TYPE, "assertion_failed"),
                        ]);
                        span.set_status(Status::error("assertion never matched"));
                        span.end();
                    }
                    // A failure with no open span: the deadline arm reports the whole file rather
                    // than one object.
                    None => self.event(
                        index,
                        event::ASSERTION_FAILED,
                        vec![
                            KeyValue::new(attr::RESOURCE_KIND, kind.clone()),
                            KeyValue::new(attr::RESOURCE_NAME, name.clone()),
                            KeyValue::new(attr::DIFF, diff.clone()),
                        ],
                    ),
                }
            }
            Event::AssertionRetrying { detail, .. } => {
                self.event(
                    index,
                    event::ASSERTION_RETRYING,
                    vec![KeyValue::new(attr::DETAIL, detail.clone())],
                );
            }

            Event::ManifestApplying { path, .. } => {
                self.event(
                    index,
                    event::MANIFEST_APPLYING,
                    vec![KeyValue::new(semconv::FILE_PATH, path.clone())],
                );
            }
            Event::ManifestApplied { path, .. } => {
                self.event(
                    index,
                    event::MANIFEST_APPLIED,
                    vec![KeyValue::new(semconv::FILE_PATH, path.clone())],
                );
            }
            Event::Patched { target, .. } => {
                self.event(
                    index,
                    event::PATCH_APPLIED,
                    vec![KeyValue::new(attr::RESOURCE_NAME, target.clone())],
                );
            }
            // On the step span, which the outcome below fails, so a query for the attribute finds
            // the step whether or not it passed.
            Event::RejectionExpected { expected, .. } => {
                self.combinations
                    .entry(index)
                    .or_default()
                    .rejection_expected = true;
                let cx = self.innermost(index);
                cx.span()
                    .set_attribute(KeyValue::new(attr::REJECTED, expected.declared()));
            }
            Event::RejectionAnswered {
                object,
                outcome,
                message,
                ..
            } => {
                // A command's line is already on the span, from its `RunStarted` or `CheckStarted`.
                let mut attributes: Vec<KeyValue> = object
                    .iter()
                    .map(|object| KeyValue::new(attr::RESOURCE_NAME, object.clone()))
                    .collect();
                if let Some(message) = message {
                    attributes.push(KeyValue::new(attr::DETAIL, message.clone()));
                }
                if *outcome == RejectionOutcome::Rejected {
                    self.event(index, event::REQUEST_REJECTED, attributes);
                } else {
                    let cx = self.innermost(index);
                    let span = cx.span();
                    span.set_attribute(KeyValue::new(semconv::ERROR_TYPE, outcome.as_str()));
                    span.add_event(event::REJECTION_FAILED, attributes);
                    let what = match object {
                        Some(object) => format!("{object}: {}", outcome.as_str()),
                        None => outcome.as_str().to_string(),
                    };
                    span.set_status(Status::error(format!(
                        "{what}, where a rejection was expected"
                    )));
                }
            }
            Event::Deleted {
                kind,
                names,
                window,
                ..
            } => {
                for name in names {
                    let mut attributes = vec![
                        KeyValue::new(attr::RESOURCE_KIND, kind.clone()),
                        KeyValue::new(attr::RESOURCE_NAME, name.clone()),
                    ];
                    if let Some(window) = window {
                        attributes.push(KeyValue::new(
                            attr::WAIT_LIMIT_MS,
                            window.as_millis() as i64,
                        ));
                    }
                    self.event(index, event::OBJECT_DELETED, attributes);
                }
            }
            Event::Recreated {
                kind,
                name,
                elapsed,
                ..
            } => {
                self.event(
                    index,
                    event::OBJECT_RECREATED,
                    vec![
                        KeyValue::new(attr::RESOURCE_KIND, kind.clone()),
                        KeyValue::new(attr::RESOURCE_NAME, name.clone()),
                        KeyValue::new(attr::ELAPSED_MS, elapsed.as_millis() as i64),
                    ],
                );
            }
            Event::VarBound { name, value, .. } => {
                self.event(
                    index,
                    event::VAR_BOUND,
                    vec![
                        KeyValue::new(attr::VAR_NAME, name.clone()),
                        KeyValue::new(attr::VAR_VALUE, value.clone()),
                    ],
                );
            }
            // A secret has no value attribute, rather than a redacted one, so nothing that reads
            // the trace mistakes the placeholder for the value.
            Event::ValueBound { name, value, .. } => {
                let mut attributes = vec![KeyValue::new(attr::VAR_NAME, name.clone())];
                if let Some(value) = value {
                    attributes.push(KeyValue::new(attr::VAR_VALUE, value.clone()));
                }
                self.event(index, event::VALUE_BOUND, attributes);
            }
            Event::ValueCarried {
                name,
                value,
                from_task,
                ..
            } => {
                let mut attributes = vec![
                    KeyValue::new(attr::VAR_NAME, name.clone()),
                    KeyValue::new(attr::VAR_FROM_TASK, from_task.clone()),
                ];
                if let Some(value) = value {
                    attributes.push(KeyValue::new(attr::VAR_VALUE, value.clone()));
                }
                self.event(index, event::VALUE_CARRIED, attributes);
            }
            Event::Holding { what, window, .. } => {
                self.event(
                    index,
                    event::REMAINS_HOLDING,
                    vec![
                        KeyValue::new(attr::DETAIL, what.clone()),
                        KeyValue::new(attr::WINDOW_MS, window.as_millis() as i64),
                    ],
                );
            }
            Event::Held { what, window, .. } => {
                self.event(
                    index,
                    event::REMAINS_HELD,
                    vec![
                        KeyValue::new(attr::DETAIL, what.clone()),
                        KeyValue::new(attr::WINDOW_MS, window.as_millis() as i64),
                    ],
                );
            }

            Event::KindWaiting {
                api_version,
                kind,
                limit,
                ..
            } => {
                self.event(
                    index,
                    event::KIND_WAITING,
                    vec![
                        KeyValue::new(attr::RESOURCE_KIND, kind.clone()),
                        KeyValue::new(attr::RESOURCE_API_VERSION, api_version.clone()),
                        KeyValue::new(attr::WAIT_LIMIT_MS, limit.as_millis() as i64),
                    ],
                );
            }
            Event::KindServed {
                api_version,
                kind,
                elapsed,
                ..
            } => {
                self.event(
                    index,
                    event::KIND_SERVED,
                    vec![
                        KeyValue::new(attr::RESOURCE_KIND, kind.clone()),
                        KeyValue::new(attr::RESOURCE_API_VERSION, api_version.clone()),
                        KeyValue::new(attr::ELAPSED_MS, elapsed.as_millis() as i64),
                    ],
                );
            }

            Event::HelmInstalling { release, chart, .. } => {
                self.event(
                    index,
                    event::HELM_INSTALLING,
                    vec![
                        KeyValue::new(attr::HELM_RELEASE, release.clone()),
                        KeyValue::new(attr::HELM_CHART, chart.clone()),
                    ],
                );
            }
            Event::HelmInstalled {
                release, elapsed, ..
            } => {
                self.event(
                    index,
                    event::HELM_INSTALLED,
                    vec![
                        KeyValue::new(attr::HELM_RELEASE, release.clone()),
                        KeyValue::new(attr::ELAPSED_MS, elapsed.as_millis() as i64),
                    ],
                );
            }
            Event::OperatorsReady {
                release,
                versions,
                elapsed,
                ..
            } => {
                self.event(
                    index,
                    event::OPERATORS_READY,
                    vec![
                        KeyValue::new(attr::OPERATORS_RELEASE, release.clone()),
                        KeyValue::new(attr::OPERATORS_VERSIONS, versions_text(versions)),
                        KeyValue::new(attr::ELAPSED_MS, elapsed.as_millis() as i64),
                    ],
                );
            }

            Event::OperatorStopped {
                operator,
                namespace,
                deployment,
                replicas,
                ..
            } => {
                self.event(
                    index,
                    event::OPERATOR_STOPPED,
                    vec![
                        KeyValue::new(attr::OPERATOR, operator.clone()),
                        KeyValue::new(semconv::K8S_DEPLOYMENT_NAME, deployment.clone()),
                        KeyValue::new(semconv::K8S_NAMESPACE_NAME, namespace.clone()),
                        KeyValue::new(attr::OPERATOR_REPLICAS, *replicas),
                    ],
                );
            }
            Event::OperatorStarted {
                operator,
                namespace,
                deployment,
                replicas,
                restored_after,
                ..
            } => {
                let mut attributes = vec![
                    KeyValue::new(attr::OPERATOR, operator.clone()),
                    KeyValue::new(semconv::K8S_DEPLOYMENT_NAME, deployment.clone()),
                    KeyValue::new(semconv::K8S_NAMESPACE_NAME, namespace.clone()),
                    KeyValue::new(attr::OPERATOR_REPLICAS, *replicas),
                ];
                if let Some(outcome) = restored_after {
                    attributes.push(KeyValue::new(
                        attr::OPERATOR_RESTORED_AFTER,
                        outcome.clone(),
                    ));
                }
                self.event(index, event::OPERATOR_STARTED, attributes);
            }

            // The step's own request goes onto the step span too, so a query for a URL or a status
            // code finds the step. The control's stays on its span event.
            Event::HttpAnswered {
                control,
                method,
                url,
                answer,
                ..
            } => {
                let (host, port) = crate::http::server(url);
                let mut attributes = vec![
                    KeyValue::new(semconv::HTTP_REQUEST_METHOD, method.clone()),
                    KeyValue::new(semconv::URL_FULL, url.clone()),
                    KeyValue::new(semconv::SERVER_ADDRESS, host),
                ];
                attributes.push(KeyValue::new(semconv::SERVER_PORT, i64::from(port)));
                match answer {
                    crate::events::HttpAnswer::Status { code, .. } => attributes.push(
                        KeyValue::new(semconv::HTTP_RESPONSE_STATUS_CODE, i64::from(*code)),
                    ),
                    crate::events::HttpAnswer::NoAnswer { failure: name, raw } => {
                        // `_OTHER` is the convention's value for an error it has no name for.
                        let name = name.clone().unwrap_or_else(|| "_OTHER".to_string());
                        attributes.push(KeyValue::new(semconv::ERROR_TYPE, name));
                        attributes.push(KeyValue::new(attr::DETAIL, raw.clone()));
                    }
                }
                let cx = self.innermost(index);
                let span = cx.span();
                if *control {
                    span.add_event(event::HTTP_CONTROL_ANSWERED, attributes);
                } else {
                    let rejection_expected = self
                        .combinations
                        .get(&index)
                        .is_some_and(|open| open.rejection_expected);
                    for attribute in &attributes {
                        if attribute.key.as_str() != attr::DETAIL
                            && (attribute.key.as_str() != semconv::ERROR_TYPE
                                || !rejection_expected)
                        {
                            span.set_attribute(attribute.clone());
                        }
                    }
                    span.add_event(event::HTTP_ANSWERED, attributes);
                }
            }
            Event::LogRead {
                pod,
                container,
                lines,
                cut,
                ..
            } => {
                self.event(
                    index,
                    event::LOG_READ,
                    vec![
                        KeyValue::new(semconv::K8S_POD_NAME, pod.clone()),
                        KeyValue::new(semconv::K8S_CONTAINER_NAME, container.clone()),
                        KeyValue::new(attr::LOG_LINES, i64::try_from(*lines).unwrap_or(i64::MAX)),
                        KeyValue::new(attr::LOG_CUT, *cut),
                    ],
                );
            }
            Event::ControlRan {
                command,
                account,
                exit_code,
                ..
            } => {
                let mut attributes = vec![
                    KeyValue::new(semconv::PROCESS_COMMAND_LINE, command.clone()),
                    KeyValue::new(semconv::PROCESS_EXIT_CODE, i64::from(*exit_code)),
                ];
                if let Some(account) = account {
                    attributes.push(KeyValue::new(attr::SERVICE_ACCOUNT, account.clone()));
                }
                self.event(index, event::COMMAND_CONTROL_RAN, attributes);
            }
            Event::RunStarted { command, .. } | Event::CheckStarted { command, .. } => {
                self.event(
                    index,
                    event::COMMAND_STARTED,
                    vec![KeyValue::new(
                        semconv::PROCESS_COMMAND_LINE,
                        command.clone(),
                    )],
                );
            }
            Event::RunCompleted { exit_code, .. } => {
                self.event(
                    index,
                    event::COMMAND_COMPLETED,
                    vec![KeyValue::new(
                        semconv::PROCESS_EXIT_CODE,
                        i64::from(*exit_code),
                    )],
                );
            }
            Event::RunFailed { error, .. } => {
                self.fail(index, event::COMMAND_FAILED, error.clone(), Vec::new());
            }
            Event::CheckPassed {
                command, elapsed, ..
            } => {
                self.event(
                    index,
                    event::CHECK_PASSED,
                    vec![
                        KeyValue::new(semconv::PROCESS_COMMAND_LINE, command.clone()),
                        KeyValue::new(attr::ELAPSED_MS, elapsed.as_millis() as i64),
                    ],
                );
            }
            Event::CheckFailed {
                command,
                error,
                elapsed,
                ..
            } => {
                self.fail(
                    index,
                    event::CHECK_FAILED,
                    error.clone(),
                    vec![
                        KeyValue::new(semconv::PROCESS_COMMAND_LINE, command.clone()),
                        KeyValue::new(attr::ELAPSED_MS, elapsed.as_millis() as i64),
                    ],
                );
            }

            Event::NamespaceEmpty => self.event(index, event::NAMESPACE_EMPTY, Vec::new()),
            Event::Paused { .. } => self.event(index, event::SCENARIO_PAUSED, Vec::new()),

            // Recorded in `--report-json` only. The `container.image.*` conventions describe one
            // container, and this is a namespace's worth.
            Event::PodImages { .. } => {}

            // A span, because it holds up teardown and its duration is the question.
            Event::StateDumpStarted { path } => {
                let parent = self.combination(index);
                let mut attributes = self.standing_attributes(index);
                attributes.push(KeyValue::new(semconv::FILE_DIRECTORY, path.clone()));
                let tracer = self.tracer.clone();
                let span = tracer
                    .span_builder(span::STATE_DUMP)
                    .with_attributes(attributes)
                    .start_with_context(&tracer, &parent);
                self.combinations.entry(index).or_default().state_dump =
                    Some(parent.with_span(span));
            }
            Event::StateDumped {
                elapsed, problems, ..
            } => {
                if let Some(cx) = self
                    .combinations
                    .get_mut(&index)
                    .and_then(|open| open.state_dump.take())
                {
                    let span = cx.span();
                    span.set_attribute(KeyValue::new(attr::ELAPSED_MS, elapsed.as_millis() as i64));
                    for problem in problems {
                        span.add_event(
                            event::STATE_DUMP_NOT_SAVED,
                            vec![KeyValue::new(attr::DETAIL, problem.clone())],
                        );
                    }
                    span.end();
                }
            }

            // Teardown is the most Kubernetes-heavy phase of a run and the one that surprises people
            // with its duration, so it gets a span rather than a pair of events.
            Event::CleanupStarted => {
                let parent = self.combination(index);
                let attributes = self.standing_attributes(index);
                let tracer = self.tracer.clone();
                let span = tracer
                    .span_builder(span::CLEANUP)
                    .with_attributes(attributes)
                    .start_with_context(&tracer, &parent);
                self.combinations.entry(index).or_default().cleanup = Some(parent.with_span(span));
            }
            Event::CleanupCompleted { elapsed } => {
                self.end_cleanup(index, Some(*elapsed), None);
            }
            Event::CleanupFailed { error, .. } => {
                self.end_cleanup(index, None, Some(error.clone()));
            }
            Event::CleanupWarning { message } => {
                let attributes = vec![KeyValue::new(attr::DETAIL, message.clone())];
                match self
                    .combinations
                    .get(&index)
                    .and_then(|open| open.cleanup.clone())
                {
                    Some(cleanup) => cleanup.span().add_event(event::CLEANUP_WARNING, attributes),
                    None => self.event(index, event::CLEANUP_WARNING, attributes),
                }
            }
        }
    }

    /// Add an event to the innermost open span.
    fn event(&mut self, index: usize, name: &'static str, attributes: Vec<KeyValue>) {
        let cx = self.innermost(index);
        cx.span().add_event(name, attributes);
    }

    /// As `event`, and mark the span failed.
    fn fail(
        &mut self,
        index: usize,
        name: &'static str,
        error: String,
        mut attributes: Vec<KeyValue>,
    ) {
        attributes.push(KeyValue::new(semconv::ERROR_TYPE, name));
        attributes.push(KeyValue::new(attr::DETAIL, error.clone()));
        let cx = self.innermost(index);
        let span = cx.span();
        span.add_event(name, attributes);
        span.set_status(Status::error(error));
    }

    fn take_assertion(&mut self, index: usize, kind: &str, name: &str) -> Option<Context> {
        self.combinations
            .get_mut(&index)?
            .assertions
            .remove(&format!("{kind}/{name}"))
    }

    fn end_task(&mut self, index: usize, task_id: &str, error: Option<String>) {
        let Some(open) = self.combinations.get_mut(&index) else {
            return;
        };
        // A failing task leaves its step and its assertion open, since the events that would close
        // them are the ones that did not arrive.
        for (_, cx) in open.assertions.drain() {
            cx.span().end();
        }
        for (_, cx) in open.steps.drain() {
            cx.span().end();
        }
        if open.current_task.as_deref() == Some(task_id) {
            open.current_task = None;
        }
        if let Some(cx) = open.tasks.remove(task_id) {
            let span = cx.span();
            if let Some(error) = error {
                span.set_attribute(KeyValue::new(semconv::ERROR_TYPE, "task_failed"));
                span.set_status(Status::error(error));
            }
            span.end();
        }
    }

    fn end_cleanup(&mut self, index: usize, elapsed: Option<Duration>, error: Option<String>) {
        let Some(cx) = self
            .combinations
            .get_mut(&index)
            .and_then(|open| open.cleanup.take())
        else {
            return;
        };
        let span = cx.span();
        if let Some(elapsed) = elapsed {
            span.set_attribute(KeyValue::new(attr::ELAPSED_MS, elapsed.as_millis() as i64));
        }
        if let Some(error) = error {
            span.set_status(Status::error(error));
        }
        span.end();
    }
}

fn span_exporter(endpoint: Option<&str>) -> Result<opentelemetry_otlp::SpanExporter> {
    let mut builder = opentelemetry_otlp::SpanExporter::builder().with_http();
    if let Some(endpoint) = endpoint {
        use opentelemetry_otlp::WithExportConfig;
        builder = builder.with_endpoint(traces_url(endpoint));
    }
    builder
        .build()
        .context("failed to build the OTLP span exporter")
}

fn versions_text(versions: &std::collections::BTreeMap<String, String>) -> String {
    versions
        .iter()
        .map(|(operator, version)| format!("{operator}={version}"))
        .collect::<Vec<_>>()
        .join(",")
}
