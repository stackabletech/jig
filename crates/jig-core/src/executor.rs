//! Walks a case's DAG, runs each task's steps, and polls assertions until they hold or the deadline
//! passes.
//!
//! One scenario at a time. Everything fixed for its duration lives in `RunContext` rather than being
//! threaded through every step function.
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use crate::{
    assertion::{
        FieldDiff, match_fields_with_keys, render_diff, render_every_diff, summarise_diff,
        summarise_every,
    },
    config::{Bind, Refusal, RunConfig, Scenario, Step},
    dag::TaskDag,
    events::{Event, RejectionOutcome, StepOutcome},
    interrupt::Interrupted,
    manifest::{Claim, ManifestDocument, read_manifest_file},
    poll::{hold_for, poll_until, poll_until_reporting},
    reactor::{
        CommandCutOff, CommandOutput, Instance, KindRef, PodStates, PodTrouble, Reactor, Refused,
        ResourceRef, ResourceScope, Stdin,
    },
    teardown::{Applied, StillTerminating, ordered_teardown},
    template::TemplateRenderer,
};

/// How long an apply waits for a kind nothing in the run is expected to install, such as an
/// apiVersion with a typo, before it fails naming the kind.
pub const UNEXPECTED_KIND_WAIT: Duration = Duration::from_secs(30);

/// The longest gap between checks for a deleted object to be back. An operator recreates what it
/// watches within a second, and `recreated:` is a claim in seconds, so the assertion interval would
/// blur it.
const RECREATION_INTERVAL: Duration = Duration::from_secs(1);

/// The longest gap between teardown's checks for what it deleted to be gone. A namespace
/// holding nothing goes within a second of its delete, so the assertion interval would make
/// teardown outlast a short test. One request a second per namespace is no load on an API server.
const TEARDOWN_INTERVAL: Duration = Duration::from_secs(1);

/// The shortest life of a token for a step's `as:`, which is also the shortest the TokenRequest API
/// issues. A step that may run longer gets a token for its deadline and a minute more.
const TOKEN_LIFETIME: Duration = Duration::from_mins(10);

/// How long a pod has to keep failing to pull an image its registry says does not exist before an
/// assertion stops waiting for its deadline.
///
/// The kubelet retries a failed pull after 10 seconds and again 20 seconds later, so the failure
/// has to survive two more pulls: a tag being pushed as the step starts, or a registry that
/// briefly answers 404, gets past it.
pub const MISSING_IMAGE_GRACE: Duration = Duration::from_secs(45);

/// A step's command, rendered and checked on the host. Nothing has reached the cluster yet.
struct ResolvedCommand {
    /// What messages quote: the line without the in-pod wrapper, which no test wrote.
    shown: String,
    /// What the test wrote, for the progress lines.
    described: String,
    /// `None` for a shell command, which runs as `shown`.
    program: Option<InPod>,
}

/// A `program:`, and the lines that put it into its pod and run it there.
struct InPod {
    /// As the test named it, for messages.
    name: String,
    pod: String,
    copy: String,
    probe: String,
    /// `shown` under [`IN_POD_WATCHDOG`], for a container that has `sh`.
    watched: String,
}

/// Render a step's command and build the lines that run it.
///
/// For a program this checks the one thing the host can, that the file exists, so a typo fails
/// the step before anything is copied rather than at its deadline.
fn resolve_command(
    command: &crate::config::Command,
    ctx: &RunContext<'_>,
) -> Result<ResolvedCommand> {
    use crate::config::Command;
    let spec = match command {
        Command::Shell(command) => {
            let rendered = ctx.renderer.render_string(command)?;
            return Ok(ResolvedCommand {
                shown: rendered.clone(),
                described: rendered,
                program: None,
            });
        }
        Command::Program(spec) => spec,
        Command::Http(_) => unreachable!("an 'http' request is sent by execute_http_step"),
        Command::Log(_) => unreachable!("a 'log' step is read by execute_log_step"),
    };

    let program = ctx.renderer.render_string(&spec.program)?;
    let host_path = ctx.case_dir.join(&program);
    // Checked because it is the one mistake `jig render` can catch for free, and because a
    // typo'd filename otherwise costs a whole cluster run to discover. Existence only — nothing
    // reads the file, so a compiled binary is as valid as a shell script.
    if !host_path.exists() {
        anyhow::bail!(
            "program '{program}' does not exist at {} — the path is relative to the case \
             directory",
            host_path.display()
        );
    }

    let pod = ctx.renderer.render_string(&spec.pod)?;
    let container = match &spec.container {
        Some(name) => format!(
            " --container={}",
            crate::reactor::shell_quote(&ctx.renderer.render_string(name)?)
        ),
        None => String::new(),
    };
    let mut args = Vec::new();
    for arg in &spec.args {
        args.push(crate::reactor::shell_quote(
            &ctx.renderer.render_string(arg)?,
        ));
    }

    // jig owns the path inside the pod, so no test has to invent a convention for it.
    let basename = std::path::Path::new(&program)
        .file_name()
        .map_or_else(|| program.clone(), |n| n.to_string_lossy().to_string());
    let remote = format!("/tmp/jig-{basename}");

    // Absolute: this runs with the case directory as its working directory, so a case-relative
    // path would be resolved against itself. Existence was just checked, so canonicalising
    // cannot fail for a reason the message above has not already covered.
    let host_path = host_path.canonicalize().unwrap_or(host_path);
    // Every interpolation is quoted, not only the `args` a case supplies: the host path is
    // wherever the repository happens to be checked out, and a directory with a space in it
    // would otherwise split into two arguments and fail the copy for a reason naming neither.
    let copy = format!(
        "kubectl cp -n {ns} {host} {target}{container} && \
         kubectl exec -n {ns} {pod}{container} -- chmod +x {remote}",
        ns = ctx.namespace,
        host = crate::reactor::shell_quote(&host_path.display().to_string()),
        target = crate::reactor::shell_quote(&format!("{pod}:{remote}")),
        pod = crate::reactor::shell_quote(&pod),
        remote = crate::reactor::shell_quote(&remote),
    );
    let probe = format!(
        "kubectl exec -n {ns} {pod}{container} -- sh -c :",
        ns = ctx.namespace,
        pod = crate::reactor::shell_quote(&pod),
    );

    let args = if args.is_empty() {
        String::new()
    } else {
        format!(" {}", args.join(" "))
    };
    let shown = format!(
        "kubectl exec -n {ns} {pod}{container} -- {remote}{args}",
        ns = ctx.namespace,
        pod = crate::reactor::shell_quote(&pod),
        remote = crate::reactor::shell_quote(&remote),
    );
    let described = format!("{program}{args} (in {pod})");
    let watched = format!(
        "kubectl exec -i -n {ns} {pod}{container} -- sh -c {watchdog} sh {remote}{args}",
        ns = ctx.namespace,
        pod = crate::reactor::shell_quote(&pod),
        watchdog = crate::reactor::shell_quote(&IN_POD_WATCHDOG.join("\n")),
        remote = crate::reactor::shell_quote(&remote),
    );
    Ok(ResolvedCommand {
        shown,
        described,
        program: Some(InPod {
            name: program,
            pod,
            copy,
            probe,
            watched,
        }),
    })
}

/// Runs a `program:` and its arguments (`"$@"`) so that it ends with its `kubectl exec`.
///
/// Ending the local `kubectl` closes the exec stream but signals nothing in the container, so the
/// program would run on. The closed stream does close the shell's stdin, which jig otherwise holds
/// open, and the background loop answers that end of file with SIGTERM to the exec's process group,
/// then SIGKILL five seconds later if the program is still there. `-$$` names that
/// group because the container runtime makes each exec a group leader; where one does not, only
/// the program is signalled.
///
/// The outer shell traps SIGTERM and reaps the program and the loop before it exits, because a
/// child it leaves behind is reparented to the container's PID 1, which may never reap it. Only the
/// SIGKILL takes the outer shell down too.
///
/// The loop reads a copy of stdin on fd 3 because a shell without job control gives a background
/// list `/dev/null` as its stdin. Shell builtins plus `sleep`; without `sleep` the SIGKILL follows
/// at once. One line per element, joined by newlines.
pub const IN_POD_WATCHDOG: &[&str] = &[
    "exec 3<&0",
    "trap 'cut_off=1' TERM",
    r#""$@" </dev/null 3<&- & p=$!"#,
    "{",
    "  trap : TERM",
    "  while read -r _; do :; done",
    "  kill -TERM -$$ 2>/dev/null || kill -TERM $p",
    "  sleep 5",
    "  if kill -0 $p 2>/dev/null; then kill -KILL -$$ 2>/dev/null || kill -KILL $p; fi",
    "} <&3 & w=$!",
    "wait $p; s=$?",
    "while kill -0 $p 2>/dev/null; do wait $p; s=$?; done",
    r#"[ "$cut_off" ] || kill -KILL $w 2>/dev/null"#,
    "wait $w 2>/dev/null",
    "exit $s",
];

pub struct Runner {
    reactor: Arc<dyn Reactor>,
    /// What explains a failure, such as the namespace's pods and events, is read with jig's own
    /// identity, also in a step with `as:`, whose account may not read them.
    diagnostics: Arc<dyn Reactor>,
}

/// Everything that is fixed for the duration of one scenario.
///
/// `Copy` because every field is a shared reference, so handing a task its own context copies
/// pointers and nothing else.
#[derive(Clone, Copy)]
struct RunContext<'a> {
    case_dir: &'a Path,
    stamp: &'a crate::stamp::Stamp,
    renderer: &'a TemplateRenderer,
    namespace: &'a str,
    /// Every namespace of the case, the run's own first, then the case's `namespaces:` in
    /// declaration order.
    namespaces: &'a [String],
    /// The namespace's UID, for the ownerReference put on every cluster-scoped object jig applies.
    namespace_uid: &'a str,
    /// Objects the run does not own: no ownerReference, and teardown leaves them alone.
    cluster_scoped_allow: &'a [crate::config::AllowEntry],
    /// Kinds expected to appear during the run, which an apply waits for to its full deadline.
    unserved_allow: &'a [crate::config::KindEntry],
    /// `(apiVersion, kind)` of every kind a CRD applied in this scenario serves.
    installed_kinds: &'a std::sync::Mutex<Vec<(String, String)>>,
    opts: &'a RunOptions,
    applied: &'a AppliedLog,
    event_tx: &'a EventSink,
    /// Every value a `bind:` has bound so far, by name. A name is bound once per case.
    bound: &'a std::sync::Mutex<HashMap<String, BoundValue>>,
    operators: &'a std::sync::Mutex<OperatorsState>,
    /// The operators the running task's `operator:` steps stopped and no step has started yet.
    stopped: &'a std::sync::Mutex<Vec<StoppedOperator>>,
}

/// An operator a step stopped, or tried to: recorded before the patch is sent, so a patch whose
/// answer was lost is still looked at when the task ends.
#[derive(Debug, Clone)]
struct StoppedOperator {
    operator: String,
    namespace: String,
    deployment: String,
}

/// What the case's `operators:` and its `operators:` steps have done so far.
#[derive(Debug, Default)]
struct OperatorsState {
    /// Rendered and resolved against the case directory, for every stackablectl call after the
    /// install.
    release_file: Option<std::path::PathBuf>,
    /// `{{ operators.version }}`. Unset while the release names more than one operator version.
    version: Option<String>,
    /// The task of the latest `operators:` step, and when it found every operator at the release.
    upgraded: Option<(String, Instant)>,
}

/// What a `bind:` bound, and where.
#[derive(Debug, Clone)]
struct BoundValue {
    task_id: String,
    value: String,
    secret: bool,
}

/// A scenario's event channel. Every event leaves through [`Self::send`], which replaces the value
/// of each secret bound so far, so no printer, report or trace sees one.
pub(crate) struct EventSink {
    tx: mpsc::UnboundedSender<Event>,
    /// Each secret's value and what replaces it, longest value first, so a secret that contains
    /// another is replaced whole.
    secrets: std::sync::Mutex<Vec<(String, String)>>,
}

impl EventSink {
    fn new(tx: mpsc::UnboundedSender<Event>) -> Self {
        Self {
            tx,
            secrets: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Fails as the channel's own `send` does, once the receiver is gone, and every call site
    /// ignores that the same way.
    fn send(&self, mut event: Event) -> Result<(), mpsc::error::SendError<()>> {
        let secrets = self
            .secrets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !secrets.is_empty() {
            event.replace_text(&|text| *text = redact(text, &secrets));
        }
        drop(secrets);
        self.tx.send(event).map_err(|_| mpsc::error::SendError(()))
    }

    /// From now on, `value` is printed as `<secret name>`.
    fn add_secret(&self, name: &str, value: &str) {
        let mut secrets = self.secrets.lock().expect("the lock must not be poisoned");
        // A `check:` registers each attempt's output, and polls for minutes.
        if secrets.iter().any(|(known, _)| known == value) {
            return;
        }
        secrets.push((value.to_string(), format!("<secret {name}>")));
        secrets.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
    }

    fn redact(&self, text: &str) -> String {
        redact(
            text,
            &self.secrets.lock().expect("the lock must not be poisoned"),
        )
    }

    fn redact_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        let secrets = self.secrets.lock().expect("the lock must not be poisoned");
        let mut bytes = bytes.to_vec();
        for (value, replacement) in secrets.iter() {
            let (value, replacement) = (value.as_bytes(), replacement.as_bytes());
            let mut out = Vec::with_capacity(bytes.len());
            let mut rest = bytes.as_slice();
            while let Some(at) = rest.windows(value.len()).position(|window| window == value) {
                out.extend_from_slice(&rest[..at]);
                out.extend_from_slice(replacement);
                rest = &rest[at + value.len()..];
            }
            out.extend_from_slice(rest);
            bytes = out;
        }
        bytes
    }

    fn has_secrets(&self) -> bool {
        !self
            .secrets
            .lock()
            .expect("the lock must not be poisoned")
            .is_empty()
    }
}

fn redact(text: &str, secrets: &[(String, String)]) -> String {
    let mut text = text.to_string();
    for (value, replacement) in secrets {
        if text.contains(value.as_str()) {
            text = text.replace(value.as_str(), replacement);
        }
    }
    text
}

/// Rewrites every file under `dir` that holds a secret's value. Best effort, as the dump is.
///
/// Byte by byte, because a pod log is not always UTF-8, and one stray byte would otherwise keep
/// the whole file as it was.
fn redact_dir(dir: &Path, sink: &EventSink) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            redact_dir(&path, sink);
        } else if let Ok(bytes) = std::fs::read(&path) {
            let redacted = sink.redact_bytes(&bytes);
            if redacted != bytes {
                let _ = std::fs::write(&path, redacted);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub assertions_enabled: bool,
    /// Identifies one `jig run`, shared by every combination it starts, so
    /// `-l jig.stackable.tech/run=<id>` selects the whole invocation. Lives here rather than being
    /// generated per scenario, because it has to be the same across combinations.
    pub run_id: String,
    pub cleanup: CleanupMode,
    pub fail_fast: bool,
    pub timeout: Duration,
    /// A ceiling on every task deadline, including one a task declares for itself.
    ///
    /// Distinct from `timeout`, which only supplies a default to tasks that declare none. Never
    /// right for a real run: it is for checking that an assertion fails at all.
    pub max_timeout: Option<Duration>,
    pub poll_interval: Duration,
    /// Bounds the whole ordered teardown, including waiting for the namespace to actually go.
    pub cleanup_timeout: Duration,
    /// Where a scenario's state is written before teardown. `None` writes nothing.
    pub dump: Option<crate::dump::StateDump>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupMode {
    Always,
    OnSuccess,
    Never,
}

#[derive(Debug)]
pub struct RunResult {
    pub passed: bool,
    /// Ctrl+C arrived while this scenario was mid-DAG, so it stopped early, and no task had failed.
    /// A scenario with a failed task is failed, interrupted or not.
    ///
    /// Separate from `passed`, which stays false: an abandoned run neither passed nor failed, so
    /// `!any_failed` alone would call it a success.
    pub cancelled: bool,
    pub tasks_passed: usize,
    pub tasks_failed: usize,
    pub tasks_skipped: usize,
    /// How long the test took: every task, plus namespace creation, and deliberately *not* cleanup.
    pub elapsed: Duration,
    /// How long teardown took, or `None` when it was skipped. Distinct from `Some(0s)`, which would
    /// claim a teardown ran and took no time.
    pub cleanup_elapsed: Option<Duration>,
    /// Why a task failed for a reason outside the test, from the first task that did. See
    /// [`crate::environment`].
    pub environmental: Option<String>,
    /// The operators the case's `operators:` installed and teardown did not remove, because the
    /// namespace was kept or the removal failed. Empty when it installed none, or removed them.
    pub kept_operators: Vec<String>,
}

impl Runner {
    pub fn new(reactor: Arc<dyn Reactor>) -> Self {
        Self {
            diagnostics: reactor.clone(),
            reactor,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "these come from genuinely different places and bundling them would be an abstraction \
              invented for the lint"
    )]
    pub async fn run_scenario(
        &self,
        name: &str,
        scenario: &Scenario,
        config: &RunConfig,
        case_dir: &Path,
        opts: &RunOptions,
        dimensions: &HashMap<String, yaml_serde::Value>,
        facts: &crate::facts::ClusterFacts,
        event_tx: mpsc::UnboundedSender<Event>,
    ) -> Result<RunResult> {
        let start = Instant::now();
        let event_tx = EventSink::new(event_tx);

        let namespace = format!("jig-{name}-{}", random_suffix());

        let _ = event_tx.send(Event::ScenarioStarted {
            name: name.to_string(),
            namespace: namespace.clone(),
        });

        let stamp = crate::stamp::Stamp::new(name, &opts.run_id, &namespace, dimensions)
            .with_command_line(&config.command_line_for(scenario))
            .with_facts(facts)
            .with_max_timeout(opts.max_timeout);

        // The case's own consts join jig.yaml's, so a table declared beside the tasks that use it
        // is visible to every manifest, assertion and `run:` step in the case.
        //
        // Before the namespace exists, not after: the namespace's own declared labels are rendered
        // and conditioned like everything else, so the renderer has to be up first. It only needs the
        // namespace *name*, which is generated above. A config that cannot render now also fails
        // before a namespace is created rather than orphaning one.
        let consts = crate::config::merge_consts(config, scenario)?;
        let extra_namespaces = scenario.extra_namespaces(&namespace);
        let renderer = TemplateRenderer::new(&namespace, &consts, dimensions, facts, case_dir)
            .with_namespaces(&extra_namespaces);

        let mut namespace_labels = stamp.labels(None);
        namespace_labels.extend(declared_namespace_labels(
            &config.file.namespace,
            &renderer,
        )?);

        // Before the namespace, like the renderer above: a scenario whose DAG cannot be built fails
        // without orphaning one.
        let mut dag = TaskDag::build(&scenario.tasks)?;

        // No context added here: the reactor's own says the same thing and names the namespace,
        // and both together read as "failed to create namespace: failed to create namespace: ...".
        let namespace_uid = self
            .reactor
            .create_namespace(&namespace, &namespace_labels)
            .await?;
        let mut namespaces = vec![namespace.clone()];
        // After the run's own, with the same labels, so `jig cleanup` finds every one a killed run
        // left, and teardown removes them before the run's own.
        for (name, extra) in &extra_namespaces {
            if let Err(e) = self
                .reactor
                .create_namespace(extra, &namespace_labels)
                .await
            {
                self.tear_down(&namespaces, &AppliedLog::default(), opts, &event_tx)
                    .await;
                return Err(e);
            }
            namespaces.push(extra.clone());
            let _ = event_tx.send(Event::NamespaceCreated {
                name: name.clone(),
                namespace: extra.clone(),
            });
        }

        let applied = AppliedLog::default();
        let installed_kinds = std::sync::Mutex::new(Vec::new());
        let bound = std::sync::Mutex::new(HashMap::new());
        let operators = std::sync::Mutex::new(OperatorsState::default());
        let stopped = std::sync::Mutex::new(Vec::new());
        let ctx = RunContext {
            case_dir,
            stamp: &stamp,
            renderer: &renderer,
            namespace: &namespace,
            namespaces: &namespaces,
            namespace_uid: &namespace_uid,
            cluster_scoped_allow: &config.file.cluster_scoped.allow,
            unserved_allow: &config.file.unserved_kinds.allow,
            installed_kinds: &installed_kinds,
            opts,
            applied: &applied,
            event_tx: &event_tx,
            bound: &bound,
            operators: &operators,
            stopped: &stopped,
        };
        let mut reported_skips: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut any_failed = false;
        let mut environmental = None;
        while !dag.is_done() {
            // One task per pass, so a task unblocked by the one that just finished takes its
            // declared place immediately rather than waiting behind tasks declared after it.
            let ready = dag.ready_tasks();
            let Some(task_id) = ready.first() else {
                break;
            };

            // Stop starting work once interrupted, so teardown starts on a namespace that is
            // standing still rather than one still being applied to.
            if crate::interrupt::is_interrupted() {
                break;
            }

            let task = scenario
                .tasks
                .iter()
                .find(|t| t.id == *task_id)
                .expect("task must exist in scenario");

            dag.mark_running(task_id);
            match self.run_task(task, scenario, &ctx).await {
                TaskVerdict::Skipped => {
                    dag.mark_skipped_conditional(task_id);
                    reported_skips.insert(task_id.clone());
                }
                TaskVerdict::Passed => {
                    dag.mark_completed(task_id);
                    let _ = event_tx.send(Event::TaskCompleted {
                        task_id: task_id.clone(),
                    });
                }
                // The interrupt is what made the step return, so this is not the task's verdict,
                // and its dependents did not lose a dependency.
                TaskVerdict::Cancelled(e) => {
                    let _ = event_tx.send(Event::TaskCancelled {
                        task_id: task_id.clone(),
                        reason: format!("{e:#}"),
                    });
                    break;
                }
                TaskVerdict::Failed(e) => {
                    any_failed = true;
                    if environmental.is_none()
                        && let Some(failure) =
                            e.downcast_ref::<crate::environment::EnvironmentalFailure>()
                    {
                        environmental = Some(event_tx.redact(&failure.reason));
                    }
                    fail_task(
                        &mut dag,
                        scenario,
                        &mut reported_skips,
                        &event_tx,
                        task_id,
                        &e,
                    );
                    if opts.fail_fast {
                        break;
                    }
                }
            }
        }

        let (passed, failed, skipped) = dag.summary();
        let elapsed = start.elapsed();

        // While the pods still exist. A floating tag can move between runs, so the version a
        // combination names does not say which build ran.
        if !crate::interrupt::is_interrupted() {
            self.record_pod_images(&namespace, &event_tx).await;
        }

        // Under every cleanup mode, because a CI job deletes the cluster after the run whatever jig
        // kept. Not after an interrupt, which asked for the run to end rather than for a dump that
        // can take a minute.
        if !crate::interrupt::is_interrupted()
            && let Some(dump) = &opts.dump
            && (any_failed || dump.on == crate::dump::DumpOn::Always)
        {
            self.dump_state(&namespace, &extra_namespaces, dump, &event_tx)
                .await;
        }

        let should_cleanup = match opts.cleanup {
            CleanupMode::Always => true,
            // A cancelled task is not a failure, so an interrupted scenario is torn down unless a
            // task failed before the signal.
            CleanupMode::OnSuccess => {
                !any_failed || self.holds_nothing(&namespaces, &applied, &event_tx).await
            }
            CleanupMode::Never => false,
        };

        let installed = applied.operators();
        let (cleanup_elapsed, teardown_failed, discovery_failure, kept_operators) =
            if should_cleanup {
                let teardown = self.tear_down(&namespaces, &applied, opts, &event_tx).await;
                (
                    Some(teardown.elapsed),
                    teardown.failed,
                    teardown.discovery_failure,
                    if teardown.operators_removed {
                        Vec::new()
                    } else {
                        installed
                    },
                )
            } else {
                (None, false, None, installed)
            };
        let policy = crate::config::teardown_policy(&config.file, scenario);
        let teardown_fails_it =
            teardown_failed && policy == crate::config::TeardownPolicy::MustSucceed;
        if environmental.is_none() {
            environmental = crate::environment::held_by_discovery_failure(
                policy,
                &namespace,
                discovery_failure.as_deref(),
            );
        }

        // A task that failed before the signal is the verdict, so only a scenario with no failure
        // counts as abandoned.
        let cancelled = crate::interrupt::is_interrupted() && !any_failed;
        let result = RunResult {
            passed: !any_failed && !cancelled && !teardown_fails_it,
            cancelled,
            tasks_passed: passed,
            tasks_failed: failed,
            tasks_skipped: skipped,
            elapsed,
            cleanup_elapsed,
            environmental,
            kept_operators,
        };

        let _ = event_tx.send(Event::ScenarioCompleted {
            passed: result.passed,
            cancelled: result.cancelled,
            elapsed: result.elapsed,
        });

        Ok(result)
    }

    /// Runs one task: its `if:`, its `vars:` and its steps. Sends every event up to the verdict
    /// and none after it; the caller marks the DAG and reports the outcome.
    async fn run_task(
        &self,
        task: &crate::config::Task,
        scenario: &Scenario,
        ctx: &RunContext<'_>,
    ) -> TaskVerdict {
        let task_id = &task.id;
        let carried = carried_values(task, scenario, ctx);
        // What the task's templates read as `vars.<name>`, starting with what tasks it needs
        // bound. Secrets are left out, since no template renders one.
        let mut values: HashMap<String, String> = carried
            .iter()
            .filter_map(|carried| match carried {
                Carried::Value { name, bound, .. } if !bound.secret => {
                    Some((name.clone(), bound.value.clone()))
                }
                _ => None,
            })
            .collect();
        let operators_renderer;
        let carried_renderer;
        let mut task_ctx = *ctx;
        if let Some(version) = lock_operators(ctx).version.clone() {
            operators_renderer = ctx.renderer.with_operators(&version);
            task_ctx.renderer = &operators_renderer;
        }
        if !values.is_empty() {
            carried_renderer = task_ctx.renderer.with_vars(&values);
            task_ctx.renderer = &carried_renderer;
        }

        if let Some(condition) = &task.if_condition {
            let holds = task_ctx
                .renderer
                .evaluate_condition(condition)
                .with_context(|| format!("failed to evaluate if condition for task '{task_id}'"));
            match holds {
                Err(e) => {
                    let _ = ctx.event_tx.send(Event::TaskStarted {
                        task_id: task_id.clone(),
                    });
                    return TaskVerdict::Failed(e);
                }
                Ok(false) => {
                    let _ = ctx.event_tx.send(Event::TaskSkipped {
                        task_id: task_id.clone(),
                        reason: format!("condition '{condition}' is false"),
                    });
                    return TaskVerdict::Skipped;
                }
                // Without this, a task that ran because of an `if:` looks identical to one with no
                // condition, and with facts in play "why did this run here and not there" is the
                // question being asked.
                Ok(true) => {
                    let _ = ctx.event_tx.send(Event::TaskConditionMet {
                        task_id: task_id.clone(),
                        condition: condition.clone(),
                    });
                }
            }
        }

        let _ = ctx.event_tx.send(Event::TaskStarted {
            task_id: task_id.clone(),
        });
        for carried in carried {
            match carried {
                Carried::Value {
                    name,
                    bound,
                    is_read: true,
                } => {
                    let _ = ctx.event_tx.send(Event::ValueCarried {
                        task_id: task_id.clone(),
                        name,
                        value: (!bound.secret).then_some(bound.value),
                        from_task: bound.task_id,
                    });
                }
                Carried::Value { .. } => {}
                Carried::Missing { name, from_task } => {
                    return TaskVerdict::Failed(anyhow::anyhow!(
                        "task '{task_id}' reads '{name}', which task '{from_task}' binds, and \
                         '{from_task}' bound nothing because it was skipped"
                    ));
                }
            }
        }

        let opts = ctx.opts;
        let task_timeout = match opts.max_timeout {
            Some(ceiling) => task.timeout.unwrap_or(opts.timeout).min(ceiling),
            None => task.timeout.unwrap_or(opts.timeout),
        };

        // Read the task's `vars:` before its steps, so the steps can read them.
        if !task.vars.is_empty() {
            let deadline = Instant::now() + task_timeout;
            match self
                .resolve_vars(task_id, &task.vars, deadline, &task_ctx)
                .await
            {
                Ok(vars) => values.extend(vars),
                Err(e) => return TaskVerdict::of_error(e),
            }
        }

        let result = self
            .execute_task(task_id, &task.steps, task_timeout, values, &task_ctx)
            .await;
        let result = self.restore_operators(task_id, result, ctx).await;
        if let Err(e) = result {
            return TaskVerdict::of_error(e);
        }
        match self.warnings_since_upgrade(task, scenario, ctx).await {
            Ok(()) => TaskVerdict::Passed,
            Err(e) => TaskVerdict::Failed(e),
        }
    }

    /// Starts every operator the task stopped and no step started, whatever the task's `result`, and
    /// returns that result. A start that fails makes the task fail as a failure outside the test,
    /// which stops the run, because every later combination would run without the operator.
    ///
    /// After an interrupt it only sends the patches: the signal handler's exit does not wait for a
    /// rollout.
    async fn restore_operators(
        &self,
        task_id: &str,
        result: Result<()>,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let stopped =
            std::mem::take(&mut *ctx.stopped.lock().expect("the lock must not be poisoned"));
        if stopped.is_empty() {
            return result;
        }
        let outcome = match &result {
            Ok(()) => "passed",
            Err(e) if e.is::<Interrupted>() => "cancelled",
            Err(_) => "failed",
        };
        let deadline = crate::interrupt::teardown_deadline(ctx.opts.cleanup_timeout);
        let mut failed = Vec::new();
        let mut errors = Vec::new();
        for operator in stopped.iter().rev() {
            if let Err(error) = self
                .start_operator(task_id, operator, Some(outcome), deadline, ctx)
                .await
            {
                failed.push(operator.operator.as_str());
                errors.push(format!("{}: {error:#}", operator.operator));
            }
        }
        if failed.is_empty() {
            return result;
        }
        let restore = format!(
            "could not start {} again after the task {outcome}: {}",
            failed.join(", "),
            errors.join("; ")
        );
        let error = match result {
            Ok(()) => restore.clone(),
            Err(e) if e.is::<Interrupted>() => {
                return Err(Interrupted(format!("{e:#}; {restore}")).into());
            }
            Err(e) => format!("{e:#}\n{restore}"),
        };
        Err(anyhow::Error::new(
            crate::environment::EnvironmentalFailure {
                reason: format!(
                    "{restore}, and every combination still to run would run without it; jig cleanup \
                 --run {} starts it",
                    ctx.opts.run_id
                ),
                error,
            },
        ))
    }

    /// Fails when a Warning Event about a `*.stackable.tech` object is newer than the moment the
    /// latest `operators:` step found every operator at its release, for the task of that step and
    /// every task that needs it. A reconcile the
    /// new operator fails is reported that way, while the object's status can still say what the
    /// old operator wrote.
    async fn warnings_since_upgrade(
        &self,
        task: &crate::config::Task,
        scenario: &Scenario,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let Some((upgrade_task, started)) = lock_operators(ctx).upgraded.clone() else {
            return Ok(());
        };
        if task.id != upgrade_task
            && !scenario
                .needed_tasks(&task.id)
                .contains(upgrade_task.as_str())
        {
            return Ok(());
        }
        let kinds: HashSet<String> = self
            .reactor
            .discover_kinds(crate::release::STACKABLE_GROUP_SUFFIX)
            .await
            .context("failed to find the Stackable kinds, to read their Warning Events")?
            .into_iter()
            .map(|kind| kind.kind)
            .collect();
        let since = started.elapsed();
        let events = self
            .reactor
            .warning_events(ctx.namespace)
            .await
            .context("failed to read the Warning Events since the operators changed")?;
        let lines: Vec<String> = events
            .iter()
            .filter(|event| event.age.is_some_and(|age| age < since))
            .filter(|event| {
                event
                    .object
                    .split_once('/')
                    .is_some_and(|(kind, _)| kinds.contains(kind))
            })
            .map(|event| format!("  {event}"))
            .collect();
        if lines.is_empty() {
            return Ok(());
        }
        anyhow::bail!(
            "the operators reported a Warning Event about a Stackable object after task \
             '{upgrade_task}' changed them:\n{}",
            lines.join("\n")
        )
    }

    /// Ordered teardown, not a bare namespace delete — see teardown.rs.
    ///
    /// A failure is reported rather than returned, because a wedged namespace is otherwise
    /// invisible, and whether it costs the combination is the caller's decision. Returns the time
    /// spent either way, since a teardown that failed still consumed the wall clock, whether it
    /// failed, and the message of an API group failing discovery when that is what held the
    /// namespace.
    ///
    /// The operators of the case's `operators:` are removed once the namespace is gone, and left
    /// installed when it is not.
    async fn tear_down(
        &self,
        namespaces: &[String],
        applied: &AppliedLog,
        opts: &RunOptions,
        event_tx: &EventSink,
    ) -> Teardown {
        let started = Instant::now();
        let _ = event_tx.send(Event::CleanupStarted);
        let deadline = crate::interrupt::teardown_deadline(opts.cleanup_timeout);
        let interval = opts.poll_interval.min(TEARDOWN_INTERVAL);
        let warn = |message: String| {
            let _ = event_tx.send(Event::CleanupWarning { message });
        };
        // The case's other namespaces before the run's own, which owns every cluster-scoped object
        // the run applied. One that does not go is reported, and the rest are still torn down.
        let mut result = Ok(());
        for namespace in namespaces.iter().rev() {
            let outcome = ordered_teardown(
                self.reactor.as_ref(),
                namespace,
                &applied.in_apply_order(namespace, &namespaces[0]),
                deadline,
                interval,
                crate::teardown::DISCOVERY_FAILURE_GRACE,
                &warn,
            )
            .await;
            match outcome {
                Err(e) if result.is_err() => warn(format!("{e:#}")),
                Err(e) => result = Err(e),
                Ok(()) => {}
            }
        }
        let operators = applied.operators();
        let result = match result {
            Ok(()) if !operators.is_empty() => {
                crate::release::remove(self.reactor.as_ref(), &operators, deadline, interval, &warn)
                    .await
                    .map(|_| true)
                    .with_context(|| {
                        format!(
                            "the namespace is gone, but the operators {} were not removed",
                            operators.join(", ")
                        )
                    })
            }
            Ok(()) => Ok(false),
            Err(e) => {
                if !operators.is_empty() {
                    warn(format!(
                        "the operators {} stay installed, since the namespace did not go",
                        operators.join(", ")
                    ));
                }
                Err(e)
            }
        };
        match result {
            Ok(operators_removed) => {
                let _ = event_tx.send(Event::CleanupCompleted {
                    elapsed: started.elapsed(),
                });
                Teardown {
                    elapsed: started.elapsed(),
                    failed: false,
                    discovery_failure: None,
                    operators_removed,
                }
            }
            Err(e) => {
                let still = e.downcast_ref::<StillTerminating>();
                let _ = event_tx.send(Event::CleanupFailed {
                    error: format!("{e:#}"),
                    terminating: still.map(|still| still.conditions.clone()),
                    remaining: still.map(|still| still.remaining.clone()),
                });
                Teardown {
                    elapsed: started.elapsed(),
                    failed: true,
                    discovery_failure: still.and_then(|still| still.discovery_failure.clone()),
                    operators_removed: false,
                }
            }
        }
    }

    /// Whether a failed scenario's namespace has nothing in it to inspect, which is announced with
    /// `NamespaceEmpty`.
    ///
    /// Anything jig applied counts even if it has since gone, and so does a namespace that cannot
    /// be listed, since keeping an empty namespace costs less than deleting the evidence.
    async fn holds_nothing(
        &self,
        namespaces: &[String],
        applied: &AppliedLog,
        event_tx: &EventSink,
    ) -> bool {
        // Operators installed by the case are kept with the namespace, to be looked at together.
        if applied.has_resources() || !applied.operators().is_empty() {
            return false;
        }
        // The case's namespaces are kept or deleted together, so each has to be empty.
        for namespace in namespaces {
            match self.reactor.namespace_contents(namespace).await {
                Ok(contents) if contents.is_empty() => {}
                Ok(_) => return false,
                Err(e) => {
                    tracing::debug!("keeping {namespace}, its contents could not be read: {e:#}");
                    return false;
                }
            }
        }
        let _ = event_tx.send(Event::NamespaceEmpty);
        true
    }

    /// Never fails. A read that errors or gets no answer within the limit sends nothing, because
    /// the images are a record for the JSON report and not part of the verdict.
    async fn record_pod_images(&self, namespace: &str, event_tx: &EventSink) {
        const READ_TIMEOUT: Duration = Duration::from_secs(10);
        if let Ok(Ok(pods)) = tokio::time::timeout(READ_TIMEOUT, self.reactor.pods(namespace)).await
            && !pods.images.is_empty()
        {
            let _ = event_tx.send(Event::PodImages {
                images: pods.images,
            });
        }
    }

    /// Never fails, and never takes longer than `dump.time_limit`: a dump that cannot be written is
    /// reported and teardown goes ahead.
    async fn dump_state(
        &self,
        namespace: &str,
        extra_namespaces: &[(String, String)],
        dump: &crate::dump::StateDump,
        event_tx: &EventSink,
    ) {
        let dir = dump.dir.join(namespace);
        let path = dir.display().to_string();
        let _ = event_tx.send(Event::StateDumpStarted { path: path.clone() });
        let started = Instant::now();
        // The operators' logs after the namespace, which says more about this failure.
        let save = async {
            let mut problems = self.reactor.dump_namespace(namespace, &dir).await?;
            // Inside the run's directory, so the one path the report names holds every namespace.
            for (name, extra) in extra_namespaces {
                match self
                    .reactor
                    .dump_namespace(extra, &dir.join("namespaces").join(name))
                    .await
                {
                    Ok(more) => problems.extend(more),
                    Err(e) => problems.push(format!("{e:#}")),
                }
            }
            for (operator_namespace, pods) in &dump.operator_pods {
                match self
                    .reactor
                    .dump_pod_logs(operator_namespace, pods, &dir.join("operators"))
                    .await
                {
                    Ok(more) => problems.extend(more),
                    Err(e) => problems.push(format!("{e:#}")),
                }
            }
            anyhow::Ok(problems)
        };
        let problems = match tokio::time::timeout(dump.time_limit, save).await {
            Ok(Ok(problems)) => problems,
            Ok(Err(e)) => vec![format!("{e:#}")],
            Err(_) => vec![format!(
                "stopped after {}s, so whatever was still being read is missing",
                dump.time_limit.as_secs()
            )],
        };
        if !problems.is_empty() {
            let mut text = problems.join("\n");
            text.push('\n');
            // Best effort: when the directory could not be created, this fails the same way, and
            // the event below still says so.
            let _ = tokio::fs::write(dir.join("problems.txt"), text).await;
        }
        // Pod logs and objects can quote what a `bind:` read, and a dump outlives the run.
        if event_tx.has_secrets() {
            redact_dir(&dir, event_tx);
        }
        let written = tokio::fs::try_exists(&dir).await.unwrap_or(false);
        let _ = event_tx.send(Event::StateDumped {
            path: written.then_some(path),
            elapsed: started.elapsed(),
            problems,
        });
    }

    /// What Kubernetes was complaining about in this namespace, ready to append to a failure.
    ///
    /// Never fails: a broken lookup here degrades to a note, so diagnostics cannot mask the failure
    /// they explain.
    ///
    /// Two sources, because neither covers the other. Unready pods are state and do not go stale;
    /// warning events cover what has no pod to point at. Events are filtered by age, or a namespace
    /// that converged normally reports its own startup warnings as the cause.
    ///
    /// `step_started` bounds that age as well: a step that fails within seconds has a last minute
    /// reaching back into the steps before it.
    async fn cluster_complaints(&self, namespace: &str, step_started: Instant) -> String {
        const MAX_EVENTS: usize = 10;

        /// Twelve default poll intervals. A complaint that has not recurred in this long is
        /// describing a moment the cluster has already moved on from; anything still genuinely
        /// broken is either still emitting or is sitting in the unready list above.
        const STILL_CURRENT: Duration = Duration::from_mins(1);

        /// An event's age compares jig's clock with the emitting node's, and `lastTimestamp` has
        /// whole seconds, so an event from the step's first moments can read as older than the step.
        const CLOCK_SLACK: Duration = Duration::from_secs(5);

        /// kube's read timeout is almost five minutes, and a failure explained by an API server
        /// that stopped answering would otherwise wait that long, twice, before it is reported.
        const READ_TIMEOUT: Duration = Duration::from_secs(10);

        let window = STILL_CURRENT.min(step_started.elapsed() + CLOCK_SLACK);

        let mut out = String::new();

        // Named here so their events can be left out below: a pod's current status says the same
        // thing more briefly and more accurately than its event history does.
        let mut covered: Vec<String> = Vec::new();
        let pods = match tokio::time::timeout(READ_TIMEOUT, self.diagnostics.pods(namespace)).await
        {
            Ok(Ok(pods)) => pods,
            Ok(Err(e)) => {
                let _ = write!(out, "\n\ncould not read pods: {e:#}");
                PodStates::default()
            }
            Err(_) => {
                let _ = write!(
                    out,
                    "\n\ncould not read pods: no answer within {}s",
                    READ_TIMEOUT.as_secs()
                );
                PodStates::default()
            }
        };
        if !pods.unready.is_empty() {
            let logs = self.exit_logs(namespace, &pods.unready).await;
            out.push_str("\n\npods that are not ready:");
            for pod in &pods.unready {
                let _ = write!(out, "\n  {pod}");
                if let Some(log) = logs.get(&(pod.pod.clone(), pod.container.clone())) {
                    out.push_str(log);
                }
                covered.push(format!("Pod/{}", pod.pod));
            }
        }

        let events =
            match tokio::time::timeout(READ_TIMEOUT, self.diagnostics.warning_events(namespace))
                .await
            {
                Ok(Ok(events)) => events,
                Ok(Err(e)) => {
                    let _ = write!(out, "\n\ncould not read cluster events: {e:#}");
                    return out;
                }
                Err(_) => {
                    let _ = write!(
                        out,
                        "\n\ncould not read cluster events: no answer within {}s",
                        READ_TIMEOUT.as_secs()
                    );
                    return out;
                }
            };

        // An event with no usable timestamp is treated as stale: it cannot be shown to be current,
        // and the alternative is letting undatable events back in as noise. An event about a pod
        // already listed above is dropped for a different reason — it is the same news twice, and
        // the shorter, current telling is already on screen.
        let current: Vec<_> = events
            .iter()
            .filter(|event| event.age.is_some_and(|age| age <= window))
            .filter(|event| !covered.contains(&event.object))
            // A pod whose last warning predates its turning Ready has recovered from what the
            // warning describes, which is how a (re)start's readiness probe failures read as the
            // cause of a later failure. Both times come from the pod's node, so clock skew cancels.
            // A failed pod list drops nothing.
            .filter(|event| {
                let ready_for = event
                    .object
                    .strip_prefix("Pod/")
                    .and_then(|pod| pods.ready_for.get(pod));
                !matches!((event.age, ready_for), (Some(age), Some(ready_for)) if age > *ready_for)
            })
            .collect();

        if !current.is_empty() {
            // Newest last from the reactor, and the newest are the ones worth keeping when trimming.
            let skipped = current.len().saturating_sub(MAX_EVENTS);
            out.push_str("\n\nwhat the cluster reported:");
            if skipped > 0 {
                let _ = write!(out, "\n  ... {skipped} earlier warning(s)");
            }
            for event in current.iter().skip(skipped) {
                let _ = write!(out, "\n  {event}");
            }
        }

        out
    }

    /// The end of the log that says why each stopped container among `pods` stopped, ready to go
    /// under its line, by pod and container.
    ///
    /// A crash-looping container usually says why it exits only in its own output. A log that
    /// cannot be read is left out without a note: the kubelet may have discarded it already.
    async fn exit_logs(
        &self,
        namespace: &str,
        pods: &[PodTrouble],
    ) -> HashMap<(String, String), String> {
        /// One API call each, so a namespace of crashing replicas does not turn the report into
        /// their logs.
        const MAX_CONTAINERS: usize = 3;
        const MAX_LINES: usize = 10;
        /// Enough to leave `MAX_LINES`, and to tell whether there were earlier lines, once a
        /// wrapper's shell trace is left out. Few enough to stay under the byte limit on a fetch,
        /// which cuts the newest lines rather than the oldest.
        const FETCH_LINES: usize = 3 * MAX_LINES;
        /// The log is proxied through the node's kubelet, and a node that is gone does not answer.
        const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

        let mut exited: Vec<(&PodTrouble, Instance)> = pods
            .iter()
            .filter_map(|pod| Some((pod, pod.exited?)))
            .collect();
        // A crash-looping container, whether in back-off or running again, goes before one that
        // exited once and is now down for another reason, such as an image pull.
        exited.sort_by_key(|(pod, instance)| {
            *instance == Instance::Previous
                && !matches!(pod.reason.as_str(), "CrashLoopBackOff" | "Running")
        });

        let mut logs = HashMap::new();
        for (trouble, instance) in exited.into_iter().take(MAX_CONTAINERS) {
            let fetch = self.diagnostics.log_tail(
                namespace,
                &trouble.pod,
                &trouble.container,
                instance,
                FETCH_LINES,
            );
            let Ok(Ok(log)) = tokio::time::timeout(FETCH_TIMEOUT, fetch).await else {
                continue;
            };
            let heading = match instance {
                Instance::Current => "log",
                Instance::Previous => "previous log",
            };
            if let Some(rendered) = log_tail(&log, heading, MAX_LINES) {
                logs.insert((trouble.pod.clone(), trouble.container.clone()), rendered);
            }
        }
        logs
    }

    /// Resolves once a pod in `namespace` has spent `MISSING_IMAGE_GRACE` failing to pull an image
    /// its registry says does not exist, with that pod's status. Never resolves otherwise.
    ///
    /// The grace runs from when this first sees the failure, and restarts whenever a look finds
    /// the container in any other state. A look that cannot read the pods leaves it running.
    async fn missing_image(&self, namespace: &str, interval: Duration) -> PodTrouble {
        // The runtime's clock rather than `std`'s, so a test can pause it through the grace.
        let mut since: HashMap<(String, String), tokio::time::Instant> = HashMap::new();
        loop {
            if let Ok(pods) = self.diagnostics.pods(namespace).await {
                let now = tokio::time::Instant::now();
                let missing: Vec<PodTrouble> = pods
                    .unready
                    .into_iter()
                    .filter(PodTrouble::image_does_not_exist)
                    .collect();
                since.retain(|(pod, container), _| {
                    missing
                        .iter()
                        .any(|m| &m.pod == pod && &m.container == container)
                });
                for trouble in missing {
                    let key = (trouble.pod.clone(), trouble.container.clone());
                    let first_seen = *since.entry(key).or_insert(now);
                    if now - first_seen >= MISSING_IMAGE_GRACE {
                        return trouble;
                    }
                }
            }
            tokio::time::sleep(interval).await;
        }
    }

    /// The Jobs in `namespace` that have already failed, for telling them apart from one that
    /// fails later. `None` when the Jobs cannot be read, which leaves the step to its deadline.
    async fn failed_jobs_now(&self, namespace: &str) -> Option<HashSet<FailedJobKey>> {
        let jobs = self
            .diagnostics
            .list(namespace, "batch/v1", "Job", None)
            .await
            .ok()?;
        Some(failed_jobs(&jobs).iter().map(FailedJob::key).collect())
    }

    /// The first Job in `namespace` that has failed and is not in `known`. A look that cannot read
    /// the Jobs finds none.
    async fn newly_failed_job(
        &self,
        namespace: &str,
        known: &HashSet<FailedJobKey>,
    ) -> Option<FailedJob> {
        let jobs = self
            .diagnostics
            .list(namespace, "batch/v1", "Job", None)
            .await
            .ok()?;
        failed_jobs(&jobs)
            .into_iter()
            .find(|job| !known.contains(&job.key()))
    }

    /// Resolves once a Job in `namespace` fails that is not in `known`, with that Job. Never
    /// resolves otherwise, nor when `known` is `None`.
    async fn job_gave_up(
        &self,
        namespace: &str,
        known: Option<&HashSet<FailedJobKey>>,
        interval: Duration,
    ) -> FailedJob {
        let Some(known) = known else {
            return std::future::pending().await;
        };
        loop {
            if let Some(job) = self.newly_failed_job(namespace, known).await {
                return job;
            }
            tokio::time::sleep(interval).await;
        }
    }

    /// `values` are what the steps read as `vars.<name>`. Each `bind:` adds to them for the steps
    /// after it.
    async fn execute_task(
        &self,
        task_id: &str,
        steps: &[Step],
        timeout: Duration,
        mut values: HashMap<String, String>,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        // Computed once for the whole task, not per assertion document: a clock restarted per
        // document would let a task with N documents legally run for timeout × N.
        let task_deadline = Instant::now() + timeout;
        let mut renderer = (!values.is_empty()).then(|| ctx.renderer.with_vars(&values));

        for (index, step) in steps.iter().enumerate() {
            let step_ctx = RunContext {
                renderer: renderer.as_ref().unwrap_or(ctx.renderer),
                ..*ctx
            };
            let ctx = &step_ctx;
            let deadline = step_deadline(task_deadline, step.timeout());
            // Rendered, or the label shows `{{ namespace }}` to the one person who already knows
            // what it says and none of the information they wanted.
            let label = ctx
                .renderer
                .render_string(&step.label())
                .unwrap_or_else(|_| step.label());
            // A command started now is not in the process groups the signal handler terminated,
            // so it would run to its deadline and hold up teardown and the exit.
            if crate::interrupt::is_interrupted() {
                return Err(Interrupted(format!("interrupted before {label}")).into());
            }
            let _ = ctx.event_tx.send(Event::StepStarted {
                task_id: task_id.to_string(),
                index,
                label,
            });
            let result = self.execute_step(task_id, step, index, deadline, ctx).await;
            let outcome = match &result {
                Ok(()) => StepOutcome::Passed,
                Err(e) if e.is::<Interrupted>() => StepOutcome::Cancelled,
                Err(_) => StepOutcome::Failed,
            };
            let _ = ctx.event_tx.send(Event::StepFinished {
                task_id: task_id.to_string(),
                index,
                outcome,
            });
            result?;

            let bound = ctx.bound.lock().expect("the lock must not be poisoned");
            let mut added = false;
            for bind in step.binds().iter().filter(|bind| !bind.secret) {
                if let Some(value) = bound.get(&bind.name) {
                    values.insert(bind.name.clone(), value.value.clone());
                    added = true;
                }
            }
            drop(bound);
            // An `operators:` step changes `{{ operators.version }}` for the steps after it.
            let version = matches!(step, Step::Operators(_))
                .then(|| lock_operators(ctx).version.clone())
                .flatten();
            if added || version.is_some() {
                let mut next = ctx.renderer.with_vars(&values);
                if let Some(version) = version {
                    next = next.with_operators(&version);
                }
                renderer = Some(next);
            }
        }
        Ok(())
    }

    /// Runs `step`, as the ServiceAccount its `as:` names when it has one: every request the step
    /// makes goes through a reactor holding that ServiceAccount's token, and every command it runs
    /// gets a kubeconfig holding it.
    async fn execute_step(
        &self,
        task_id: &str,
        step: &Step,
        index: usize,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let Some(account) = step.service_account() else {
            return self
                .dispatch_step(task_id, step, index, deadline, ctx)
                .await;
        };
        // A read the API server forbids would let an `absent` assertion pass.
        if let Step::Manifests(manifests) = step {
            let file = read_manifest_file(ctx.case_dir, &manifests.path, ctx.renderer)?;
            if let Some(ManifestDocument::Assert(spec)) = file
                .documents
                .iter()
                .find(|document| matches!(document, ManifestDocument::Assert(_)))
            {
                anyhow::bail!(
                    "'as' does not go on a file with an assertion, and {} asserts {}/{}: a read \
                     this identity may not make would look like an object that is not there. \
                     Claim a refused read with a 'check' with 'as' and 'rejected: forbidden'",
                    manifests.path,
                    spec.kind,
                    spec.subject()
                );
            }
        }
        // As `Scenario::extra_namespaces` names them, and parsing refused an undeclared one.
        let namespace = match &account.namespace {
            Some(name) => format!("{}-{name}", ctx.namespace),
            None => ctx.namespace.to_string(),
        };
        let lifetime = TOKEN_LIFETIME
            .max(deadline.saturating_duration_since(Instant::now()) + Duration::from_mins(1));
        let identity = crate::poll::with_deadline(
            deadline,
            &format!("requesting a token for {account}"),
            self.reactor
                .as_service_account(&namespace, &account.name, lifetime),
        )
        .await?;
        // Before anything the step does can print it.
        ctx.event_tx
            .add_secret(&format!("token of {account}"), &identity.token);
        // An expired token is answered 401, which no `rejected: forbidden` matches, but which
        // would otherwise fail the step without saying why.
        let needed = deadline.saturating_duration_since(Instant::now());
        if identity.valid_for < needed {
            anyhow::bail!(
                "the API server issued a token for {account} valid for {}s, shorter than the {}s \
                 left before the step's deadline; its --service-account-max-token-expiration is \
                 below what this step needs, so shorten the task's timeout",
                identity.valid_for.as_secs(),
                needed.as_secs()
            );
        }
        let _ = ctx.event_tx.send(Event::ActingAs {
            task_id: task_id.to_string(),
            index,
            account: account.to_string(),
            namespace,
        });
        let runner = Self {
            reactor: identity.reactor,
            diagnostics: self.diagnostics.clone(),
        };
        runner
            .dispatch_step(task_id, step, index, deadline, ctx)
            .await
    }

    async fn dispatch_step(
        &self,
        task_id: &str,
        step: &Step,
        index: usize,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        match step {
            Step::Manifests(step) => match &step.rejected {
                Some(refusal) => {
                    self.execute_rejected_manifest(task_id, &step.path, refusal, deadline, ctx)
                        .await
                }
                None => {
                    self.execute_manifests_step(
                        task_id,
                        &step.path,
                        index,
                        deadline,
                        step.remains,
                        ctx,
                    )
                    .await
                }
            },
            Step::Run(step) => {
                self.execute_run_step(
                    task_id,
                    &step.command,
                    step.rejected.as_ref(),
                    &step.bind,
                    deadline,
                    ctx,
                )
                .await
            }
            Step::Check(step) => self.execute_check_step(task_id, step, deadline, ctx).await,
            Step::Helm(step) => self.execute_helm_step(task_id, step, deadline, ctx).await,
            Step::Patch(step) => self.execute_patch_step(task_id, step, deadline, ctx).await,
            Step::Delete(step) => {
                self.execute_delete_step(task_id, step, index, deadline, ctx)
                    .await
            }
            Step::Operators(step) => {
                self.execute_operators_step(task_id, step, deadline, ctx)
                    .await
            }
            Step::Operator(step) => {
                self.execute_operator_step(task_id, step, deadline, ctx)
                    .await
            }
        }
    }

    async fn execute_operator_step(
        &self,
        task_id: &str,
        step: &crate::config::OperatorStep,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let reactor = self.reactor.as_ref();
        match step.action {
            crate::config::OperatorAction::Stop => {
                let (namespace, deployment) =
                    crate::operator_stop::resolve(reactor, &step.operator).await?;
                ctx.stopped
                    .lock()
                    .expect("the lock must not be poisoned")
                    .push(StoppedOperator {
                        operator: step.operator.clone(),
                        namespace: namespace.clone(),
                        deployment: deployment.clone(),
                    });
                let replicas =
                    crate::operator_stop::stop(reactor, &namespace, &deployment, &ctx.opts.run_id)
                        .await?;
                crate::operator_stop::wait_until_gone(
                    reactor,
                    &namespace,
                    &deployment,
                    deadline,
                    ctx.opts.poll_interval,
                    waiting(task_id, ctx),
                )
                .await?;
                let _ = ctx.event_tx.send(Event::OperatorStopped {
                    task_id: task_id.to_string(),
                    operator: step.operator.clone(),
                    namespace,
                    deployment,
                    replicas,
                });
                Ok(())
            }
            crate::config::OperatorAction::Start => {
                let operator = {
                    let mut stopped = ctx.stopped.lock().expect("the lock must not be poisoned");
                    // The scenario does not parse with a start that no earlier step of the task
                    // stopped.
                    let Some(position) = stopped
                        .iter()
                        .position(|stopped| stopped.operator == step.operator)
                    else {
                        anyhow::bail!("{} was not stopped by this task", step.operator);
                    };
                    stopped.remove(position)
                };
                let started = self
                    .start_operator(task_id, &operator, None, deadline, ctx)
                    .await;
                if started.is_err() {
                    // Left for the end of the task to try again.
                    ctx.stopped
                        .lock()
                        .expect("the lock must not be poisoned")
                        .push(operator);
                }
                started
            }
        }
    }

    /// Starts one operator a step stopped, and waits until it is available unless interrupted.
    /// Fails when its Deployment no longer carries this run's stop marker and the start is a step's,
    /// since something else started it in between.
    async fn start_operator(
        &self,
        task_id: &str,
        operator: &StoppedOperator,
        restored_after: Option<&str>,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let reactor = self.reactor.as_ref();
        let StoppedOperator {
            operator: name,
            namespace,
            deployment,
        } = operator;
        let Some(started) =
            crate::operator_stop::start(reactor, namespace, deployment, &ctx.opts.run_id).await?
        else {
            if restored_after.is_some() {
                // The stop's patch never applied, or something else started it already.
                return Ok(());
            }
            anyhow::bail!(
                "Deployment {namespace}/{deployment} of {name} no longer carries this run's \
                 {} label, so something else started it while the task had it stopped",
                crate::operator_stop::STOPPED_BY_KEY
            );
        };
        let mut waited = false;
        if !crate::interrupt::is_interrupted() {
            let wait = crate::operator_stop::wait_until_available(
                reactor,
                namespace,
                deployment,
                started.changed.unwrap_or(started.replicas),
                deadline,
                ctx.opts.poll_interval,
                waiting(task_id, ctx),
            )
            .await;
            match wait {
                Ok(()) => waited = true,
                // The patch is sent, and the signal handler's exit would not wait for the rollout.
                Err(e) if e.is::<Interrupted>() && restored_after.is_some() => {}
                Err(e) => return Err(e),
            }
        }
        let _ = ctx.event_tx.send(Event::OperatorStarted {
            task_id: task_id.to_string(),
            operator: name.clone(),
            namespace: namespace.clone(),
            deployment: deployment.clone(),
            replicas: started.replicas,
            restored_after: restored_after.map(str::to_string),
            changed: started.changed,
            waited,
        });
        Ok(())
    }

    /// Put a program into its pod, marked executable, and return the line that runs it there with
    /// its stdin. A shell command is its own line.
    ///
    /// Copied on every call rather than cached: `cluster-operation` invokes the same program before
    /// and after a restart, and the pod in between was destroyed and recreated.
    async fn prepare_command(
        &self,
        command: &ResolvedCommand,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<(String, Stdin)> {
        let Some(InPod {
            name: program,
            pod,
            copy,
            probe,
            watched,
        }) = &command.program
        else {
            return Ok((command.shown.clone(), Stdin::Closed));
        };

        let output = self
            .reactor
            .run_command(copy, ctx.case_dir, Stdin::Closed, Some(deadline))
            .await
            .with_context(|| format!("could not copy {program} into {pod}"))?;
        if output.exit_code != 0 {
            if crate::interrupt::is_interrupted() {
                return Err(
                    Interrupted(format!("interrupted while copying {program} into {pod}")).into(),
                );
            }
            anyhow::bail!(
                "could not copy {program} into {pod}: {}",
                output.stderr.trim()
            );
        }

        let probed = self
            .reactor
            .run_command(probe, ctx.case_dir, Stdin::Closed, Some(deadline))
            .await
            .with_context(|| format!("could not start {program} in {pod}"))?;
        // Only the runtime's own words for a missing `sh` mean there is none. Any other failure,
        // such as an evicted pod, is no reason to run the program without the wrapper.
        if probed.exit_code == 0 {
            Ok((watched.clone(), Stdin::HeldOpen))
        } else if probed.stderr.contains("\"sh\": executable file not found") {
            Ok((command.shown.clone(), Stdin::Closed))
        } else {
            if crate::interrupt::is_interrupted() {
                return Err(
                    Interrupted(format!("interrupted while starting {program} in {pod}")).into(),
                );
            }
            anyhow::bail!(
                "could not start {program} in {pod}: {}",
                probed.stderr.trim()
            );
        }
    }

    /// Read a task's `vars:` out of the live cluster.
    ///
    /// Polled, not read once: `needs:` does not always guarantee the resource exists yet.
    async fn resolve_vars(
        &self,
        task_id: &str,
        vars: &HashMap<String, crate::config::VarBinding>,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<HashMap<String, String>> {
        let mut resolved = HashMap::new();
        // Sorted so a run is reproducible and the events come out in a stable order; a HashMap
        // would otherwise reorder them between runs for no reason.
        let mut names: Vec<&String> = vars.keys().collect();
        names.sort();

        for name in names {
            let binding = &vars[name]
                .rendered(ctx.renderer)
                .with_context(|| format!("var '{name}' could not be rendered"))?;
            let value = poll_until(deadline, ctx.opts.poll_interval, || async {
                let object = self
                    .reactor
                    .get(
                        ctx.namespace,
                        &binding.api_version,
                        &binding.kind,
                        &binding.name,
                    )
                    .await?;
                crate::assertion::read_field(&object, &binding.field)
                    .map(format_scalar)
                    .map_err(|e| anyhow::anyhow!("{}/{}: {e}", binding.kind, binding.name))
            })
            .await
            .map_err(|e| {
                if crate::interrupt::is_interrupted() {
                    interrupted_waiting(&format!("var '{name}'"), Some(&format!("{e:#}")))
                } else {
                    e.context(format!("var '{name}' never became readable"))
                }
            })?;

            let _ = ctx.event_tx.send(Event::VarBound {
                task_id: task_id.to_string(),
                name: name.clone(),
                value: value.clone(),
            });
            resolved.insert(name.clone(), value);
        }
        Ok(resolved)
    }

    /// A kind the cluster does not serve yet has no scope to check against, which is not an error
    /// here: the assertion reports it while polling.
    async fn check_assertion_namespace(
        &self,
        spec: &crate::manifest::AssertionSpec,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let scope = self
            .reactor
            .scope_of(&spec.api_version, &spec.kind)
            .await
            .ok();
        let namespaces: Vec<&str> = ctx.namespaces.iter().map(String::as_str).collect();
        spec.check_namespace(&namespaces, scope)
    }

    /// One evaluation of one assertion. Shared by the poll-until-it-matches phase and the
    /// `remains:` hold, so the two can never disagree about what "matching" means.
    async fn check_assertion(
        &self,
        spec: &crate::manifest::AssertionSpec,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        // `check_assertion_namespace` has refused any other.
        let namespace = spec.namespace.as_deref().unwrap_or(ctx.namespace);
        match &spec.claim {
            Claim::Match { name } => {
                // No extra context: the reactor's message already names the resource, and doubling
                // it up is noise in the failure report.
                let actual = self
                    .reactor
                    .get(namespace, &spec.api_version, &spec.kind, name)
                    .await?;
                // Which lists are identified by a key rather than by position. An unreadable schema
                // is not a failure: no keys means every list is compared by position.
                let keys = self
                    .reactor
                    .list_keys(&spec.api_version, &spec.kind)
                    .await
                    .unwrap_or_default();
                match match_fields_with_keys(&spec.expected_fields, &actual, &keys)
                    .map_err(|diff| redact_diff(diff, ctx.event_tx))
                {
                    Ok(()) => Ok(()),
                    // Typed rather than a formatted string, because the caller needs the two
                    // registers separately: the diff goes under the failure, the summary goes in
                    // the one-line-per-task list above it.
                    Err(field_diff) => Err(anyhow::Error::new(AssertionFailure {
                        summary: summarise_diff(&spec.kind, name, &field_diff),
                        diff: render_diff(&spec.kind, name, &field_diff),
                    })),
                }
            }
            // Deletion is not instant, so this polls like any other assertion.
            Claim::Absent { name } => {
                let exists = self
                    .reactor
                    .resource_exists(namespace, &spec.api_version, &spec.kind, name)
                    .await?;
                if exists {
                    anyhow::bail!("{}/{name} still exists", spec.kind)
                }
                Ok(())
            }
            Claim::All { count, .. } => {
                let selector = spec.label_selector();
                let objects = self
                    .reactor
                    .list(
                        namespace,
                        &spec.api_version,
                        &spec.kind,
                        selector.as_deref(),
                    )
                    .await?;
                let keys = self
                    .reactor
                    .list_keys(&spec.api_version, &spec.kind)
                    .await
                    .unwrap_or_default();
                let mut failing: Vec<(String, FieldDiff)> = objects
                    .iter()
                    .filter_map(|object| {
                        let diff =
                            match_fields_with_keys(&spec.expected_fields, object, &keys).err()?;
                        Some((object_name(object), redact_diff(diff, ctx.event_tx)))
                    })
                    .collect();
                let enough = match count {
                    Some(count) => objects.len() == *count,
                    None => !objects.is_empty(),
                };
                if enough && failing.is_empty() {
                    return Ok(());
                }
                failing.sort_by(|a, b| a.0.cmp(&b.0));
                let mut selected: Vec<String> = objects.iter().map(listed_name).collect();
                selected.sort();
                let subject = spec.subject();
                Err(anyhow::Error::new(AssertionFailure {
                    summary: summarise_every(
                        &spec.kind,
                        &subject,
                        selector.as_deref(),
                        *count,
                        &selected,
                        &failing,
                    ),
                    diff: render_every_diff(
                        &spec.kind,
                        &subject,
                        selector.as_deref(),
                        *count,
                        &selected,
                        &failing,
                    ),
                }))
            }
        }
    }

    /// Returns whether the run owns `object`, which is false only for a cluster-scoped object under
    /// `cluster_scoped.allow`: teardown must not delete what other combinations share.
    ///
    /// An owned cluster-scoped object gets an ownerReference to the run's namespace, so deleting
    /// the namespace collects it, including the manual deletion after a kept namespace.
    /// Fails when the object's kind cannot be resolved against the cluster.
    async fn claim_ownership(
        &self,
        object: &mut yaml_serde::Value,
        ctx: &RunContext<'_>,
    ) -> Result<bool> {
        let Ok(id) = crate::manifest::object_id(object, "resource") else {
            // A missing field is the apply's error to report, with the message it already has.
            return Ok(true);
        };
        let (api_version, kind, name) = (
            id.api_version.to_string(),
            id.kind.to_string(),
            id.name.to_string(),
        );

        if self.reactor.scope_of(&api_version, &kind).await? != ResourceScope::Cluster {
            return Ok(true);
        }

        if ctx
            .cluster_scoped_allow
            .iter()
            .any(|entry| entry.matches(&api_version, &kind, &name))
        {
            return Ok(false);
        }

        append_owner_reference(object, ctx.namespace, ctx.namespace_uid);
        Ok(true)
    }

    /// Waits for the cluster to serve `object`'s kind: until `deadline` when the run expects the
    /// kind to appear, because a CRD applied earlier in the scenario serves it or it is under
    /// `unserved_kinds.allow`, and for at most [`UNEXPECTED_KIND_WAIT`] otherwise.
    ///
    /// Returns at once when discovery cannot answer, leaving the apply to report that error.
    async fn wait_until_served(
        &self,
        task_id: &str,
        object: &yaml_serde::Value,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        // A CRD is usually Established within a second, so the assertion interval would add
        // seconds to every task that installs one.
        const INTERVAL: Duration = Duration::from_millis(500);
        let (Some(api_version), Some(kind)) = (
            object.get("apiVersion").and_then(yaml_serde::Value::as_str),
            object.get("kind").and_then(yaml_serde::Value::as_str),
        ) else {
            return Ok(());
        };
        let expected = ctx
            .installed_kinds
            .lock()
            .expect("the lock must not be poisoned")
            .iter()
            .any(|(v, k)| v == api_version && k == kind)
            || ctx
                .unserved_allow
                .iter()
                .any(|entry| entry.matches(api_version, kind));
        let start = Instant::now();
        let deadline = if expected {
            deadline
        } else {
            deadline.min(start + UNEXPECTED_KIND_WAIT)
        };
        if !matches!(self.reactor.serves(api_version, kind).await, Ok(false)) {
            return Ok(());
        }
        let _ = ctx.event_tx.send(Event::KindWaiting {
            task_id: task_id.to_string(),
            api_version: api_version.to_string(),
            kind: kind.to_string(),
            limit: deadline.saturating_duration_since(start),
        });
        // `false` is discovery failing mid-wait, which the apply reports.
        let served = poll_until(deadline, ctx.opts.poll_interval.min(INTERVAL), || async {
            match self.reactor.serves(api_version, kind).await {
                Ok(false) => anyhow::bail!(
                    "the cluster does not serve {kind} ({api_version}), still after {:.1?}",
                    start.elapsed()
                ),
                Ok(true) => Ok(true),
                Err(_) => Ok(false),
            }
        })
        .await
        .map_err(|e| {
            if crate::interrupt::is_interrupted() {
                interrupted_waiting(&format!("the cluster to serve {kind}"), None)
            } else {
                e
            }
        })?;
        if !served {
            return Ok(());
        }
        let _ = ctx.event_tx.send(Event::KindServed {
            task_id: task_id.to_string(),
            api_version: api_version.to_string(),
            kind: kind.to_string(),
            elapsed: start.elapsed(),
        });
        Ok(())
    }

    async fn execute_manifests_step(
        &self,
        task_id: &str,
        path: &str,
        step_index: usize,
        deadline: Instant,
        remains: Option<Duration>,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let started = Instant::now();
        // The assertions this file has already proven, in declaration order, for the hold below.
        let mut held: Vec<&crate::manifest::AssertionSpec> = Vec::new();
        // Every assertion that did not match, so one run reports every mistake in the file rather
        // than the first one.
        let mut failures: Vec<String> = Vec::new();
        let mut stopped_early: Option<String> = None;
        let file_path = ctx.case_dir.join(path);
        let mut docs = read_manifest_file(ctx.case_dir, path, ctx.renderer)?.documents;
        if docs.is_empty() {
            anyhow::bail!("{}", no_documents(path));
        }

        // After parsing, so a fixture's quoting and indentation cannot change the document's shape.
        for doc in &mut docs {
            match doc {
                ManifestDocument::Apply(value) => {
                    crate::manifest::resolve_from_file(value, ctx.case_dir)
                        .with_context(|| format!("in {}", file_path.display()))?;
                }
                ManifestDocument::Assert(spec) => {
                    self.check_assertion_namespace(spec, ctx)
                        .await
                        .with_context(|| format!("in {}", file_path.display()))?;
                }
            }
        }
        // Known only now, which is why it is a second event: the step row says `3/17` instead of
        // reading "running" for however long seventeen assertions take.
        let assertions = docs
            .iter()
            .filter(|doc| matches!(doc, ManifestDocument::Assert(_)))
            .count();
        if assertions > 0 {
            let _ = ctx.event_tx.send(Event::StepItems {
                task_id: task_id.to_string(),
                index: step_index,
                total: assertions,
            });
        }
        // Before the file applies, so a Job it creates and that fails at once still counts.
        let failed_before = if assertions > 0 && ctx.opts.assertions_enabled {
            self.failed_jobs_now(ctx.namespace).await
        } else {
            None
        };

        let _ = ctx.event_tx.send(Event::ManifestApplying {
            task_id: task_id.to_string(),
            path: path.to_string(),
        });

        let mut assertion_deadline = deadline;
        for doc in &docs {
            match doc {
                ManifestDocument::Apply(value) => {
                    self.apply_document(task_id, path, value, deadline, ctx)
                        .await?;
                }
                ManifestDocument::Assert(spec) if ctx.opts.assertions_enabled => {
                    // Again, because a kind this file installs had no scope before it was applied.
                    self.check_assertion_namespace(spec, ctx)
                        .await
                        .with_context(|| format!("in {}", file_path.display()))?;
                    match self
                        .poll_assertion(
                            task_id,
                            spec,
                            assertion_deadline,
                            failures.is_empty(),
                            started,
                            // Once stopped, the rest of the file is looked at once each, and a
                            // Job's failure is already the step's verdict.
                            failed_before.as_ref().filter(|_| stopped_early.is_none()),
                            ctx,
                        )
                        .await
                    {
                        PollOutcome::Matched => held.push(spec),
                        // The rest of the file is not polled, since nobody let its waits run to
                        // their deadline. A failure already reported stays the step's verdict.
                        PollOutcome::Interrupted(e) => {
                            if failures.is_empty() {
                                return Err(e);
                            }
                            break;
                        }
                        // Deliberately no bail, so one run reports every wrong assertion in the
                        // file. The deadline has usually gone by now, which is fine: `poll_until`
                        // still attempts once, and anything the cluster already satisfies matches
                        // on it.
                        PollOutcome::Failed(summary) => failures.push(summary),
                        // The pod stays broken or the Job stays failed, so the rest of the file
                        // gets one look each rather than another grace period each.
                        PollOutcome::StoppedEarly { stopped, summary } => {
                            failures.push(summary);
                            stopped_early.get_or_insert(stopped);
                            assertion_deadline = Instant::now();
                        }
                    }
                }
                ManifestDocument::Assert(_) => {
                    // --no-assertions: the manifests still apply.
                }
            }
        }

        if !failures.is_empty() {
            return Err(never_matched(path, &failures, stopped_early.as_deref()));
        }

        // Every assertion in the file is now true. If the step asked for it, keep all of them under
        // observation together — one window covering the file, not one window each.
        if let Some(window) = remains.filter(|_| !held.is_empty()) {
            self.hold_assertions(task_id, path, &held, window, deadline, started, ctx)
                .await?;
        }

        let _ = ctx.event_tx.send(Event::ManifestApplied {
            task_id: task_id.to_string(),
            path: path.to_string(),
        });

        Ok(())
    }

    /// Applies a file's one document, which the API server has to refuse with `refusal`.
    ///
    /// An accepted object exists now, so `apply_document` has put it where teardown finds it.
    async fn execute_rejected_manifest(
        &self,
        task_id: &str,
        path: &str,
        refusal: &Refusal,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let docs = read_manifest_file(ctx.case_dir, path, ctx.renderer)?.documents;
        let mut document = rejected_document(path, &docs)
            .map_err(|e| anyhow::anyhow!(e))?
            .clone();
        crate::manifest::resolve_from_file(&mut document, ctx.case_dir)
            .with_context(|| format!("in {}", ctx.case_dir.join(path).display()))?;
        let object = crate::config::patch_target(&document);

        let _ = ctx.event_tx.send(Event::RejectionExpected {
            task_id: task_id.to_string(),
            request: format!("apply {path}"),
            expected: refusal.clone(),
        });
        let answer = crate::poll::with_deadline(
            deadline,
            &format!("applying {path}"),
            self.apply_document(task_id, path, &document, deadline, ctx),
        )
        .await;
        rejection_verdict(task_id, &object, refusal, answer, ctx)
    }

    /// Stamps one document and applies it, once the cluster serves its kind.
    async fn apply_document(
        &self,
        task_id: &str,
        path: &str,
        value: &yaml_serde::Value,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        // Stamped rather than applied as declared, so an object can be traced back to the run,
        // combination and task that made it. Declared labels win, and assertions strip jig's own
        // before matching.
        let mut stamped = value.clone();
        ctx.stamp.apply_to(&mut stamped, task_id, path);
        self.wait_until_served(task_id, &stamped, deadline, ctx)
            .await?;
        let owned = self.claim_ownership(&mut stamped, ctx).await?;
        let namespace = match declared_namespace(&stamped, ctx) {
            Ok(namespace) => namespace,
            // The API server discards the namespace of a cluster-scoped object, which preflight
            // warns about.
            Err(e) => match crate::manifest::object_id(&stamped, "resource") {
                Ok(id)
                    if self.reactor.scope_of(id.api_version, id.kind).await?
                        == ResourceScope::Cluster =>
                {
                    ctx.namespace
                }
                _ => return Err(e.context(format!("in {path}"))),
            },
        };
        self.reactor.apply(namespace, &stamped).await?;
        if owned {
            ctx.applied.record(namespace, &stamped);
        }
        ctx.installed_kinds
            .lock()
            .expect("the lock must not be poisoned")
            .extend(crate::preflight::crd_kinds(&stamped));
        Ok(())
    }

    /// Polls one assertion to the deadline and reports how it went. `first_failure` is true when
    /// no earlier assertion in the file has failed, so a failure here is the first one and gets the
    /// cluster's complaints under it. A failed Job that is not in `failed_before`, or that
    /// the assertion names, ends the wait.
    #[expect(
        clippy::too_many_arguments,
        reason = "the assertion and the step it belongs to, all from the same manifests step"
    )]
    async fn poll_assertion(
        &self,
        task_id: &str,
        spec: &crate::manifest::AssertionSpec,
        deadline: Instant,
        first_failure: bool,
        step_started: Instant,
        failed_before: Option<&HashSet<FailedJobKey>>,
        ctx: &RunContext<'_>,
    ) -> PollOutcome {
        let _ = ctx.event_tx.send(Event::AssertionPolling {
            task_id: task_id.to_string(),
            kind: spec.kind.clone(),
            name: spec.subject(),
        });

        let start = Instant::now();

        // Reported while polling rather than only at the end. The diff is computed on every
        // attempt anyway, and a ten-minute wait that says what is wrong at second five is the
        // difference between watching and guessing.
        let mut last_reported: Option<String> = None;
        let polled = poll_until_reporting(
            deadline,
            ctx.opts.poll_interval,
            || self.check_assertion(spec, ctx),
            |error| {
                let Some(failure) = error.downcast_ref::<AssertionFailure>() else {
                    return;
                };
                if last_reported.as_deref() == Some(failure.summary.as_str()) {
                    return;
                }
                last_reported = Some(failure.summary.clone());
                let _ = ctx.event_tx.send(Event::AssertionRetrying {
                    task_id: task_id.to_string(),
                    detail: failure.summary.clone(),
                });
            },
        );
        // The Job this assertion waits for cannot recover from a failure that predates the step, so
        // that one ends the wait too. Any other Job failed before keeps not counting.
        let failed_before: Option<HashSet<FailedJobKey>> = failed_before.map(|known| {
            known
                .iter()
                .filter(|(name, _)| asserted_job(spec, ctx.namespace) != Some(name.as_str()))
                .cloned()
                .collect()
        });
        // Any other pod trouble keeps the wait going: a crash loop, a refused credential or an
        // unreachable registry can each clear before the deadline.
        let mut stopped_early = None;
        let outcome = tokio::select! {
            outcome = polled => outcome,
            trouble = self.missing_image(ctx.namespace, ctx.opts.poll_interval) => {
                let remaining =
                    crate::live::format_duration(deadline.saturating_duration_since(Instant::now()));
                let grace = crate::live::format_duration(MISSING_IMAGE_GRACE);
                stopped_early = Some(format!(
                    "stopped {remaining} before the deadline: Pod/{} ({}) has failed for {grace} \
                     to pull an image its registry does not have",
                    trouble.pod, trouble.container,
                ));
                // Once more, so the failure carries a diff as fresh as the deadline's would.
                self.check_assertion(spec, ctx).await
            }
            job = self.job_gave_up(ctx.namespace, failed_before.as_ref(), ctx.opts.poll_interval) => {
                let remaining =
                    crate::live::format_duration(deadline.saturating_duration_since(Instant::now()));
                stopped_early = Some(format!("stopped {remaining} before the deadline: {job}"));
                // Once more, so an assertion that the failed Job satisfies still matches.
                self.check_assertion(spec, ctx).await
            }
        };

        match outcome {
            Ok(()) => {
                let _ = ctx.event_tx.send(Event::AssertionMatched {
                    task_id: task_id.to_string(),
                    kind: spec.kind.clone(),
                    name: spec.subject(),
                    elapsed: start.elapsed(),
                });
                PollOutcome::Matched
            }
            Err(_) if crate::interrupt::is_interrupted() => {
                PollOutcome::Interrupted(interrupted_waiting(
                    &format!("{}/{}", spec.kind, spec.subject()),
                    last_reported.as_deref(),
                ))
            }
            Err(e) => {
                // What the cluster is complaining about is a property of the namespace, not of one
                // assertion, so it is fetched for the first failure and not repeated underneath
                // every one after it.
                let complaints = if first_failure {
                    self.cluster_complaints(ctx.namespace, step_started).await
                } else {
                    String::new()
                };
                // An `Absent` assertion and a failure reaching the cluster produce ordinary errors,
                // which have nothing structured to summarise — their message is already the whole
                // story.
                let failure = e.downcast_ref::<AssertionFailure>();
                let diff = match failure {
                    Some(failure) => failure.diff.clone(),
                    None => format!("{e:#}"),
                };
                let summary = match failure {
                    Some(failure) => failure.summary.clone(),
                    None => format!("{e:#}"),
                };
                let mut diff = format!("{diff}{complaints}");
                if let Some(stopped) = &stopped_early {
                    diff = format!("{stopped}\n\n{diff}");
                }

                let _ = ctx.event_tx.send(Event::AssertionFailed {
                    task_id: task_id.to_string(),
                    kind: spec.kind.clone(),
                    name: spec.subject(),
                    diff,
                });
                match stopped_early {
                    Some(stopped) => PollOutcome::StoppedEarly { stopped, summary },
                    None => PollOutcome::Failed(summary),
                }
            }
        }
    }

    /// Keeps every assertion in `held` under observation for `window`, as one claim about the
    /// file. Fails naming the first assertion that gave way.
    #[expect(
        clippy::too_many_arguments,
        reason = "the hold and the step it belongs to, all from the same manifests step"
    )]
    async fn hold_assertions(
        &self,
        task_id: &str,
        path: &str,
        held: &[&crate::manifest::AssertionSpec],
        window: Duration,
        deadline: Instant,
        step_started: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let what = format!("{} assertion(s) in {path}", held.len());
        let _ = ctx.event_tx.send(Event::Holding {
            task_id: task_id.to_string(),
            what: what.clone(),
            window,
        });

        // Which assertion gave way, so the failure can name it the way any other assertion failure
        // does rather than pointing at the file.
        let broke: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);
        let outcome = hold_for(window, deadline, ctx.opts.poll_interval, &what, || async {
            for spec in held {
                if let Err(e) = self.check_assertion(spec, ctx).await {
                    *broke.lock().expect("the lock must not be poisoned") =
                        Some((spec.kind.clone(), spec.subject()));
                    return Err(e);
                }
            }
            Ok(())
        })
        .await;

        match outcome {
            Ok(()) => {
                let _ = ctx.event_tx.send(Event::Held {
                    task_id: task_id.to_string(),
                    what,
                    window,
                });
                Ok(())
            }
            Err(_) if crate::interrupt::is_interrupted() => {
                Err(Interrupted(format!("interrupted while holding {what}")).into())
            }
            Err(e) => {
                let (kind, name) = broke
                    .lock()
                    .expect("the lock must not be poisoned")
                    .clone()
                    .unwrap_or_else(|| ("remains".to_string(), path.to_string()));
                let _ = ctx.event_tx.send(Event::AssertionFailed {
                    task_id: task_id.to_string(),
                    kind: kind.clone(),
                    name: name.clone(),
                    diff: format!(
                        "{e:#}{}",
                        self.cluster_complaints(ctx.namespace, step_started).await
                    ),
                });
                // `{e}` rather than `{e:#}`: the top of the chain says which of the two happened —
                // the claim gave way, or the task ran out of deadline before the window could prove
                // anything — and the diff underneath it is already on the event above, so the
                // whole chain would print it twice.
                anyhow::bail!("{kind}/{name}: {e}");
            }
        }
    }

    /// Send a partial object to the cluster as a merge patch.
    ///
    /// Nothing goes into `AppliedLog`: a patch creates no object, and the thing it changed is
    /// either jig's to delete already or was never jig's to begin with.
    async fn execute_patch_step(
        &self,
        task_id: &str,
        step: &crate::config::PatchStep,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        // Round-tripped through YAML to template it. The scenario file was parsed before anything
        // was rendered, so the body still holds `{{ namespace }}` as a literal — the same order a
        // manifest goes through, in the same direction.
        let raw = yaml_serde::to_string(&step.body).context("failed to serialise patch body")?;
        let rendered = ctx
            .renderer
            .render_string(&raw)
            .with_context(|| format!("failed to render patch for {}", step.target()))?;
        let body: yaml_serde::Value = yaml_serde::from_str(&rendered)
            .with_context(|| format!("failed to parse rendered patch for {}", step.target()))?;
        let target = crate::config::patch_target(&body);
        let patch_ctx = RunContext {
            namespace: declared_namespace(&body, ctx)?,
            ..*ctx
        };
        let ctx = &patch_ctx;

        if let Some(refusal) = &step.rejected {
            let _ = ctx.event_tx.send(Event::RejectionExpected {
                task_id: task_id.to_string(),
                request: format!("patch {target}"),
                expected: refusal.clone(),
            });
            let answer = crate::poll::with_deadline(
                deadline,
                &format!("patching {target}"),
                self.reactor.patch(ctx.namespace, &body),
            )
            .await;
            return rejection_verdict(task_id, &target, refusal, answer, ctx);
        }

        // No `.context` here: the reactor's error already names the target.
        crate::poll::with_deadline(
            deadline,
            &format!("patching {target}"),
            self.reactor.patch(ctx.namespace, &body),
        )
        .await?;

        let _ = ctx.event_tx.send(Event::Patched {
            task_id: task_id.to_string(),
            target,
        });

        Ok(())
    }

    /// Delete every object `step.target` describes, then, with `recreated`, wait for each to be
    /// back under its name with a new UID and still matching the target.
    ///
    /// Nothing is taken out of `AppliedLog`. Teardown deleting an object that is already gone is not
    /// an error, and one that came back under the name is still teardown's to remove.
    async fn execute_delete_step(
        &self,
        task_id: &str,
        step: &crate::config::DeleteStep,
        step_index: usize,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let raw =
            yaml_serde::to_string(&step.target).context("failed to serialise delete target")?;
        let rendered = ctx
            .renderer
            .render_string(&raw)
            .with_context(|| format!("failed to render delete target {}", step.target()))?;
        let target: yaml_serde::Value = yaml_serde::from_str(&rendered)
            .with_context(|| format!("failed to parse rendered delete target {}", step.target()))?;
        let field = |key: &str| {
            target
                .get(key)
                .and_then(yaml_serde::Value::as_str)
                .map(str::to_string)
                .with_context(|| format!("delete target has no '{key}'"))
        };
        let (api_version, kind) = (field("apiVersion")?, field("kind")?);
        let delete_ctx = RunContext {
            namespace: declared_namespace(&target, ctx)?,
            ..*ctx
        };
        let ctx = &delete_ctx;

        if self.reactor.scope_of(&api_version, &kind).await? == ResourceScope::Cluster {
            anyhow::bail!(
                "{kind} is cluster-scoped, and 'delete' acts in the case's namespaces only"
            );
        }

        // Only the metadata is matched: a listed object need not carry apiVersion and kind.
        let mut wanted = yaml_serde::Mapping::new();
        if let Some(metadata) = target.get("metadata") {
            wanted.insert("metadata".into(), metadata.clone());
        }
        let wanted = yaml_serde::Value::Mapping(wanted);
        let keys = owner_reference_keys();

        let name = target
            .get("metadata")
            .and_then(|metadata| metadata.get("name"))
            .and_then(yaml_serde::Value::as_str);
        let selector = crate::config::label_selector(&target);
        let candidates = match name {
            Some(name) => match self
                .reactor
                .get(ctx.namespace, &api_version, &kind, name)
                .await
            {
                Ok(object) => vec![object],
                Err(e) => {
                    let absent = matches!(
                        self.reactor
                            .resource_exists(ctx.namespace, &api_version, &kind, name)
                            .await,
                        Ok(false)
                    );
                    if absent {
                        anyhow::bail!("{e:#}, so there is nothing to delete");
                    }
                    return Err(e);
                }
            },
            None => {
                self.reactor
                    .list(ctx.namespace, &api_version, &kind, selector.as_deref())
                    .await?
            }
        };

        let mut doomed: Vec<(String, String)> = Vec::new();
        let mut passed_over: Vec<(String, crate::assertion::FieldDiff)> = Vec::new();
        for candidate in &candidates {
            let object_name = object_name(candidate);
            match match_fields_with_keys(&wanted, candidate, &keys) {
                Ok(()) => {
                    let uid = candidate
                        .get("metadata")
                        .and_then(|m| m.get("uid"))
                        .and_then(yaml_serde::Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    doomed.push((object_name, uid));
                }
                Err(diff) => passed_over.push((object_name, redact_diff(diff, ctx.event_tx))),
            }
        }

        if doomed.is_empty() {
            let selection = match (name, &selector) {
                (Some(name), _) => format!("{kind}/{name}"),
                (None, Some(selector)) => format!("{kind} -l {selector}"),
                (None, None) => kind.clone(),
            };
            let mut message =
                format!("'delete' {selection} matched nothing, so nothing was deleted");
            for (object_name, diff) in &passed_over {
                let _ = write!(
                    message,
                    "\n\n{kind}/{object_name} does not match the target  (- actual, + expected)\n{diff}"
                );
            }
            anyhow::bail!(message);
        }

        for (object_name, _) in &doomed {
            self.reactor
                .delete(
                    ctx.namespace,
                    &ResourceRef {
                        kind: KindRef::new(&api_version, &kind),
                        name: object_name.clone(),
                    },
                )
                .await?;
        }
        let deleted_at = Instant::now();
        let _ = ctx.event_tx.send(Event::Deleted {
            task_id: task_id.to_string(),
            kind: kind.clone(),
            names: doomed.iter().map(|(name, _)| name.clone()).collect(),
            window: step.recreated,
        });

        let Some(window) = step.recreated else {
            return Ok(());
        };
        let _ = ctx.event_tx.send(Event::StepItems {
            task_id: task_id.to_string(),
            index: step_index,
            total: doomed.len(),
        });

        let window_ends = deleted_at + window;
        let pending = std::sync::Mutex::new(doomed);
        let outcome = poll_until(
            deadline.min(window_ends),
            ctx.opts.poll_interval.min(RECREATION_INTERVAL),
            || async {
                let waiting = pending
                    .lock()
                    .expect("the lock must not be poisoned")
                    .clone();
                let mut still = Vec::new();
                let mut reasons = Vec::new();
                for (object_name, old_uid) in waiting {
                    match self
                        .recreation(
                            ctx,
                            &api_version,
                            &kind,
                            &object_name,
                            &old_uid,
                            &wanted,
                            &keys,
                        )
                        .await
                    {
                        Ok(()) => {
                            let _ = ctx.event_tx.send(Event::Recreated {
                                task_id: task_id.to_string(),
                                kind: kind.clone(),
                                name: object_name,
                                elapsed: deleted_at.elapsed(),
                            });
                        }
                        Err(reason) => {
                            reasons.push(reason);
                            still.push((object_name, old_uid));
                        }
                    }
                }
                *pending.lock().expect("the lock must not be poisoned") = still;
                if reasons.is_empty() {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!(reasons.join("\n")))
                }
            },
        )
        .await;

        // Whatever keeps the object from coming back, a crash-looping replica or a controller's
        // warning, is in the namespace, as it is for an assertion that never matched.
        match outcome {
            Ok(()) => Ok(()),
            Err(e) if crate::interrupt::is_interrupted() => Err(interrupted_waiting(
                &format!("the deleted {kind} to come back"),
                Some(&format!("{e:#}")),
            )),
            Err(e) if deadline < window_ends => anyhow::bail!(
                "the task deadline passed {:.1?} into the {window:.0?} the deleted {kind} had to \
                 come back in, so the claim was never tested in full — give the task a longer \
                 timeout\n{}{}",
                deleted_at.elapsed(),
                indent(&format!("{e:#}")),
                self.cluster_complaints(ctx.namespace, deleted_at).await
            ),
            Err(e) => anyhow::bail!(
                "deleted {kind} not recreated within {window:.0?}:\n{}{}",
                indent(&format!("{e:#}")),
                self.cluster_complaints(ctx.namespace, deleted_at).await
            ),
        }
    }

    /// Whether `name` is back as a different object than the one deleted, matching `wanted`.
    /// The error says what is there instead, naming the object.
    #[expect(
        clippy::too_many_arguments,
        reason = "one object's identity and the target it has to match, all from the same step"
    )]
    async fn recreation(
        &self,
        ctx: &RunContext<'_>,
        api_version: &str,
        kind: &str,
        name: &str,
        old_uid: &str,
        wanted: &yaml_serde::Value,
        keys: &crate::assertion::ListKeys,
    ) -> std::result::Result<(), String> {
        let object = self
            .reactor
            .get(ctx.namespace, api_version, kind, name)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let metadata = object.get("metadata");
        let uid = metadata
            .and_then(|m| m.get("uid"))
            .and_then(yaml_serde::Value::as_str)
            .unwrap_or_default();
        if uid == old_uid {
            let pending = metadata.and_then(|m| m.get("deletionTimestamp")).is_some();
            return Err(format!(
                "{kind}/{name} is still the object that was deleted (uid {old_uid}){}",
                if pending {
                    ", its deletion pending"
                } else {
                    ""
                }
            ));
        }
        match_fields_with_keys(wanted, &object, keys).map_err(|diff| {
            let diff = redact_diff(diff, ctx.event_tx);
            format!(
                "{kind}/{name} is back with a new uid, but not as the target describes it  \
                 (- actual, + expected)\n{diff}"
            )
        })
    }

    /// Install a chart, and record the release so teardown removes it at its reverse position.
    ///
    /// helm blocks until it has applied the chart, and no longer than `deadline`. The readiness of
    /// what it applied is an assertion's job in a later step.
    async fn execute_helm_step(
        &self,
        task_id: &str,
        step: &crate::config::HelmStep,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let release = ctx.renderer.render_string(&step.release)?;
        let command = helm_command(step, ctx.namespace, ctx.renderer)?;

        // Rendered like a manifest, then piped in, so a values file can read `{{ namespace }}` and
        // the rest of the context without anything reaching disk.
        let values = match &step.values {
            Some(path) => {
                let file = ctx.case_dir.join(ctx.renderer.render_string(path)?);
                let raw = std::fs::read_to_string(&file).with_context(|| {
                    format!(
                        "failed to read helm values {} — the path is relative to the case directory",
                        file.display()
                    )
                })?;
                Some(
                    ctx.renderer.render_string(&raw).with_context(|| {
                        format!("failed to render helm values {}", file.display())
                    })?,
                )
            }
            None => None,
        };

        let _ = ctx.event_tx.send(Event::HelmInstalling {
            task_id: task_id.to_string(),
            release: release.clone(),
            chart: ctx.renderer.render_string(&step.chart)?,
        });

        // Recorded before the call, not after: a helm install that fails partway has still created
        // resources, and teardown has to know about the release either way.
        ctx.applied.record_release(&release);

        let started = Instant::now();
        let output = match self
            .reactor
            .run_command(
                &command,
                ctx.case_dir,
                values.map_or(Stdin::Closed, Stdin::Text),
                Some(deadline),
            )
            .await
        {
            Ok(output) => output,
            // A chart's hooks run in the namespace, so an install that hangs or fails there is
            // usually explained by a pod in it. A chart that could not be fetched leaves nothing to
            // explain, and the section is then empty.
            Err(e) => match e.downcast_ref::<CommandCutOff>() {
                Some(cut_off) if cut_off.stderr.trim().is_empty() => anyhow::bail!(
                    "helm release '{release}' {cut_off}{}",
                    self.cluster_complaints(ctx.namespace, started).await
                ),
                Some(cut_off) => anyhow::bail!(
                    "helm release '{release}' {cut_off}: {}{}",
                    cut_off.stderr.trim(),
                    self.cluster_complaints(ctx.namespace, started).await
                ),
                None => return Err(e),
            },
        };
        if output.exit_code != 0 {
            // An interrupt terminates the install, which is a cancellation, not a failed test.
            if crate::interrupt::is_interrupted() {
                return Err(Interrupted(format!(
                    "cancelled while installing helm release '{release}'"
                ))
                .into());
            }
            let error = format!("helm release '{release}' failed: {}", output.stderr.trim());
            // A templated address can differ between combinations, so one that cannot be reached
            // says nothing about the others.
            let templated = [Some(&step.chart), step.repo.as_ref()]
                .into_iter()
                .flatten()
                .any(|field| field.contains("{{") || field.contains("{%"));
            if !templated
                && let Some(line) = crate::environment::helm_connection_failure(
                    &output.stderr,
                    step.repo.as_deref(),
                    &step.chart,
                )
            {
                return Err(anyhow::Error::new(
                    crate::environment::EnvironmentalFailure {
                        reason: format!("helm release '{release}' could not connect: {line}"),
                        error,
                    },
                ));
            }
            anyhow::bail!(
                "{error}{}",
                self.cluster_complaints(ctx.namespace, started).await
            );
        }

        let _ = ctx.event_tx.send(Event::HelmInstalled {
            task_id: task_id.to_string(),
            release,
            elapsed: started.elapsed(),
        });
        Ok(())
    }

    /// Installs or upgrades through stackablectl, then waits, within `deadline`, until each
    /// operator the case installed runs the version the release names.
    async fn execute_operators_step(
        &self,
        task_id: &str,
        step: &crate::config::OperatorsStep,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        use crate::config::OperatorsAction;

        let started = Instant::now();
        let release = ctx
            .renderer
            .render_string(&step.release)
            .context("failed to render the operators' release")?;
        let (operators, release_file) = match &step.action {
            OperatorsAction::Install {
                operators,
                release_file,
            } => {
                let present = crate::release::stackable_crd_names(self.reactor.as_ref()).await?;
                if !present.is_empty() {
                    anyhow::bail!(
                        "the cluster has Stackable CRDs already ({}), and 'operators:' starts from \
                         a cluster without SDP operators",
                        present.join(", ")
                    );
                }
                let release_file = release_file
                    .as_deref()
                    .map(|file| ctx.renderer.render_string(file))
                    .transpose()
                    .context("failed to render the release file")?
                    .map(|file| ctx.case_dir.join(file));
                lock_operators(ctx).release_file.clone_from(&release_file);
                (operators.clone(), release_file)
            }
            // A case without an install fails to parse with an `operators:` step.
            OperatorsAction::Upgrade => (
                ctx.applied.operators(),
                lock_operators(ctx).release_file.clone(),
            ),
        };

        let expected = crate::release::release_versions(
            self.reactor.as_ref(),
            &release,
            &operators,
            release_file.as_deref(),
            ctx.case_dir,
            deadline,
        )
        .await?;
        let command = match &step.action {
            OperatorsAction::Install { .. } => {
                ctx.applied.record_operators(&operators);
                crate::release::install_command(&release, &operators, release_file.as_deref())
            }
            OperatorsAction::Upgrade => {
                crate::release::upgrade_command(&release, release_file.as_deref())
            }
        };
        self.execute_run_step(
            task_id,
            &crate::config::Command::Shell(command),
            None,
            &[],
            deadline,
            ctx,
        )
        .await?;

        let mut last = String::new();
        poll_until_reporting(
            deadline,
            ctx.opts.poll_interval,
            || async {
                let found = crate::operators::find_stackable(self.reactor.as_ref()).await?;
                let behind = crate::operators::not_at(&found, &expected);
                if behind.is_empty() {
                    return Ok(());
                }
                anyhow::bail!("operators not at release {release}: {}", behind.join("; "))
            },
            |error| {
                let detail = format!("{error:#}");
                if detail != last {
                    let _ = ctx.event_tx.send(Event::AssertionRetrying {
                        task_id: task_id.to_string(),
                        detail: detail.clone(),
                    });
                    last = detail;
                }
            },
        )
        .await?;

        // From here rather than from the start of the step: until every old pod is gone, the old
        // operator still reconciles, and a new one meets the others mid-swap, so either can report
        // a Warning about an object nothing is wrong with.
        if matches!(step.action, OperatorsAction::Upgrade) {
            lock_operators(ctx).upgraded = Some((task_id.to_string(), Instant::now()));
        }
        let versions: HashSet<&String> = expected.values().collect();
        lock_operators(ctx).version = match versions.into_iter().collect::<Vec<_>>()[..] {
            [version] => Some(version.clone()),
            _ => None,
        };
        let _ = ctx.event_tx.send(Event::OperatorsReady {
            task_id: task_id.to_string(),
            release,
            versions: expected.into_iter().collect(),
            elapsed: started.elapsed(),
        });
        Ok(())
    }

    async fn execute_run_step(
        &self,
        task_id: &str,
        command: &crate::config::Command,
        refusal: Option<&Refusal>,
        bind: &[Bind],
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        if let crate::config::Command::Http(http) = command {
            return self
                .execute_http_step(task_id, http, refusal, None, false, deadline, ctx)
                .await;
        }
        if let crate::config::Command::Log(log) = command {
            return self
                .execute_log_step(task_id, log, None, false, deadline, ctx)
                .await;
        }
        let started = Instant::now();
        let command = resolve_command(command, ctx)?;
        let (line, stdin) = self.prepare_command(&command, deadline, ctx).await?;
        let ResolvedCommand {
            shown: rendered_command,
            described,
            ..
        } = command;

        let _ = ctx.event_tx.send(Event::RunStarted {
            task_id: task_id.to_string(),
            command: described.clone(),
        });
        if let Some(refusal) = refusal {
            expect_rejection(task_id, "run", &described, refusal, ctx);
        }

        // Bounded by the task deadline, which is the only thing standing between a command that
        // never returns and a run that never ends.
        let output = match self
            .reactor
            .run_command(&line, ctx.case_dir, stdin, Some(deadline))
            .await
        {
            Ok(output) => output,
            Err(_) if crate::interrupt::is_interrupted() => {
                return Err(Interrupted(format!("interrupted while running '{described}'")).into());
            }
            Err(e) => {
                let error = format!(
                    "command '{}' {e:#}",
                    crate::output::command_headline(&rendered_command)
                );
                let Some(cut_off) = e.downcast_ref::<CommandCutOff>() else {
                    let _ = ctx.event_tx.send(Event::RunFailed {
                        task_id: task_id.to_string(),
                        error: error.clone(),
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                    anyhow::bail!(error);
                };
                let _ = ctx.event_tx.send(Event::RunFailed {
                    task_id: task_id.to_string(),
                    error: error.clone(),
                    stdout: failed_stdout(cut_off.stdout.clone(), bind, ctx),
                    stderr: cut_off.stderr.clone(),
                });
                anyhow::bail!(error);
            }
        };

        // A command the signal handler ended exited non-zero for that, which is no refusal.
        if let Some(refusal) = refusal
            && (output.exit_code == 0 || !crate::interrupt::is_interrupted())
        {
            let Err(why) = command_verdict(task_id, refusal, &output, ctx) else {
                return Ok(());
            };
            // What the cluster says has nothing to do with a command that got through.
            let complaints = if output.exit_code == 0 {
                String::new()
            } else {
                self.cluster_complaints(ctx.namespace, started).await
            };
            let error = format!(
                "command '{}' {why}{complaints}",
                crate::output::command_headline(&rendered_command),
            );
            let _ = ctx.event_tx.send(Event::RunFailed {
                task_id: task_id.to_string(),
                error: error.clone(),
                stdout: output.stdout,
                stderr: output.stderr,
            });
            anyhow::bail!(error)
        }

        if output.exit_code == 0 {
            // Before the output is sent anywhere, so a secret it holds is already redacted there.
            let bound = bind_output(task_id, bind, &output.stdout, ctx);
            if let Err(why) = &bound {
                let error = format!(
                    "command '{}' {why}",
                    crate::output::command_headline(&rendered_command)
                );
                let _ = ctx.event_tx.send(Event::RunFailed {
                    task_id: task_id.to_string(),
                    error: error.clone(),
                    stdout: failed_stdout(output.stdout, bind, ctx),
                    stderr: output.stderr,
                });
                anyhow::bail!(error)
            }
            let _ = ctx.event_tx.send(Event::RunCompleted {
                task_id: task_id.to_string(),
                exit_code: output.exit_code,
                stdout: output.stdout,
                stderr: output.stderr,
            });
            announce_bound(task_id, bind, ctx);
            Ok(())
        } else if crate::interrupt::is_interrupted() {
            // The signal handler terminated it, which is why it exited non-zero.
            Err(Interrupted(format!("interrupted while running '{described}'")).into())
        } else {
            // A `run:` step is imperative, so its own stderr is usually the answer — but when it is a
            // kubectl that failed because the cluster is unhappy, the cluster's version is better.
            let error = format!(
                "command {}{}",
                exited(&output),
                self.cluster_complaints(ctx.namespace, started).await
            );
            let _ = ctx.event_tx.send(Event::RunFailed {
                task_id: task_id.to_string(),
                error: error.clone(),
                stdout: failed_stdout(output.stdout.clone(), bind, ctx),
                stderr: output.stderr.clone(),
            });
            anyhow::bail!(error)
        }
    }

    /// Sends `CheckFailed` and returns its error text, which carries what the cluster is
    /// complaining about: like a failed manifest assertion, a `check:` that never went green is
    /// usually waiting on something the cluster has already explained.
    async fn report_check_failed(
        &self,
        task_id: &str,
        command: String,
        e: &anyhow::Error,
        start: Instant,
        (stdout, stderr): (&str, &str),
        ctx: &RunContext<'_>,
    ) -> String {
        let error = format!(
            "{e:#}{}",
            self.cluster_complaints(ctx.namespace, start).await
        );
        let _ = ctx.event_tx.send(Event::CheckFailed {
            task_id: task_id.to_string(),
            command,
            error: error.clone(),
            elapsed: start.elapsed(),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        });
        error
    }

    /// Keeps `command` exiting 0 for `window`, after it first did. A failure is reported with the
    /// output of the attempt that failed, not of one that passed before it.
    async fn hold_check(
        &self,
        task_id: &str,
        command: &ResolvedCommand,
        window: Duration,
        deadline: Instant,
        step_started: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let headline = crate::output::command_headline(&command.shown);
        let _ = ctx.event_tx.send(Event::Holding {
            task_id: task_id.to_string(),
            what: headline.clone(),
            window,
        });

        let holding = format!("check command '{headline}'");
        // One that failed before running has no output.
        let hold_attempt: std::sync::Mutex<Option<CommandOutput>> = std::sync::Mutex::new(None);
        let outcome = hold_for(
            window,
            deadline,
            ctx.opts.poll_interval,
            &holding,
            || async {
                *hold_attempt.lock().expect("the lock must not be poisoned") = None;
                let (line, stdin) = self.prepare_command(command, deadline, ctx).await?;
                let output = self
                    .reactor
                    .run_command(&line, ctx.case_dir, stdin, None)
                    .await?;
                *hold_attempt.lock().expect("the lock must not be poisoned") = Some(output.clone());
                if output.exit_code == 0 {
                    Ok(())
                } else {
                    anyhow::bail!(exited(&output))
                }
            },
        )
        .await;

        match outcome {
            Ok(()) => {
                let _ = ctx.event_tx.send(Event::Held {
                    task_id: task_id.to_string(),
                    what: headline,
                    window,
                });
                Ok(())
            }
            Err(_) if crate::interrupt::is_interrupted() => Err(Interrupted(format!(
                "interrupted while holding '{}'",
                command.described
            ))
            .into()),
            Err(e) => {
                let (stdout, stderr) = hold_attempt
                    .into_inner()
                    .expect("the lock must not be poisoned")
                    .map(|output| (output.stdout, output.stderr))
                    .unwrap_or_default();
                let error = self
                    .report_check_failed(
                        task_id,
                        command.shown.clone(),
                        &e,
                        step_started,
                        (&stdout, &stderr),
                        ctx,
                    )
                    .await;
                anyhow::bail!("{error}")
            }
        }
    }

    /// Run a command until it exits 0 or the deadline passes.
    ///
    /// For a check that is legitimately false for the first seconds after a deploy, where running
    /// it once would be meaningless.
    async fn execute_check_step(
        &self,
        task_id: &str,
        step: &crate::config::CheckStep,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let crate::config::CheckStep {
            command,
            remains,
            rejected,
            bind,
            ..
        } = step;
        let (remains, refusal) = (*remains, rejected.as_ref());
        if let crate::config::Command::Http(http) = command {
            return self
                .execute_http_step(task_id, http, refusal, remains, true, deadline, ctx)
                .await;
        }
        if let crate::config::Command::Log(log) = command {
            return self
                .execute_log_step(task_id, log, remains, true, deadline, ctx)
                .await;
        }
        let interval = ctx.opts.poll_interval;
        let command = resolve_command(command, ctx)?;
        let rendered_command = command.shown.clone();
        let described = command.described.clone();
        let start = Instant::now();

        let _ = ctx.event_tx.send(Event::CheckStarted {
            task_id: task_id.to_string(),
            command: described.clone(),
        });
        if let Some(refusal) = refusal {
            expect_rejection(task_id, "check", &described, refusal, ctx);
        }
        let failed_before = self.failed_jobs_now(ctx.namespace).await;

        // Remembers the last attempt so a failure can report what the command actually said,
        // not only that it kept exiting non-zero.
        let last_attempt: std::sync::Mutex<Option<CommandOutput>> = std::sync::Mutex::new(None);

        let mut last_reported: Option<String> = None;
        let outcome = poll_until_reporting(
            deadline,
            interval,
            || async {
                // Looked for before the attempt, so the attempt has seen the Job failed. An
                // attempt in progress is not cut short, since it may be waiting for exactly that.
                let gave_up = match &failed_before {
                    Some(known) => self.newly_failed_job(ctx.namespace, known).await,
                    None => None,
                };
                let attempt = async {
                    // Prepared on every attempt: a pod replaced while the check polls has lost the
                    // program, and one that does not exist yet is "not yet", not a failed step.
                    let (line, stdin) = self.prepare_command(&command, deadline, ctx).await?;
                    let output = self
                        .reactor
                        .run_command(&line, ctx.case_dir, stdin, Some(deadline))
                        .await?;

                    treat_as_secret(&output.stdout, bind, ctx);
                    *last_attempt.lock().expect("the lock must not be poisoned") =
                        Some(output.clone());

                    // With `rejected:`, an attempt that exits 0 ends the polling too, and fails
                    // below.
                    match refusal {
                        _ if output.exit_code == 0 => Ok(output),
                        None => anyhow::bail!(exited(&output)),
                        Some(refusal) if refusal_line(refusal, &output).is_some() => Ok(output),
                        Some(refusal) => {
                            anyhow::bail!(
                                "failed without {}: {}",
                                refusal.describe(),
                                exited(&output)
                            )
                        }
                    }
                };
                match (attempt.await, gave_up) {
                    (Ok(output), _) => Ok(CheckAttempt::Done(output)),
                    (Err(e), Some(job)) if !crate::interrupt::is_interrupted() => {
                        Ok(CheckAttempt::JobFailed(job, e))
                    }
                    (Err(e), _) => Err(e),
                }
            },
            |error| {
                let detail = error.to_string();
                if last_reported.as_deref() == Some(detail.as_str()) {
                    return;
                }
                last_reported = Some(detail.clone());
                let _ = ctx.event_tx.send(Event::AssertionRetrying {
                    task_id: task_id.to_string(),
                    detail,
                });
            },
        )
        .await;

        let last_attempt = last_attempt
            .into_inner()
            .expect("the lock must not be poisoned");
        // An attempt that exited non-zero without the text, if the polling ended on one.
        let refused_otherwise = last_attempt.as_ref().map(exited);
        let (stdout, stderr) = last_attempt
            .map(|output| (output.stdout, output.stderr))
            .unwrap_or_default();

        match outcome {
            Ok(CheckAttempt::JobFailed(job, e)) => {
                let remaining = crate::live::format_duration(
                    deadline.saturating_duration_since(Instant::now()),
                );
                let e = anyhow::anyhow!("stopped {remaining} before the deadline: {job}\n{e:#}");
                let error = self
                    .report_check_failed(
                        task_id,
                        rendered_command,
                        &e,
                        start,
                        (&failed_stdout(stdout, bind, ctx), &stderr),
                        ctx,
                    )
                    .await;
                anyhow::bail!(error)
            }
            Ok(CheckAttempt::Done(output)) if let Some(refusal) = refusal => {
                let Err(why) = command_verdict(task_id, refusal, &output, ctx) else {
                    return Ok(());
                };
                let e = anyhow::anyhow!(
                    "check command '{}' {why}",
                    crate::output::command_headline(&rendered_command)
                );
                let error = self
                    .report_check_failed(
                        task_id,
                        rendered_command,
                        &e,
                        start,
                        (&stdout, &stderr),
                        ctx,
                    )
                    .await;
                anyhow::bail!(error)
            }
            Ok(CheckAttempt::Done(_)) => {
                if let Some(window) = remains {
                    self.hold_check(task_id, &command, window, deadline, start, ctx)
                        .await?;
                }

                // From the attempt that passed, which is the last one. `bind:` never comes with
                // `remains:`, so no attempt of a hold replaces it.
                if let Err(why) = bind_output(task_id, bind, &stdout, ctx) {
                    let e = anyhow::anyhow!(
                        "check command '{}' {why}",
                        crate::output::command_headline(&rendered_command)
                    );
                    let error = self
                        .report_check_failed(
                            task_id,
                            rendered_command,
                            &e,
                            start,
                            (&failed_stdout(stdout, bind, ctx), &stderr),
                            ctx,
                        )
                        .await;
                    anyhow::bail!(error)
                }
                let _ = ctx.event_tx.send(Event::CheckPassed {
                    task_id: task_id.to_string(),
                    command: rendered_command,
                    elapsed: start.elapsed(),
                    stdout,
                    stderr,
                });
                announce_bound(task_id, bind, ctx);
                Ok(())
            }
            Err(_) if crate::interrupt::is_interrupted() => Err(interrupted_waiting(
                &format!("'{described}'"),
                last_reported.as_deref(),
            )),
            Err(e) => {
                if refusal.is_some()
                    && let Some(how) = refused_otherwise
                {
                    let _ = ctx.event_tx.send(Event::RejectionAnswered {
                        task_id: task_id.to_string(),
                        object: None,
                        outcome: RejectionOutcome::RejectedOtherwise,
                        message: Some(how),
                    });
                }
                // An attempt the deadline ended is reported as such, with the reason the one before
                // it failed, which may be a copy into the pod rather than the program. When it was
                // the only attempt, its partial output is all there is.
                let (e, stdout, stderr) = match (
                    e.downcast_ref::<CommandCutOff>(),
                    last_reported.as_deref(),
                ) {
                    (Some(cut_off), None) => (
                        anyhow::anyhow!(
                            "check command '{}' did not finish: the deadline ended its only \
                             attempt after {:.1}s",
                            crate::output::command_headline(&rendered_command),
                            cut_off.ran_for.as_secs_f64()
                        ),
                        cut_off.stdout.clone(),
                        cut_off.stderr.clone(),
                    ),
                    (Some(cut_off), Some(before)) => (
                        anyhow::anyhow!(
                            "check command '{}' did not pass: the deadline ended the attempt in \
                             progress after {:.1}s; the one before it {before}",
                            crate::output::command_headline(&rendered_command),
                            cut_off.ran_for.as_secs_f64(),
                        ),
                        stdout,
                        stderr,
                    ),
                    (None, _) => (e, stdout, stderr),
                };
                let error = self
                    .report_check_failed(
                        task_id,
                        rendered_command,
                        &e,
                        start,
                        (&failed_stdout(stdout, bind, ctx), &stderr),
                        ctx,
                    )
                    .await;
                anyhow::bail!(error)
            }
        }
    }

    /// An `http:` step: `run:` sends its request once, `check:` until it gets its answer.
    ///
    /// Each attempt sends the `control:` first, which has to get its own answer. With `rejected:`,
    /// an answer fails the step at once, since the request got through.
    #[expect(
        clippy::too_many_arguments,
        reason = "the step's parts are passed as execute_run_step and execute_check_step have them"
    )]
    async fn execute_http_step(
        &self,
        task_id: &str,
        http: &crate::http::HttpStep,
        refusal: Option<&Refusal>,
        remains: Option<Duration>,
        polled: bool,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let start = Instant::now();
        let call = resolve_http(http, ctx)?;
        let described = call.request.describe();
        // What failure messages quote. Credentials and the body go to curl on stdin, not here.
        let line = crate::http::curl::call(&call.request, None, ctx.namespace).line;
        let verb = if polled { "check" } else { "run" };
        let _ = ctx.event_tx.send(if polled {
            Event::CheckStarted {
                task_id: task_id.to_string(),
                command: described.clone(),
            }
        } else {
            Event::RunStarted {
                task_id: task_id.to_string(),
                command: described.clone(),
            }
        });
        if let Some(refusal) = refusal {
            expect_rejection(task_id, verb, &described, refusal, ctx);
        }

        // The exchanges of the latest attempt, sent once the step knows which attempt was its last.
        let answered: std::sync::Mutex<Vec<Event>> = std::sync::Mutex::new(Vec::new());
        let attempt = || self.http_attempt(task_id, &call, refusal, deadline, &answered, ctx);
        let outcome = if polled {
            let failed_before = self.failed_jobs_now(ctx.namespace).await;
            let mut last_reported: Option<String> = None;
            let outcome = poll_until_reporting(
                deadline,
                ctx.opts.poll_interval,
                || async {
                    let gave_up = match &failed_before {
                        Some(known) => self.newly_failed_job(ctx.namespace, known).await,
                        None => None,
                    };
                    match (attempt().await, gave_up) {
                        (Ok(verdict), _) => Ok(HttpOutcome::Done(verdict)),
                        (Err(e), Some(job)) if !crate::interrupt::is_interrupted() => {
                            Ok(HttpOutcome::JobFailed(job, e))
                        }
                        (Err(e), _) => Err(e),
                    }
                },
                |error| {
                    let detail = error.to_string();
                    if last_reported.as_deref() == Some(detail.as_str()) {
                        return;
                    }
                    last_reported = Some(detail.clone());
                    let _ = ctx.event_tx.send(Event::AssertionRetrying {
                        task_id: task_id.to_string(),
                        detail,
                    });
                },
            )
            .await;
            if outcome.is_err() && crate::interrupt::is_interrupted() {
                return Err(interrupted_waiting(
                    &format!("'{described}'"),
                    last_reported.as_deref(),
                ));
            }
            outcome
        } else {
            attempt().await.map(HttpOutcome::Done)
        };

        let answered = std::mem::take(
            &mut *answered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for event in answered {
            let _ = ctx.event_tx.send(event);
        }
        let answered_with = |outcome, message| {
            let _ = ctx.event_tx.send(Event::RejectionAnswered {
                task_id: task_id.to_string(),
                object: None,
                outcome,
                message,
            });
        };

        let error = match outcome {
            Ok(HttpOutcome::Done(HttpVerdict::Passed { rejected_as })) => {
                if let Some(name) = rejected_as {
                    answered_with(RejectionOutcome::Rejected, Some(name));
                }
                if let Some(window) = remains {
                    self.hold_http(task_id, &call, &line, window, deadline, start, ctx)
                        .await?;
                }
                if polled {
                    let _ = ctx.event_tx.send(Event::CheckPassed {
                        task_id: task_id.to_string(),
                        command: line,
                        elapsed: start.elapsed(),
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                }
                return Ok(());
            }
            Ok(HttpOutcome::Done(HttpVerdict::Accepted(how))) => {
                answered_with(RejectionOutcome::Accepted, Some(how.clone()));
                let refusal = refusal.map(Refusal::describe).unwrap_or_default();
                anyhow::anyhow!(
                    "{described} got {how}, so the request got through, where a rejection with \
                     {refusal} was expected"
                )
            }
            Ok(HttpOutcome::JobFailed(job, e)) => {
                let remaining = crate::live::format_duration(
                    deadline.saturating_duration_since(Instant::now()),
                );
                anyhow::anyhow!(
                    "stopped {remaining} before the deadline: {job}\n{}",
                    http_failure(&e)
                )
            }
            Err(_) if crate::interrupt::is_interrupted() => {
                return Err(Interrupted(format!("interrupted while sending '{described}'")).into());
            }
            Err(e) => {
                if refusal.is_some()
                    && let Some(otherwise) = e
                        .downcast_ref::<HttpNotYet>()
                        .and_then(|not_yet| not_yet.otherwise.clone())
                {
                    answered_with(RejectionOutcome::RejectedOtherwise, Some(otherwise));
                }
                anyhow::anyhow!(http_failure(&e))
            }
        };
        if polled {
            let error = self
                .report_check_failed(task_id, line, &error, start, ("", ""), ctx)
                .await;
            anyhow::bail!(error)
        }
        let error = format!(
            "{error:#}{}",
            self.cluster_complaints(ctx.namespace, start).await
        );
        let _ = ctx.event_tx.send(Event::RunFailed {
            task_id: task_id.to_string(),
            error: error.clone(),
            stdout: String::new(),
            stderr: String::new(),
        });
        anyhow::bail!(error)
    }

    /// A `log:` step: `run:` reads the logs once, `check:` until every `contains:` line is there.
    ///
    /// A `lacks:` line fails the step at once, since a written line does not go away. So does a
    /// log cut at the cap, and with `lacks:` a container that has restarted at all, before or
    /// while the step reads it, whose lines from before are out of reach.
    async fn execute_log_step(
        &self,
        task_id: &str,
        log: &crate::log::LogStep,
        remains: Option<Duration>,
        polled: bool,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let start = Instant::now();
        let read = log.resolve(ctx.renderer)?;
        let described = read.describe();
        let _ = ctx.event_tx.send(if polled {
            Event::CheckStarted {
                task_id: task_id.to_string(),
                command: described.clone(),
            }
        } else {
            Event::RunStarted {
                task_id: task_id.to_string(),
                command: described.clone(),
            }
        });

        let seen = std::sync::Mutex::new(HashMap::new());
        // The reads of the latest attempt, sent once the step knows which attempt was its last.
        let reads: std::sync::Mutex<Vec<Event>> = std::sync::Mutex::new(Vec::new());
        let attempt = || self.log_attempt(task_id, log, &read, &seen, &reads, ctx);
        let outcome = if polled {
            let mut last_reported: Option<String> = None;
            let outcome =
                poll_until_reporting(deadline, ctx.opts.poll_interval, attempt, |error| {
                    let detail = error.to_string();
                    if last_reported.as_deref() == Some(detail.as_str()) {
                        return;
                    }
                    last_reported = Some(detail.clone());
                    let _ = ctx.event_tx.send(Event::AssertionRetrying {
                        task_id: task_id.to_string(),
                        detail,
                    });
                })
                .await;
            if outcome.is_err() && crate::interrupt::is_interrupted() {
                return Err(interrupted_waiting(
                    &format!("'{described}'"),
                    last_reported.as_deref(),
                ));
            }
            outcome
        } else {
            attempt().await
        };
        let send_reads = |reads: &std::sync::Mutex<Vec<Event>>| {
            let reads = std::mem::take(
                &mut *reads
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            for event in reads {
                let _ = ctx.event_tx.send(event);
            }
        };
        send_reads(&reads);

        let error = match outcome {
            Ok(LogOutcome::Passed) => {
                if let Some(window) = remains {
                    let _ = ctx.event_tx.send(Event::Holding {
                        task_id: task_id.to_string(),
                        what: described.clone(),
                        window,
                    });
                    let held = hold_for(
                        window,
                        deadline,
                        ctx.opts.poll_interval,
                        &format!("reading the {described}"),
                        || async {
                            match attempt().await {
                                Ok(LogOutcome::Passed) => Ok(()),
                                Ok(LogOutcome::Broken(why)) => Err(anyhow::anyhow!(why)),
                                Err(e) => Err(anyhow::anyhow!(log_failure(&e))),
                            }
                        },
                    )
                    .await;
                    send_reads(&reads);
                    match held {
                        Ok(()) => {
                            let _ = ctx.event_tx.send(Event::Held {
                                task_id: task_id.to_string(),
                                what: described.clone(),
                                window,
                            });
                        }
                        Err(_) if crate::interrupt::is_interrupted() => {
                            return Err(Interrupted(format!(
                                "interrupted while holding '{described}'"
                            ))
                            .into());
                        }
                        Err(e) => {
                            let error = self
                                .report_check_failed(task_id, described, &e, start, ("", ""), ctx)
                                .await;
                            anyhow::bail!("{error}")
                        }
                    }
                }
                if polled {
                    let _ = ctx.event_tx.send(Event::CheckPassed {
                        task_id: task_id.to_string(),
                        command: described,
                        elapsed: start.elapsed(),
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                }
                return Ok(());
            }
            Ok(LogOutcome::Broken(why)) => anyhow::anyhow!(why),
            Err(_) if crate::interrupt::is_interrupted() => {
                return Err(
                    Interrupted(format!("interrupted while reading the {described}")).into(),
                );
            }
            Err(e) => anyhow::anyhow!(log_failure(&e)),
        };
        if polled {
            let error = self
                .report_check_failed(task_id, described, &error, start, ("", ""), ctx)
                .await;
            anyhow::bail!(error)
        }
        let error = format!(
            "{error:#}{}",
            self.cluster_complaints(ctx.namespace, start).await
        );
        let _ = ctx.event_tx.send(Event::RunFailed {
            task_id: task_id.to_string(),
            error: error.clone(),
            stdout: String::new(),
            stderr: String::new(),
        });
        anyhow::bail!(error)
    }

    /// One read of every selected container's log. Fails with a [`LogNotYet`] for a read worth
    /// repeating: no pod yet, a log that cannot be read yet, or a `contains:` line not there yet.
    async fn log_attempt(
        &self,
        task_id: &str,
        log: &crate::log::LogStep,
        read: &crate::log::ResolvedLog,
        seen: &std::sync::Mutex<SeenContainers>,
        reads: &std::sync::Mutex<Vec<Event>>,
        ctx: &RunContext<'_>,
    ) -> Result<LogOutcome> {
        use crate::log::{container_instance, container_of, decode, judge, pod_name};
        let pods = self.log_pods(&read.selector, ctx).await?;
        if pods.is_empty() {
            let none = format!("{} selects no pod", read.selector.describe());
            return Err(LogNotYet {
                summary: none.clone(),
                detail: none,
            }
            .into());
        }
        let mut events = Vec::new();
        let mut missing = Vec::new();
        let mut broken = Vec::new();
        for pod in &pods {
            let name = pod_name(pod);
            let container = match container_of(pod, read.container.as_deref()) {
                Ok(container) => container,
                Err(why) => {
                    broken.push(why);
                    continue;
                }
            };
            let origin = format!("{name}/{container}");
            if !log.lacks.is_empty() {
                let (uid, restarts) = container_instance(pod, &container);
                let mut seen = seen
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match seen.get(&(name.clone(), container.clone())) {
                    None => {
                        if restarts > 0 {
                            broken.push(format!(
                                "{origin} had already restarted (restartCount {restarts}) when \
                                 the step first read it, so the lines it wrote before are out of \
                                 reach and 'lacks:' cannot be checked"
                            ));
                        }
                        seen.insert((name.clone(), container.clone()), (uid, restarts));
                    }
                    Some((first_uid, _)) if *first_uid != uid => broken.push(format!(
                        "pod {name} was replaced while the step read it, so the lines the first \
                         one wrote are out of reach and 'lacks:' cannot be checked"
                    )),
                    Some((_, first)) if restarts > *first => broken.push(format!(
                        "{origin} restarted while the step read it, so the lines it wrote before \
                         are out of reach and 'lacks:' cannot be checked"
                    )),
                    Some(_) => {}
                }
            }
            let bytes = match self
                .reactor
                .log_head(
                    ctx.namespace,
                    &name,
                    &container,
                    crate::log::LOG_CAP_BYTES + 1,
                )
                .await
            {
                Ok(bytes) => bytes,
                Err(e) => {
                    missing.push((
                        format!("cannot read the log of {origin}"),
                        format!("cannot read the log of {origin}: {e:#}"),
                    ));
                    continue;
                }
            };
            let (text, cut) = decode(&bytes);
            let verdict = judge(log, &origin, &text, cut);
            events.push(Event::LogRead {
                task_id: task_id.to_string(),
                pod: name,
                container,
                lines: text.lines().count(),
                cut,
            });
            missing.extend(verdict.missing);
            broken.extend(verdict.broken);
        }
        *reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = events;
        // Lines from a container's log can hold a secret a `bind:` bound.
        if !broken.is_empty() {
            return Ok(LogOutcome::Broken(ctx.event_tx.redact(&broken.join("\n"))));
        }
        if !missing.is_empty() {
            let (short, full): (Vec<String>, Vec<String>) = missing.into_iter().unzip();
            return Err(LogNotYet {
                summary: ctx.event_tx.redact(&short.join("; ")),
                detail: ctx.event_tx.redact(&full.join("\n")),
            }
            .into());
        }
        Ok(LogOutcome::Passed)
    }

    /// The pods a `log:` step selects, by name, through a workload's selector, or by labels.
    async fn log_pods(
        &self,
        selector: &crate::log::Selector,
        ctx: &RunContext<'_>,
    ) -> Result<Vec<yaml_serde::Value>> {
        use crate::log::Selector;
        let labels = match selector {
            Selector::Pod(name) => {
                return self
                    .reactor
                    .get(ctx.namespace, "v1", "Pod", name)
                    .await
                    .map(|pod| vec![pod])
                    .map_err(|e| {
                        let summary = format!("pod {name} cannot be read");
                        LogNotYet {
                            detail: format!("{summary}: {e:#}"),
                            summary,
                        }
                        .into()
                    });
            }
            Selector::Workload {
                api_version,
                kind,
                name,
            } => {
                let workload = self
                    .reactor
                    .get(ctx.namespace, api_version, kind, name)
                    .await
                    .map_err(|e| {
                        let summary = format!("{} cannot be read", selector.describe());
                        anyhow::Error::from(LogNotYet {
                            detail: format!("{summary}: {e:#}"),
                            summary,
                        })
                    })?;
                crate::log::workload_labels(&workload, &selector.describe())
                    .map_err(anyhow::Error::msg)?
            }
            Selector::Labels(labels) => labels.clone(),
        };
        self.reactor
            .list(
                ctx.namespace,
                "v1",
                "Pod",
                Some(&crate::log::label_selector(&labels)),
            )
            .await
    }

    /// Keeps an `http:` check getting its answer for `window`, after it first did.
    #[expect(
        clippy::too_many_arguments,
        reason = "hold_check's parameters, with the request in place of the command"
    )]
    async fn hold_http(
        &self,
        task_id: &str,
        call: &HttpCall,
        line: &str,
        window: Duration,
        deadline: Instant,
        step_started: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let what = call.request.describe();
        let _ = ctx.event_tx.send(Event::Holding {
            task_id: task_id.to_string(),
            what: what.clone(),
            window,
        });
        let answered = std::sync::Mutex::new(Vec::new());
        let outcome = hold_for(
            window,
            deadline,
            ctx.opts.poll_interval,
            &format!("sending '{what}'"),
            || async {
                match self
                    .http_attempt(task_id, call, None, deadline, &answered, ctx)
                    .await
                {
                    Ok(_) => Ok(()),
                    Err(e) => Err(anyhow::anyhow!(http_failure(&e))),
                }
            },
        )
        .await;
        match outcome {
            Ok(()) => {
                let _ = ctx.event_tx.send(Event::Held {
                    task_id: task_id.to_string(),
                    what,
                    window,
                });
                Ok(())
            }
            Err(_) if crate::interrupt::is_interrupted() => {
                Err(Interrupted(format!("interrupted while holding '{what}'")).into())
            }
            Err(e) => {
                let answered = answered
                    .into_inner()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for event in answered {
                    let _ = ctx.event_tx.send(event);
                }
                let error = self
                    .report_check_failed(task_id, line.to_string(), &e, step_started, ("", ""), ctx)
                    .await;
                anyhow::bail!("{error}")
            }
        }
    }

    /// One attempt: the control, if there is one, then the request. Fails with an [`HttpNotYet`]
    /// for an attempt worth repeating, and with anything else for one that could not be made.
    async fn http_attempt(
        &self,
        task_id: &str,
        call: &HttpCall,
        refusal: Option<&Refusal>,
        deadline: Instant,
        answered: &std::sync::Mutex<Vec<Event>>,
        ctx: &RunContext<'_>,
    ) -> Result<HttpVerdict> {
        answered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        if let Some(control) = &call.control {
            let exchange = self.send_http(control, deadline, ctx).await?;
            answered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(http_answered(task_id, true, control, &exchange));
            if let Err(not_yet) = response_verdict(control, &exchange, ctx) {
                return Err(HttpNotYet {
                    summary: format!("control {}", not_yet.summary),
                    detail: format!(
                        "the control, which has to get its answer before the request means \
                         anything, did not: {}",
                        not_yet.detail
                    ),
                    otherwise: None,
                }
                .into());
            }
        }

        let request = &call.request;
        let exchange = self.send_http(request, deadline, ctx).await?;
        answered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(http_answered(task_id, false, request, &exchange));
        let Some(refusal) = refusal else {
            return response_verdict(request, &exchange, ctx)
                .map(|()| HttpVerdict::Passed { rejected_as: None })
                .map_err(Into::into);
        };
        match exchange {
            crate::http::Exchange::Answered(answer) => {
                Ok(HttpVerdict::Accepted(format!("HTTP {}", answer.status)))
            }
            crate::http::Exchange::NoAnswer {
                failure: Some(failure),
                ..
            } if crate::http::refusal_names(refusal, &failure) => Ok(HttpVerdict::Passed {
                rejected_as: Some(failure.name()),
            }),
            crate::http::Exchange::NoAnswer { failure, raw } => {
                let how = crate::http::no_answer(failure.as_ref(), &raw);
                Err(HttpNotYet {
                    summary: format!(
                        "failed without {}: {}",
                        refusal.describe(),
                        failure
                            .as_ref()
                            .map_or_else(|| raw.clone(), crate::http::Transport::name)
                    ),
                    detail: format!(
                        "{} got no answer, but not with {}: {how}",
                        request.describe(),
                        refusal.describe()
                    ),
                    otherwise: Some(how),
                }
                .into())
            }
        }
    }

    /// Sends one request from its pod, its credentials read first.
    async fn send_http(
        &self,
        request: &crate::http::Request,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<crate::http::Exchange> {
        let auth = self.resolve_auth(request.auth.as_ref(), ctx).await?;
        let call = crate::http::curl::call(request, auth.as_ref(), ctx.namespace);
        let output = self
            .reactor
            .run_command(
                &call.line,
                ctx.case_dir,
                Stdin::Text(call.config),
                Some(deadline),
            )
            .await?;
        let exchange = crate::http::curl::read(&output, request.is_https())
            .map_err(|why| anyhow::anyhow!("{}: {why}", request.describe()))?;
        if let Some(probe) = crate::http::curl::tls_probe(request, &exchange, ctx.namespace) {
            let probed = self
                .reactor
                .run_command(&probe, ctx.case_dir, Stdin::Closed, Some(deadline))
                .await?;
            if crate::http::curl::speaks_tls(&probed)
                && let crate::http::Exchange::NoAnswer { raw, .. } = exchange
            {
                return Ok(crate::http::Exchange::NoAnswer {
                    failure: Some(crate::http::Transport::TlsOnly),
                    raw,
                });
            }
        }
        Ok(exchange)
    }

    /// A request's credentials, read for this attempt: a Secret can be created or rotated while a
    /// check waits. A value read from a Secret is replaced in everything jig prints from then on.
    async fn resolve_auth(
        &self,
        auth: Option<&crate::http::Auth>,
        ctx: &RunContext<'_>,
    ) -> Result<Option<crate::http::ResolvedAuth>> {
        use crate::http::{Auth, ResolvedAuth};
        Ok(match auth {
            None => None,
            Some(Auth::Basic { user, password }) => Some(ResolvedAuth::Basic {
                user: user.clone(),
                password: self.credential(password, ctx).await?,
            }),
            Some(Auth::Bearer(token)) => {
                Some(ResolvedAuth::Bearer(self.credential(token, ctx).await?))
            }
        })
    }

    async fn credential(
        &self,
        credential: &crate::http::Credential,
        ctx: &RunContext<'_>,
    ) -> Result<String> {
        use crate::http::Credential;
        match credential {
            Credential::Text(text) => Ok(text.clone()),
            Credential::Bound(name) => ctx
                .bound
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(name)
                .map(|bound| bound.value.clone())
                .ok_or_else(|| anyhow::anyhow!("'{name}' has not been bound")),
            Credential::Secret { name, key } => {
                let secret = self
                    .reactor
                    .get(ctx.namespace, "v1", "Secret", name)
                    .await
                    .with_context(|| format!("could not read Secret '{name}'"))?;
                let Some(encoded) = secret.get("data").and_then(|data| data.get(key.as_str()))
                else {
                    anyhow::bail!("Secret '{name}' has no key '{key}'");
                };
                let decoded: k8s_openapi::ByteString = yaml_serde::from_value(encoded.clone())
                    .with_context(|| format!("Secret '{name}', key '{key}' is not base64"))?;
                let value = String::from_utf8(decoded.0)
                    .with_context(|| format!("Secret '{name}', key '{key}' is not text"))?;
                // A shorter value occurs in ordinary output, where replacing it gives it away, as
                // for a secret `bind:`.
                if value.trim().chars().count() >= MIN_SECRET_CHARS {
                    ctx.event_tx.add_secret(&format!("{name}/{key}"), &value);
                    let trimmed = value.trim();
                    if trimmed != value {
                        ctx.event_tx.add_secret(&format!("{name}/{key}"), trimmed);
                    }
                }
                Ok(value)
            }
        }
    }
}

/// An `http:` step's request and its control, rendered and checked.
/// The pod UID and restart count each container had when a `log:` step first read it, by pod and
/// container.
type SeenContainers = HashMap<(String, String), (String, u64)>;

enum LogOutcome {
    Passed,
    /// Fails the step at once, with why.
    Broken(String),
}

/// A `log:` read worth repeating.
#[derive(Debug)]
struct LogNotYet {
    /// For `not yet:`, without an excerpt that changes with every line the container writes.
    summary: String,
    /// The failure if the deadline passes, with the end of each log.
    detail: String,
}

impl std::fmt::Display for LogNotYet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.summary)
    }
}

impl std::error::Error for LogNotYet {}

/// A `log:` read's failure in full: a [`LogNotYet`]'s detail, or the error.
fn log_failure(error: &anyhow::Error) -> String {
    match error.downcast_ref::<LogNotYet>() {
        Some(not_yet) => not_yet.detail.clone(),
        None => format!("{error:#}"),
    }
}

struct HttpCall {
    request: crate::http::Request,
    control: Option<crate::http::Request>,
}

fn resolve_http(http: &crate::http::HttpStep, ctx: &RunContext<'_>) -> Result<HttpCall> {
    let parse = |value: &yaml_serde::Value, what: &str| -> Result<crate::http::Request> {
        let rendered = crate::http::render(value, ctx.renderer)
            .with_context(|| format!("failed to render the {what}"))?;
        crate::http::Request::parse(&rendered, crate::http::Stage::Sent)
            .map_err(|why| anyhow::anyhow!("the {what}: {why}"))
    };
    Ok(HttpCall {
        request: parse(&http.request, "request")?,
        control: http
            .control
            .as_ref()
            .map(|control| parse(control, "control"))
            .transpose()?,
    })
}

/// How an attempt of an `http:` step that is not worth repeating came out.
enum HttpVerdict {
    /// The answer matched, or with `rejected:` the request got no answer, the way it names.
    Passed { rejected_as: Option<String> },
    /// An answer, `HTTP <status>`, where `rejected:` expected none.
    Accepted(String),
}

enum HttpOutcome {
    Done(HttpVerdict),
    /// The attempt failed with the error, after the Job had failed.
    JobFailed(FailedJob, anyhow::Error),
}

/// Why an attempt of an `http:` step did not pass, which the next one may.
#[derive(Debug)]
struct HttpNotYet {
    /// One line, for `not yet:` and the live view.
    summary: String,
    /// The whole of it, a response's diff included, for the step's failure.
    detail: String,
    /// With `rejected:`, how the request failed instead.
    otherwise: Option<String>,
}

impl std::fmt::Display for HttpNotYet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.summary)
    }
}

impl std::error::Error for HttpNotYet {}

/// An attempt's failure in full: an [`HttpNotYet`]'s detail, or the error.
fn http_failure(error: &anyhow::Error) -> String {
    match error.downcast_ref::<HttpNotYet>() {
        Some(not_yet) => not_yet.detail.clone(),
        None => format!("{error:#}"),
    }
}

fn http_answered(
    task_id: &str,
    control: bool,
    request: &crate::http::Request,
    exchange: &crate::http::Exchange,
) -> Event {
    use crate::{events::HttpAnswer, http::Exchange};
    Event::HttpAnswered {
        task_id: task_id.to_string(),
        control,
        method: request.method.clone(),
        url: request.url.clone(),
        answer: match exchange {
            Exchange::Answered(answer) => HttpAnswer::Status {
                code: answer.status,
                body: crate::http::body_preview(&answer.body),
            },
            Exchange::NoAnswer { failure, raw } => HttpAnswer::NoAnswer {
                failure: failure.as_ref().map(crate::http::Transport::name),
                raw: raw.clone(),
            },
        },
    }
}

/// Whether `exchange` is the answer `request.response` declares.
fn response_verdict(
    request: &crate::http::Request,
    exchange: &crate::http::Exchange,
    ctx: &RunContext<'_>,
) -> std::result::Result<(), HttpNotYet> {
    use crate::http::Exchange;
    let short = format!("{} {}", request.method, request.url);
    let answer = match exchange {
        Exchange::Answered(answer) => answer,
        Exchange::NoAnswer { failure, raw } => {
            return Err(HttpNotYet {
                summary: format!("{short}: {}", crate::http::summary(exchange)),
                detail: format!(
                    "{} got no answer: {}",
                    request.describe(),
                    crate::http::no_answer(failure.as_ref(), raw)
                ),
                otherwise: None,
            });
        }
    };
    let Some(expected) = &request.response else {
        return Ok(());
    };
    let Err(diff) = crate::assertion::match_fields(expected, &answer.as_value()) else {
        return Ok(());
    };
    let diff = redact_diff(diff, ctx.event_tx);
    let mut detail =
        crate::assertion::render_titled_diff(&format!("Response to {}", request.describe()), &diff);
    if !diff.mismatches.iter().any(|mismatch| {
        mismatch
            .segments
            .first()
            .is_some_and(|first| first == "body")
    }) {
        let _ = writeln!(
            detail,
            "  body: {}",
            ctx.event_tx.redact(&crate::http::body_preview(
                &answer.body.split_whitespace().collect::<Vec<_>>().join(" ")
            ))
        );
    }
    Err(HttpNotYet {
        summary: format!("{short}: {}", crate::assertion::summarise_mismatches(&diff)),
        detail: detail.trim_end().to_string(),
        otherwise: None,
    })
}

/// `exited with code N`, and the last line the command wrote to stderr, which is where a script
/// says what went wrong. The command's whole output travels in the step's failure event, so an
/// error never repeats it.
fn exited(output: &CommandOutput) -> String {
    // `kubectl exec` closes with this line, which repeats the exit code. A Java client closes with
    // its stack trace, whose frames say where it failed and not why.
    let reason = crate::output::sanitize(&output.stderr)
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with("command terminated with exit code ")
                && !is_java_stack_frame(line)
        })
        .map(str::to_string);
    match reason {
        Some(reason) => format!("exited with code {}: {reason}", output.exit_code),
        None => format!("exited with code {}", output.exit_code),
    }
}

/// `at org.apache.hadoop.fs.FsShell.main(FsShell.java:390)` or `... 12 more`, already trimmed.
fn is_java_stack_frame(line: &str) -> bool {
    let frame = line.starts_with("at ") && line.ends_with(')');
    let elided = line.starts_with("... ") && line.ends_with(" more");
    frame || elided
}

/// The values bound by the tasks `task` needs, directly or through another task, in name
/// order. Each says whether the task reads it: in its scenario entry, or in a file one of its
/// `manifests:` or `helm:` steps names.
///
/// A value it reads from a task that was skipped is `Missing`. One it does not read is not,
/// since a skipped task does not skip its dependents.
fn carried_values(
    task: &crate::config::Task,
    scenario: &Scenario,
    ctx: &RunContext<'_>,
) -> Vec<Carried> {
    let needed = scenario.needed_tasks(&task.id);
    let sites = scenario.bind_sites();
    if !sites.values().any(|site| needed.contains(site.task)) {
        return Vec::new();
    }
    let reads = task_reads(task, ctx);
    let bound = ctx.bound.lock().expect("the lock must not be poisoned");
    let mut names: Vec<&&str> = sites.keys().collect();
    names.sort();
    let mut carried = Vec::new();
    for name in names {
        let site = &sites[*name];
        if !needed.contains(site.task) {
            continue;
        }
        let is_read = reads.contains(*name);
        match bound.get(*name) {
            Some(value) => carried.push(Carried::Value {
                name: name.to_string(),
                bound: value.clone(),
                is_read,
            }),
            None if is_read => carried.push(Carried::Missing {
                name: name.to_string(),
                from_task: site.task.to_string(),
            }),
            None => {}
        }
    }
    carried
}

/// A value bound by a task that the task being started needs.
enum Carried {
    Value {
        name: String,
        bound: BoundValue,
        /// Whether the task's templates read it, which is when its use is announced.
        is_read: bool,
    },
    /// Read, and bound by a task that was skipped.
    Missing { name: String, from_task: String },
}

/// The names `task` reads as `vars.<name>`: in its scenario entry, and in the files its
/// `manifests:` and `helm:` steps name. A file path that does not render or a file that cannot be
/// read is skipped, since the step reports it.
fn task_reads(
    task: &crate::config::Task,
    ctx: &RunContext<'_>,
) -> std::collections::BTreeSet<String> {
    let mut texts: Vec<String> = task.if_condition.iter().cloned().collect();
    for var in task.vars.values() {
        texts.extend([
            var.api_version.clone(),
            var.kind.clone(),
            var.name.clone(),
            var.field.clone(),
        ]);
    }
    for step in &task.steps {
        texts.extend(step.templates());
        texts.extend(
            step.bound_reads()
                .into_iter()
                .map(|name| format!("vars.{name}")),
        );
        let file = match step {
            Step::Manifests(step) => Some(&step.path),
            Step::Helm(step) => step.values.as_ref(),
            _ => None,
        };
        if let Some(path) = file.and_then(|path| ctx.renderer.render_string(path).ok())
            && let Ok(text) = std::fs::read_to_string(ctx.case_dir.join(path))
        {
            texts.push(text);
        }
    }
    texts
        .iter()
        .flat_map(|text| crate::config::template_reads(text))
        .collect()
}

/// The shortest value a secret binding takes.
const MIN_SECRET_CHARS: usize = 8;

/// Binds a passing command's stdout, less one trailing newline, to each of `bind`'s names, and
/// registers a secret with the event sink. Sends nothing, so the caller can send the command's
/// own output first. The error completes "command '...' ".
fn bind_output(
    task_id: &str,
    bind: &[Bind],
    stdout: &str,
    ctx: &RunContext<'_>,
) -> std::result::Result<(), String> {
    if bind.is_empty() {
        return Ok(());
    }
    let value = stdout
        .strip_suffix('\n')
        .map_or(stdout, |value| value.strip_suffix('\r').unwrap_or(value));
    if value.is_empty() {
        let names: Vec<&str> = bind.iter().map(|bind| bind.name.as_str()).collect();
        return Err(format!(
            "exited 0 and printed nothing on stdout, so '{}' has no value to bind",
            names.join("', '")
        ));
    }
    if let Some(secret) = bind.iter().find(|bind| bind.secret)
        && value.contains('\n')
    {
        return Err(format!(
            "printed more than one line on stdout, and secret '{}' takes one, so that a later \
             output holding only part of it is not printed",
            secret.name
        ));
    }
    if let Some(secret) = bind.iter().find(|bind| bind.secret)
        && value.trim().chars().count() < MIN_SECRET_CHARS
    {
        return Err(format!(
            "printed a value shorter than {MIN_SECRET_CHARS} characters, and secret '{}' takes a \
             longer one, since a value that short occurs in ordinary output, where replacing it \
             gives it away",
            secret.name
        ));
    }
    let mut bound = ctx
        .bound
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for bind in bind {
        if bind.secret {
            ctx.event_tx.add_secret(&bind.name, value);
            // A later command prints the token, not the padding around it.
            let trimmed = value.trim();
            if trimmed != value && !trimmed.is_empty() {
                ctx.event_tx.add_secret(&bind.name, trimmed);
            }
        }
        bound.insert(
            bind.name.clone(),
            BoundValue {
                task_id: task_id.to_string(),
                value: value.to_string(),
                secret: bind.secret,
            },
        );
    }
    Ok(())
}

/// What a failed `run:` or `check:` step reports as its stdout. A step binding a secret prints
/// the secret, and a failed step bound nothing, so redaction does not cover it.
fn failed_stdout(stdout: String, bind: &[Bind], ctx: &RunContext<'_>) -> String {
    match bind.iter().find(|bind| bind.secret) {
        Some(secret) if !stdout.is_empty() => {
            treat_as_secret(&stdout, bind, ctx);
            format!("<withheld: secret {}>", secret.name)
        }
        _ => stdout,
    }
}

/// Registers each line of a secret binding command's stdout that is long enough to be the secret,
/// whether or not the attempt passed, before any event about the attempt is sent: a traced script
/// repeats it on stderr, which is also the error, and a pod log in the dump can quote it.
fn treat_as_secret(stdout: &str, bind: &[Bind], ctx: &RunContext<'_>) {
    let Some(secret) = bind.iter().find(|bind| bind.secret) else {
        return;
    };
    for line in stdout.lines().map(str::trim) {
        if line.chars().count() >= MIN_SECRET_CHARS {
            ctx.event_tx.add_secret(&secret.name, line);
        }
    }
}

/// Replaces each secret in what a failed assertion shows of the object, before the summary clips
/// a value to a prefix the sink would no longer recognise.
fn redact_diff(mut diff: FieldDiff, sink: &EventSink) -> FieldDiff {
    if !sink.has_secrets() {
        return diff;
    }
    for mismatch in &mut diff.mismatches {
        for segment in &mut mismatch.segments {
            *segment = sink.redact(segment);
        }
        mismatch.expected = sink.redact(&mismatch.expected);
        mismatch.actual = sink.redact(&mismatch.actual);
        for block in [&mut mismatch.expected_block, &mut mismatch.actual_block]
            .into_iter()
            .flatten()
        {
            *block = sink.redact(block);
        }
    }
    diff
}

/// Sends a `ValueBound` for each of `bind`'s names, once [`bind_output`] bound them.
fn announce_bound(task_id: &str, bind: &[Bind], ctx: &RunContext<'_>) {
    let bound = ctx.bound.lock().expect("the lock must not be poisoned");
    for bind in bind {
        if let Some(value) = bound.get(&bind.name) {
            let _ = ctx.event_tx.send(Event::ValueBound {
                task_id: task_id.to_string(),
                name: bind.name.clone(),
                value: (!value.secret).then(|| value.value.clone()),
            });
        }
    }
}

/// Says that a `run:` or `check:` step's command has to be refused, under its started line.
fn expect_rejection(
    task_id: &str,
    verb: &str,
    described: &str,
    refusal: &Refusal,
    ctx: &RunContext<'_>,
) {
    let _ = ctx.event_tx.send(Event::RejectionExpected {
        task_id: task_id.to_string(),
        request: format!("{verb} {}", crate::output::command_headline(described)),
        expected: refusal.clone(),
    });
}

/// The first line of a command's stdout, then its stderr, that has the refusal's text.
///
/// Line by line, as `grep --fixed-strings` reads its input, so a text never matches across the
/// boundary of the two streams.
fn refusal_line(refusal: &Refusal, output: &CommandOutput) -> Option<String> {
    output
        .stdout
        .lines()
        .chain(output.stderr.lines())
        .find(|line| refusal.found_in(line))
        .map(|line| crate::output::sanitize(line.trim()))
}

/// Turns how a command a `rejected:` step ran exited into the step's result, and says so.
///
/// Only for a command that exited: one the deadline ended is not a refusal. The error completes
/// "command '...' ".
fn command_verdict(
    task_id: &str,
    refusal: &Refusal,
    output: &CommandOutput,
    ctx: &RunContext<'_>,
) -> std::result::Result<(), String> {
    let answered = |outcome, message: Option<String>| {
        let _ = ctx.event_tx.send(Event::RejectionAnswered {
            task_id: task_id.to_string(),
            object: None,
            outcome,
            message,
        });
    };
    if output.exit_code == 0 {
        answered(RejectionOutcome::Accepted, None);
        return Err(format!(
            "exited 0, so what it sent got through, where a rejection with {} was expected",
            refusal.describe()
        ));
    }
    if let Some(line) = refusal_line(refusal, output) {
        answered(RejectionOutcome::Rejected, Some(line));
        return Ok(());
    }
    let how = exited(output);
    answered(RejectionOutcome::RejectedOtherwise, Some(how.clone()));
    Err(format!(
        "failed, but not with {}: {how}",
        refusal.describe()
    ))
}

/// A step's cancellation: what it waited for, and what was still wrong with it.
fn interrupted_waiting(what: &str, last_seen: Option<&str>) -> anyhow::Error {
    let reason = match last_seen {
        Some(detail) => format!("interrupted while waiting for {what}: {detail}"),
        None => format!("interrupted while waiting for {what}"),
    };
    Interrupted(reason).into()
}

fn lock_operators<'a>(ctx: &RunContext<'a>) -> std::sync::MutexGuard<'a, OperatorsState> {
    ctx.operators.lock().expect("the lock must not be poisoned")
}

/// What [`Runner::tear_down`] did.
struct Teardown {
    elapsed: Duration,
    failed: bool,
    /// The message of an API group failing discovery, when that is what held the namespace.
    discovery_failure: Option<String>,
    /// Whether it removed operators the case installed.
    operators_removed: bool,
}

/// What a run applied, in order, so teardown can delete in reverse.
///
/// Records only what jig itself applied. Resources created inside a `run:` step and
/// operator-created children are not here, which is why teardown keeps its discovery sweep.
///
/// Each resource with the namespace it was applied in. A release and the operators have none and
/// belong to the run's own namespace's teardown.
#[derive(Default)]
struct AppliedLog(std::sync::Mutex<Vec<(Option<String>, Applied)>>);

impl AppliedLog {
    /// A helm release, recorded in the same log as applied resources so teardown removes it at its
    /// reverse position. That ordering is the point: a chart installed before a CR that depends on
    /// it has to be uninstalled after that CR is gone.
    fn record_release(&self, release: &str) {
        self.0
            .lock()
            .expect("the lock must not be poisoned")
            .push((None, Applied::Release(release.to_string())));
    }

    fn record(&self, namespace: &str, resource: &yaml_serde::Value) {
        let Ok(crate::manifest::ObjectId {
            api_version,
            kind,
            name,
        }) = crate::manifest::object_id(resource, "resource")
        else {
            // apply() would have rejected it; nothing to record.
            return;
        };

        self.0.lock().expect("the lock must not be poisoned").push((
            Some(namespace.to_string()),
            Applied::Resource(ResourceRef {
                kind: KindRef::new(api_version, kind),
                name: name.to_string(),
            }),
        ));
    }

    /// Recorded before stackablectl runs, as a helm release is, since an install that fails
    /// partway has still installed something.
    fn record_operators(&self, operators: &[String]) {
        self.0
            .lock()
            .expect("the lock must not be poisoned")
            .push((None, Applied::Operators(operators.to_vec())));
    }

    /// What the case's `operators:` installed, empty when it installed nothing.
    fn operators(&self) -> Vec<String> {
        self.0
            .lock()
            .expect("the lock must not be poisoned")
            .iter()
            .find_map(|(_, item)| match item {
                Applied::Operators(operators) => Some(operators.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Whether any object was applied. A helm release does not count: it is recorded before the
    /// install, so it is there even when the install created nothing.
    fn has_resources(&self) -> bool {
        self.0
            .lock()
            .expect("the lock must not be poisoned")
            .iter()
            .any(|(_, item)| matches!(item, Applied::Resource(_)))
    }

    /// What `namespace`'s teardown removes, in apply order. `run_namespace` also gets the releases
    /// and the operators.
    fn in_apply_order(&self, namespace: &str, run_namespace: &str) -> Vec<Applied> {
        self.0
            .lock()
            .expect("the lock must not be poisoned")
            .iter()
            .filter(|(applied_in, _)| match applied_in {
                Some(applied_in) => applied_in == namespace,
                None => namespace == run_namespace,
            })
            .map(|(_, item)| item.clone())
            .collect()
    }
}

/// The `helm upgrade --install` line for a step.
///
/// Always `upgrade --install`. `--values -` reads the rendered values from stdin, so nothing is
/// written to disk.
pub fn helm_command(
    step: &crate::config::HelmStep,
    namespace: &str,
    renderer: &TemplateRenderer,
) -> Result<String> {
    let mut parts = vec![
        "helm".to_string(),
        "upgrade".to_string(),
        crate::reactor::shell_quote(&renderer.render_string(&step.release)?),
        crate::reactor::shell_quote(&renderer.render_string(&step.chart)?),
        "--install".to_string(),
        "--namespace".to_string(),
        crate::reactor::shell_quote(namespace),
    ];

    if let Some(repo) = &step.repo {
        parts.push("--repo".to_string());
        parts.push(crate::reactor::shell_quote(&renderer.render_string(repo)?));
    }
    if let Some(version) = &step.version {
        parts.push("--version".to_string());
        parts.push(crate::reactor::shell_quote(
            &renderer.render_string(version)?,
        ));
    }
    if step.values.is_some() {
        parts.push("--values".to_string());
        parts.push("-".to_string());
    }

    Ok(parts.join(" "))
}

/// `metadata.name`, or empty for an object the API server returned without one.
fn object_name(object: &yaml_serde::Value) -> String {
    object
        .get("metadata")
        .and_then(|m| m.get("name"))
        .and_then(yaml_serde::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The name, and for an object being deleted its `deletionTimestamp`, since a terminating object
/// still counts and is otherwise indistinguishable from one nobody deleted.
fn listed_name(object: &yaml_serde::Value) -> String {
    let name = object_name(object);
    match object
        .get("metadata")
        .and_then(|m| m.get("deletionTimestamp"))
        .and_then(yaml_serde::Value::as_str)
    {
        Some(at) => format!("{name} (terminating, deletionTimestamp {at})"),
        None => name,
    }
}

/// A bound value reaches a template as text, so a port number and a hostname read the same way.
fn format_scalar(value: &yaml_serde::Value) -> String {
    match value {
        yaml_serde::Value::String(s) => s.clone(),
        yaml_serde::Value::Number(n) => n.to_string(),
        yaml_serde::Value::Bool(b) => b.to_string(),
        other => yaml_serde::to_string(other)
            .unwrap_or_default()
            .trim_end()
            .to_string(),
    }
}

/// The one document a `manifests:` step with `rejected:` applies, or why its file is not that.
pub(crate) fn rejected_document<'a>(
    path: &str,
    docs: &'a [ManifestDocument],
) -> std::result::Result<&'a yaml_serde::Value, String> {
    match docs {
        [ManifestDocument::Apply(document)] => Ok(document),
        _ if docs
            .iter()
            .any(|doc| matches!(doc, ManifestDocument::Assert(_))) =>
        {
            Err(format!(
                "{path} has an assertion, and with 'rejected' there is no object to assert on"
            ))
        }
        _ => Err(format!(
            "{path} has {} documents, and 'rejected' takes exactly one, so the refusal says which \
             object it is about",
            docs.len()
        )),
    }
}

/// Turns the API server's answer to a request a `rejected:` step sent into the step's result.
///
/// Only a [`Refused`] answer is a verdict. Any other error, such as a timeout or a kind the cluster
/// does not serve, fails the step as it would without `rejected:`.
fn rejection_verdict(
    task_id: &str,
    object: &str,
    refusal: &Refusal,
    answer: Result<()>,
    ctx: &RunContext<'_>,
) -> Result<()> {
    let answered = |outcome, message: Option<String>| {
        let _ = ctx.event_tx.send(Event::RejectionAnswered {
            task_id: task_id.to_string(),
            object: Some(object.to_string()),
            outcome,
            message,
        });
    };
    let error = match answer {
        Ok(()) => {
            answered(RejectionOutcome::Accepted, None);
            anyhow::bail!(
                "{object} was accepted, where a rejection with {} was expected",
                refusal.describe()
            );
        }
        Err(error) => error,
    };
    let Some(refused) = error.downcast_ref::<Refused>() else {
        return Err(error);
    };
    if refusal.found_in(&refused.message) {
        answered(RejectionOutcome::Rejected, Some(refused.message.clone()));
        return Ok(());
    }
    answered(
        RejectionOutcome::RejectedOtherwise,
        Some(refused.message.clone()),
    );
    anyhow::bail!(
        "{object} was rejected, but not with {}:\n{} {}: {}",
        refusal.describe(),
        refused.code,
        refused.reason,
        refused.message
    )
}

/// Why a `manifests:` step whose file renders to no document fails rather than passing.
pub(crate) fn no_documents(path: &str) -> String {
    format!("{path} has no documents, so the step would apply and assert nothing")
}

/// How one attempt of a `check:` ended, when it ends the polling.
enum CheckAttempt {
    Done(CommandOutput),
    /// The attempt failed with the error, after the Job had failed.
    JobFailed(FailedJob, anyhow::Error),
}

/// Which Job failed: a Job deleted and created again under the same name is another Job.
type FailedJobKey = (String, String);

/// A Job whose `Failed` condition is true. The Job controller sets it once it has given up, at
/// `backoffLimit`, `activeDeadlineSeconds` or a pod failure policy, and starts no pod after it.
/// A failed pod the Job retries sets no condition.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FailedJob {
    name: String,
    uid: String,
    reason: String,
    message: String,
}

impl FailedJob {
    fn key(&self) -> FailedJobKey {
        (self.name.clone(), self.uid.clone())
    }
}

impl std::fmt::Display for FailedJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Job/{} has failed: {}", self.name, self.reason)?;
        if !self.message.is_empty() {
            write!(f, ": {}", self.message)?;
        }
        Ok(())
    }
}

/// The name of the Job in `namespace` that `spec` asserts on by name, if it asserts on one.
fn asserted_job<'a>(spec: &'a crate::manifest::AssertionSpec, namespace: &str) -> Option<&'a str> {
    let Claim::Match { name } = &spec.claim else {
        return None;
    };
    let is_job = spec.api_version == "batch/v1" && spec.kind == "Job";
    let in_namespace = spec.namespace.as_deref().is_none_or(|ns| ns == namespace);
    (is_job && in_namespace).then_some(name.as_str())
}

/// The Jobs in `jobs` whose `Failed` condition is true.
fn failed_jobs(jobs: &[yaml_serde::Value]) -> Vec<FailedJob> {
    let text = |value: &yaml_serde::Value| value.as_str().unwrap_or_default().to_string();
    jobs.iter()
        .filter_map(|job| {
            let conditions = job["status"]["conditions"].as_sequence()?;
            let failed = conditions.iter().find(|c| {
                c["type"].as_str() == Some("Failed") && c["status"].as_str() == Some("True")
            })?;
            Some(FailedJob {
                name: text(&job["metadata"]["name"]),
                uid: text(&job["metadata"]["uid"]),
                reason: text(&failed["reason"]),
                message: text(&failed["message"]),
            })
        })
        .collect()
}

/// How polling one assertion of a manifests step ended.
enum PollOutcome {
    Matched,
    /// The assertion's summary line. Its diff has been reported already.
    Failed(String),
    /// `Failed`, before the deadline, because a pod's image does not exist or a Job failed.
    /// `stopped` says so.
    StoppedEarly {
        stopped: String,
        summary: String,
    },
    Interrupted(anyhow::Error),
}

/// The step's error for the assertions in `path` that never matched, named rather than counted:
/// the report replays each diff above this line, and the names are what tie this summary to them.
///
/// `stopped`, why the wait ended early, comes first, because the end-of-run list shows a failure's
/// first line only.
fn never_matched(path: &str, failures: &[String], stopped: Option<&str>) -> anyhow::Error {
    let stopped = stopped
        .map(|stopped| format!("{stopped}\n"))
        .unwrap_or_default();
    if let [failure] = failures {
        return anyhow::anyhow!("{stopped}{failure}");
    }
    // Each failure may itself be several lines, so every line is indented rather than only the
    // first — otherwise a nested field list sits at the same level as the assertion it belongs to.
    let indented: Vec<String> = failures
        .iter()
        .map(|failure| {
            failure
                .lines()
                .map(|line| format!("    {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect();
    anyhow::anyhow!(
        "{stopped}{} assertions in {path} never matched:\n{}",
        failures.len(),
        indented.join("\n")
    )
}

/// How a task ended. A task that fails never returns an error to `run_scenario`, because the
/// namespace exists by then and returning one would skip teardown.
enum TaskVerdict {
    Passed,
    /// Its `if:` is false. Its dependents still run.
    Skipped,
    Failed(anyhow::Error),
    /// Stopped by an interrupt, which is not the task's verdict.
    Cancelled(anyhow::Error),
}

impl TaskVerdict {
    /// Decided by the error rather than the flag, so a step that failed before the signal, and
    /// returns that failure, fails its task.
    fn of_error(error: anyhow::Error) -> Self {
        if error.is::<Interrupted>() {
            Self::Cancelled(error)
        } else {
            Self::Failed(error)
        }
    }
}

/// Reports what a wait is still waiting for as the running step's detail, once per change.
fn waiting<'a>(task_id: &'a str, ctx: &'a RunContext<'_>) -> impl FnMut(&anyhow::Error) + 'a {
    let mut last = String::new();
    move |error| {
        let detail = format!("{error:#}");
        if detail != last {
            let _ = ctx.event_tx.send(Event::AssertionRetrying {
                task_id: task_id.to_string(),
                detail: detail.clone(),
            });
            last = detail;
        }
    }
}

/// Marks `task_id` failed, which skips its dependents, and reports both. A task already reported
/// as skipped, by its own `if:` or an earlier failure, is not reported again.
fn fail_task(
    dag: &mut TaskDag,
    scenario: &Scenario,
    reported_skips: &mut std::collections::HashSet<String>,
    event_tx: &EventSink,
    task_id: &str,
    error: &anyhow::Error,
) {
    dag.mark_failed(task_id);
    let _ = event_tx.send(Event::TaskFailed {
        task_id: task_id.to_string(),
        error: format!("{error:#}"),
    });
    for task in &scenario.tasks {
        if dag.is_skipped(&task.id) && reported_skips.insert(task.id.clone()) {
            let _ = event_tx.send(Event::TaskSkipped {
                task_id: task.id.clone(),
                reason: format!("dependency '{task_id}' failed"),
            });
        }
    }
}

/// Every line of `text` indented by two spaces, so it reads as belonging to the line above it.
fn indent(text: &str) -> String {
    text.lines()
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A delete target finds an owner among an object's ownerReferences by `kind` and `name`, which
/// parsing requires on every entry. The schema keys the list by `uid`, which a test cannot know.
fn owner_reference_keys() -> crate::assertion::ListKeys {
    crate::assertion::ListKeys::from([(
        "metadata.ownerReferences".to_string(),
        vec!["kind".to_string(), "name".to_string()],
    )])
}

/// A step never outlives its task: an explicit per-step timeout can only shorten the window.
fn step_deadline(task_deadline: Instant, step_timeout: Option<Duration>) -> Instant {
    match step_timeout {
        Some(timeout) => task_deadline.min(Instant::now() + timeout),
        None => task_deadline,
    }
}

/// The labels a `jig.yaml` declares for the generated namespace, with conditions evaluated.
///
/// The condition is the same expression language as a task's `if:`, with the same renderer, facts
/// and dimensions.
fn declared_namespace_labels(
    config: &crate::config::NamespaceConfig,
    renderer: &TemplateRenderer,
) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for label in &config.labels {
        if let Some(condition) = &label.if_condition {
            let holds = renderer.evaluate_condition(condition).with_context(|| {
                format!(
                    "failed to evaluate if condition for namespace label '{}'",
                    label.name
                )
            })?;
            if !holds {
                continue;
            }
        }

        let value = renderer
            .render_string(&label.value)
            .with_context(|| format!("failed to render namespace label '{}'", label.name))?;
        out.push((label.name.clone(), value));
    }
    Ok(out)
}

/// Append an ownerReference to the run's namespace under `metadata.ownerReferences`.
///
/// Appended, not set: an object that declares its own owner keeps it. `controller` and
/// `blockOwnerDeletion` are false — a true `blockOwnerDeletion` would need permission on the
/// namespace's finalizers, which a test's own RBAC has no reason to hold. A Namespace is itself
/// cluster-scoped, so it is a valid owner for a cluster-scoped object.
/// The namespace `object` declares in `metadata.namespace`, which has to be one of the case's, or
/// the run's own when it declares none.
fn declared_namespace<'a>(object: &yaml_serde::Value, ctx: &RunContext<'a>) -> Result<&'a str> {
    let Some(declared) = object.get("metadata").and_then(|m| m.get("namespace")) else {
        return Ok(ctx.namespace);
    };
    if let Some(found) = ctx
        .namespaces
        .iter()
        .find(|namespace| declared.as_str() == Some(namespace.as_str()))
    {
        return Ok(found);
    }
    let declared = yaml_serde::to_string(declared)
        .map_or_else(|_| "?".to_string(), |s| s.trim_end().to_string());
    anyhow::bail!(
        "{} declares namespace {declared}, which is not one of the case's namespaces: {}",
        crate::config::patch_target(object),
        ctx.namespaces.join(", ")
    )
}

fn append_owner_reference(object: &mut yaml_serde::Value, namespace: &str, uid: &str) {
    use yaml_serde::Value;

    let Some(metadata) = crate::stamp::metadata_entry(object) else {
        return;
    };
    let references = metadata
        .entry(Value::String("ownerReferences".to_string()))
        .or_insert_with(|| Value::Sequence(Vec::new()));
    let Value::Sequence(references) = references else {
        return;
    };

    let mut owner = yaml_serde::Mapping::new();
    owner.insert(Value::from("apiVersion"), Value::from("v1"));
    owner.insert(Value::from("kind"), Value::from("Namespace"));
    owner.insert(Value::from("name"), Value::from(namespace));
    owner.insert(Value::from("uid"), Value::from(uid));
    owner.insert(Value::from("controller"), Value::from(false));
    owner.insert(Value::from("blockOwnerDeletion"), Value::from(false));
    references.push(Value::Mapping(owner));
}

/// The longest case name whose namespace, `jig-<case>-` and [`random_suffix`], fits the 63
/// characters a namespace name allows.
pub const MAX_CASE_NAME_LEN: usize = 63 - "jig-".len() - "-".len() - 12;

/// Suffix for the generated test namespace.
///
/// Must be unique across concurrent runs, in-process and across processes sharing a cluster, or two
/// runs adopt the same namespace and tear down each other's resources. The counter covers the
/// first, the random part the second: two processes collide only when they draw the same 32 bits
/// for the same counter value. 12 characters, which [`MAX_CASE_NAME_LEN`] counts on.
fn random_suffix() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed) as u16;
    let random = rand::random::<u32>();
    format!("{random:08x}{seq:04x}")
}

/// An assertion that did not match, carrying both registers the report needs.
///
/// The full diff goes under the failure; the one-line summary goes in the task list above it. A
/// summary derived from `Kind/name` alone would only repeat the diff's heading.
#[derive(Debug)]
pub struct AssertionFailure {
    pub summary: String,
    pub diff: String,
}

impl std::fmt::Display for AssertionFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.diff)
    }
}

impl std::error::Error for AssertionFailure {}

/// The last `max_lines` non-blank lines of `log` under `heading`, sanitized, each cut to a
/// terminal's width and indented under a pod's line. `None` for a log with nothing in it.
///
/// Lines of `bash -x` trace are left out unless there is nothing else. A wrapper script run that
/// way traces its own exit after the product's, which would otherwise push the product's last
/// words out of the window.
fn log_tail(log: &[u8], heading: &str, max_lines: usize) -> Option<String> {
    const MAX_WIDTH: usize = 160;

    let text = crate::output::sanitize(&String::from_utf8_lossy(log));
    let all: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    if all.is_empty() {
        return None;
    }
    // The kubelet adds no timestamp unless asked, so a trace line starts with bash's `PS4`, `+`
    // repeated once per level of nesting, and a space.
    let is_trace =
        |line: &&str| line.starts_with('+') && line.trim_start_matches('+').starts_with(' ');
    let product: Vec<&str> = all.iter().copied().filter(|line| !is_trace(line)).collect();
    let lines = if product.is_empty() { all } else { product };
    let skipped = lines.len().saturating_sub(max_lines);
    let mut out = if skipped > 0 {
        format!("\n    {heading}, last {max_lines} lines:")
    } else {
        format!("\n    {heading}:")
    };
    for line in &lines[skipped..] {
        let line = line.replace('\t', "  ");
        if line.chars().count() > MAX_WIDTH {
            let cut: String = line.chars().take(MAX_WIDTH - 1).collect();
            let _ = write!(out, "\n      {cut}…");
        } else {
            let _ = write!(out, "\n      {line}");
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// Matrix combinations start concurrently, so suffixes must be unique when many are generated
    /// at the same instant — not merely when generated one after another.
    #[test]
    fn namespace_suffixes_do_not_collide_when_generated_simultaneously() {
        use std::sync::{Arc, Barrier};

        let threads = 64;
        let barrier = Arc::new(Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    random_suffix()
                })
            })
            .collect();

        let suffixes: HashSet<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(
            suffixes.len(),
            threads,
            "{} concurrent runs produced only {} distinct namespace suffixes",
            threads,
            suffixes.len()
        );
    }

    #[test]
    fn the_longest_case_name_lint_allows_gives_a_63_character_namespace() {
        let case = "a".repeat(MAX_CASE_NAME_LEN);
        assert_eq!(format!("jig-{case}-{}", random_suffix()).len(), 63);
    }
}
