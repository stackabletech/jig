//! Walks a case's DAG, runs each task's steps, and polls assertions until they hold or the deadline
//! passes.
//!
//! One scenario at a time. Everything fixed for its duration lives in `RunContext` rather than being
//! threaded through every step function.
use std::{
    collections::HashMap,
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
    assertion::{match_fields_with_keys, render_diff, summarise_diff},
    config::{Config, Scenario, Step},
    dag::TaskDag,
    events::Event,
    manifest::{AssertionMode, ManifestDocument, parse_manifest_documents},
    poll::{hold_for, poll_until, poll_until_reporting, with_deadline},
    reactor::{CommandOutput, KindRef, Reactor, ResourceRef},
    teardown::{Applied, ordered_teardown},
    template::TemplateRenderer,
};

pub struct Runner {
    reactor: Arc<dyn Reactor>,
}

/// Everything that is fixed for the duration of one scenario.
///
/// These were threaded through `execute_task` and every `execute_*_step` individually, which is what
/// pushed those signatures past any reasonable argument count. None of them vary once a run has
/// started.
///
/// `Copy` because every field is a shared reference: handing a task its own context is a pointer
/// copy, not a clone of anything. `let task_ctx = ctx;` reads as the cheap thing it is.
#[derive(Clone, Copy)]
struct RunContext<'a> {
    case_dir: &'a Path,
    stamp: &'a crate::stamp::Stamp,
    renderer: &'a TemplateRenderer,
    namespace: &'a str,
    opts: &'a RunOptions,
    applied: &'a AppliedLog,
    event_tx: &'a mpsc::UnboundedSender<Event>,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub assertions_enabled: bool,
    /// Identifies one `jig run`, shared by every combination it starts, so
    /// `-l jig.stackable.tech/run=<id>` selects the whole invocation. Lives here rather than being
    /// generated per scenario precisely because it has to be the same across combinations.
    pub run_id: String,
    pub cleanup: CleanupMode,
    pub fail_fast: bool,
    pub timeout: Duration,
    /// A ceiling on every task deadline, including one a task declares for itself.
    ///
    /// Distinct from `timeout`, which is only the *default* for tasks that declare none — a case
    /// with `timeout: 20m` in the file rightly ignores that. This is for the other question, "does
    /// this assertion fail at all", where the honest deadline makes checking a deliberate break
    /// cost twenty minutes. Never right for a real run.
    pub max_timeout: Option<Duration>,
    pub poll_interval: Duration,
    /// Bounds the whole ordered teardown, including waiting for the namespace to actually go.
    pub cleanup_timeout: Duration,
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
    /// Ctrl+C arrived while this scenario was mid-DAG, so it stopped early.
    ///
    /// Separate from `passed`, which stays false. An abandoned run did not pass and did not fail:
    /// interrupting stops tasks from running rather than making them fail, so `!any_failed` alone
    /// would call it a success.
    pub cancelled: bool,
    pub tasks_passed: usize,
    pub tasks_failed: usize,
    pub tasks_skipped: usize,
    /// How long the test took: every task, plus namespace creation, and deliberately *not* cleanup.
    pub elapsed: Duration,
    /// How long teardown took, or `None` when it was skipped. Distinct from `Some(0s)`, which would
    /// claim a teardown ran and took no time.
    pub cleanup_elapsed: Option<Duration>,
}

impl Runner {
    pub fn new(reactor: Arc<dyn Reactor>) -> Self {
        Self { reactor }
    }

    /// Deliberately kept as separate arguments rather than a params struct: these come from
    /// genuinely different places — the config from a file, the dimensions from matrix expansion,
    /// the channel from the caller — and bundling them would be an abstraction invented for the
    /// lint rather than for a reader. Contrast `RunContext`, which exists because those five
    /// really were one thing threaded through every step function.
    #[expect(
        clippy::too_many_arguments,
        reason = "these come from genuinely different places and bundling them would be an abstraction \
              invented for the lint"
    )]
    pub async fn run_scenario(
        &self,
        name: &str,
        scenario: &Scenario,
        config: &Config,
        case_dir: &Path,
        opts: &RunOptions,
        dimensions: &HashMap<String, serde_yaml::Value>,
        facts: &crate::facts::ClusterFacts,
        event_tx: mpsc::UnboundedSender<Event>,
    ) -> Result<RunResult> {
        let start = Instant::now();

        // Generate namespace
        let namespace = format!("jig-{name}-{}", &random_suffix());

        let _ = event_tx.send(Event::ScenarioStarted {
            name: name.to_string(),
            namespace: namespace.clone(),
        });

        let stamp = crate::stamp::Stamp::new(name, &opts.run_id, &namespace, dimensions);

        // Build template renderer
        // The case's own consts join jig.yaml's, so a table declared beside the tasks that use it
        // is visible to every manifest, assertion and `run:` step in the case.
        //
        // Before the namespace exists, not after: the namespace's own declared labels are rendered
        // and conditioned like everything else, so the renderer has to be up first. It only needs the
        // namespace *name*, which is generated above. A config that cannot render now also fails
        // before a namespace is created rather than orphaning one.
        let consts =
            crate::config::merge_consts(&config.consts, &scenario.consts, &config.dimensions)?;
        let renderer = TemplateRenderer::new(&namespace, &consts, dimensions, facts, case_dir)?;

        let mut namespace_labels = stamp.labels(None);
        namespace_labels.extend(declared_namespace_labels(&config.namespace, &renderer)?);

        // No context added here: the reactor's own says the same thing and names the namespace,
        // and both together read as "failed to create namespace: failed to create namespace: ...".
        self.reactor
            .create_namespace(&namespace, &namespace_labels)
            .await?;
        // So an interrupt knows what is outstanding and can tear it down.
        crate::interrupt::register_namespace(&namespace);

        // Build DAG
        let mut dag = TaskDag::build(&scenario.tasks)?;

        // Execute DAG
        let applied = AppliedLog::default();
        let ctx = RunContext {
            case_dir,
            stamp: &stamp,
            renderer: &renderer,
            namespace: &namespace,
            opts,
            applied: &applied,
            event_tx: &event_tx,
        };
        let mut reported_skips: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut any_failed = false;
        'dag: while !dag.is_done() {
            // One task per pass, so a task unblocked by the one that just finished takes its
            // declared place immediately rather than waiting for the next batch. Without this,
            // `install-hdfs` ran after `install-opa` despite being declared before it, because it
            // was still blocked on ZooKeeper when the batch was chosen — true, and not something a
            // reader should have to reconstruct.
            let ready = dag.ready_tasks();
            let Some(task_id) = ready.first() else {
                break;
            };

            {
                // Stop starting work once interrupted, so the signal handler tears down a
                // namespace that is standing still rather than one still being applied to.
                if crate::interrupt::is_interrupted() {
                    break 'dag;
                }

                let task = scenario
                    .tasks
                    .iter()
                    .find(|t| t.id == *task_id)
                    .expect("task must exist in scenario");

                // Evaluate if: condition
                if let Some(condition) = &task.if_condition {
                    let verdict = renderer
                        .render_string(&format!("{{% if {condition} %}}true{{% endif %}}"))
                        .with_context(|| {
                            format!("failed to evaluate if condition for task '{task_id}'")
                        })?;

                    if verdict.trim() != "true" {
                        dag.mark_skipped_conditional(task_id);
                        reported_skips.insert(task_id.clone());
                        let _ = event_tx.send(Event::TaskSkipped {
                            task_id: task_id.clone(),
                            reason: format!("condition '{condition}' is false"),
                        });
                        continue;
                    }

                    // Say so when a condition *passes* too. A skip explains itself today; a task
                    // that ran because of an `if:` looks identical to one with no condition at all,
                    // and with facts in play "why did this run here and not there" is exactly the
                    // question being asked.
                    let _ = event_tx.send(Event::TaskConditionMet {
                        task_id: task_id.clone(),
                        condition: condition.clone(),
                    });
                }

                dag.mark_running(task_id);
                let _ = event_tx.send(Event::TaskStarted {
                    task_id: task_id.clone(),
                });

                let task_timeout = match opts.max_timeout {
                    Some(ceiling) => task.timeout.unwrap_or(opts.timeout).min(ceiling),
                    None => task.timeout.unwrap_or(opts.timeout),
                };

                // Read the task's `vars:` before its steps, and hand them a renderer that knows
                // them. Done here rather than in `execute_task` so the borrow of the per-task
                // renderer lives exactly as long as the task does.
                let task_renderer;
                let mut task_ctx = ctx;
                if !task.vars.is_empty() {
                    let deadline = Instant::now() + task_timeout;
                    match self.resolve_vars(task_id, &task.vars, deadline, &ctx).await {
                        Ok(vars) => {
                            task_renderer = renderer.with_vars(&vars);
                            task_ctx.renderer = &task_renderer;
                        }
                        Err(e) => {
                            any_failed = true;
                            dag.mark_failed(task_id);
                            let _ = event_tx.send(Event::TaskFailed {
                                task_id: task_id.clone(),
                                error: format!("{e:#}"),
                            });
                            for task in &scenario.tasks {
                                if dag.is_skipped(&task.id)
                                    && reported_skips.insert(task.id.clone())
                                {
                                    let _ = event_tx.send(Event::TaskSkipped {
                                        task_id: task.id.clone(),
                                        reason: format!("dependency '{task_id}' failed"),
                                    });
                                }
                            }
                            if opts.fail_fast {
                                break 'dag;
                            }
                            continue;
                        }
                    }
                }

                match self
                    .execute_task(task_id, &task.steps, task_timeout, &task_ctx)
                    .await
                {
                    Ok(()) => {
                        dag.mark_completed(task_id);
                        let _ = event_tx.send(Event::TaskCompleted {
                            task_id: task_id.clone(),
                        });
                    }
                    Err(e) => {
                        any_failed = true;
                        dag.mark_failed(task_id);
                        let _ = event_tx.send(Event::TaskFailed {
                            task_id: task_id.clone(),
                            error: format!("{e:#}"),
                        });

                        // Report each skip once. A task skipped by its own `if:` is also in the
                        // Skipped state, so without this it gets re-reported here with the wrong
                        // reason — and shows up twice in the failure report's task timeline.
                        for task in &scenario.tasks {
                            if dag.is_skipped(&task.id) && reported_skips.insert(task.id.clone()) {
                                let _ = event_tx.send(Event::TaskSkipped {
                                    task_id: task.id.clone(),
                                    reason: format!("dependency '{task_id}' failed"),
                                });
                            }
                        }

                        if opts.fail_fast {
                            break 'dag;
                        }
                    }
                }
            }
        }

        let (passed, failed, skipped) = dag.summary();
        let elapsed = start.elapsed();

        // Cleanup
        let should_cleanup = match opts.cleanup {
            CleanupMode::Always => true,
            CleanupMode::OnSuccess => !any_failed,
            CleanupMode::Never => false,
        };

        let mut cleanup_elapsed = None;
        if should_cleanup {
            let cleanup_started = Instant::now();
            let _ = event_tx.send(Event::CleanupStarted);
            // Ordered teardown, not a bare namespace delete — see teardown.rs. A failure here does
            // not fail the run: the scenario already passed or failed on its own merits. It is
            // reported rather than discarded, because a wedged namespace is otherwise invisible.
            let cleanup_deadline = Instant::now() + opts.cleanup_timeout;
            match ordered_teardown(
                self.reactor.as_ref(),
                &namespace,
                &applied.in_apply_order(),
                cleanup_deadline,
                opts.poll_interval,
            )
            .await
            {
                Ok(()) => {
                    crate::interrupt::deregister_namespace(&namespace);
                    let _ = event_tx.send(Event::CleanupCompleted {
                        elapsed: cleanup_started.elapsed(),
                    });
                }
                Err(e) => {
                    let _ = event_tx.send(Event::CleanupFailed {
                        error: format!("{e:#}"),
                    });
                }
            }
            // Recorded either way: a teardown that failed still consumed the wall clock, and that
            // is exactly when you want to know how long it spent before giving up.
            cleanup_elapsed = Some(cleanup_started.elapsed());
        }

        let cancelled = crate::interrupt::is_interrupted();
        let result = RunResult {
            passed: !any_failed && !cancelled,
            cancelled,
            tasks_passed: passed,
            tasks_failed: failed,
            tasks_skipped: skipped,
            elapsed,
            cleanup_elapsed,
        };

        let _ = event_tx.send(Event::ScenarioCompleted {
            passed: result.passed,
            elapsed: result.elapsed,
        });

        Ok(result)
    }

    /// What Kubernetes was complaining about in this namespace, ready to append to a failure.
    ///
    /// An assertion that never came true says what did not match; it does not say why, and the why
    /// is usually already sitting in the namespace's events. Worth capturing rather than leaving to
    /// `kubectl` because teardown is about to delete the namespace and take the evidence with it.
    ///
    /// Diagnostics must never mask the failure they are explaining, so a broken lookup here degrades
    /// to a note instead of an error, and the assertion failure is reported either way.
    ///
    /// Two sources, because neither is sufficient alone. **Unready pods are state** and cannot go
    /// stale: a pod wedged in ImagePullBackOff stops producing events once the kubelet's backoff
    /// caps out at five minutes, and is still unready. **Warning events are history** and cover
    /// what has no pod to point at — an operator that refuses to reconcile creates nothing, so
    /// there is no unready pod, only its complaint.
    ///
    /// Events are filtered by age, which is the whole point of this function's second version. An
    /// assertion only ever fails at its deadline, so by then a namespace that converged normally
    /// has minutes-old scheduling and readiness-probe warnings from its own startup — and those
    /// were being reported as the cause of a field mismatch on a healthy object. Nine lines of
    /// recovered history above the one line that mattered.
    async fn cluster_complaints(&self, namespace: &str) -> String {
        const MAX_EVENTS: usize = 10;

        /// Twelve default poll intervals. A complaint that has not recurred in this long is
        /// describing a moment the cluster has already moved on from; anything still genuinely
        /// broken is either still emitting or is sitting in the unready list above.
        const STILL_CURRENT: Duration = Duration::from_mins(1);

        let mut out = String::new();

        // Named here so their events can be left out below: a pod's current status says the same
        // thing more briefly and more accurately than its event history does.
        let mut covered: Vec<String> = Vec::new();
        match self.reactor.unready_pods(namespace).await {
            Ok(pods) if !pods.is_empty() => {
                out.push_str("\n\npods that are not ready:");
                for pod in &pods {
                    let _ = write!(out, "\n  {pod}");
                    covered.push(format!("Pod/{}", pod.pod));
                }
            }
            Ok(_) => {}
            Err(e) => {
                let _ = write!(out, "\n\ncould not read pods: {e:#}");
            }
        }

        let events = match self.reactor.warning_events(namespace).await {
            Ok(events) => events,
            Err(e) => {
                let _ = write!(out, "\n\ncould not read cluster events: {e:#}");
                return out;
            }
        };

        // An event with no usable timestamp is treated as stale: it cannot be shown to be current,
        // and the alternative is letting undatable events back in as noise. An event about a pod
        // already listed above is dropped for a different reason — it is the same news twice, and
        // the shorter, current telling is already on screen.
        let current: Vec<_> = events
            .iter()
            .filter(|event| event.age.is_some_and(|age| age <= STILL_CURRENT))
            .filter(|event| !covered.contains(&event.object))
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

    async fn execute_task(
        &self,
        task_id: &str,
        steps: &[Step],
        timeout: Duration,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        // Computed once for the whole task, not per assertion document: a clock restarted per
        // document would let a task with N documents legally run for timeout × N.
        let task_deadline = Instant::now() + timeout;

        for (index, step) in steps.iter().enumerate() {
            let deadline = step_deadline(task_deadline, step.timeout());
            let _ = ctx.event_tx.send(Event::StepStarted {
                task_id: task_id.to_string(),
                index,
                // Rendered, or the label shows `{{ namespace }}` to the one person who already
                // knows what it says and none of the information they wanted.
                label: ctx
                    .renderer
                    .render_string(&step.label())
                    .unwrap_or_else(|_| step.label()),
            });
            let outcome = self.execute_step(task_id, step, index, deadline, ctx).await;
            let _ = ctx.event_tx.send(Event::StepFinished {
                task_id: task_id.to_string(),
                index,
                failed: outcome.is_err(),
            });
            outcome?;
        }
        Ok(())
    }

    async fn execute_step(
        &self,
        task_id: &str,
        step: &Step,
        index: usize,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        {
            match step {
                Step::Manifests(step) => {
                    self.execute_manifests_step(
                        task_id,
                        &step.path,
                        index,
                        deadline,
                        step.remains,
                        ctx,
                    )
                    .await?;
                }
                Step::Run(step) => {
                    self.execute_run_step(task_id, &step.command, deadline, ctx)
                        .await?;
                }
                Step::Assert(step) => {
                    self.execute_assert_step(task_id, &step.command, deadline, step.remains, ctx)
                        .await?;
                }
                Step::Helm(step) => {
                    self.execute_helm_step(task_id, step, ctx).await?;
                }
                Step::Patch(step) => {
                    self.execute_patch_step(task_id, step, ctx).await?;
                }
            }
        }
        Ok(())
    }

    /// Turn a step's command into the shell line that runs it, plus how to describe it.
    ///
    /// A shell command is itself. A program is copied into its pod, marked executable, and the line
    /// becomes a `kubectl exec`. The description is what the *test* said — `test_znode.sh a b c (in
    /// pod)` — because moving the kubectl plumbing out of the scenario file and into the output
    /// would not have moved it anywhere.
    async fn prepare_command(
        &self,
        command: &crate::config::Command,
        ctx: &RunContext<'_>,
    ) -> Result<(String, String)> {
        use crate::config::Command;
        let spec = match command {
            Command::Shell(command) => {
                let rendered = ctx.renderer.render_string(command)?;
                return Ok((rendered.clone(), rendered));
            }
            Command::Program(spec) => spec,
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
                shell_quote(&ctx.renderer.render_string(name)?)
            ),
            None => String::new(),
        };
        let mut args = Vec::new();
        for arg in &spec.args {
            args.push(shell_quote(&ctx.renderer.render_string(arg)?));
        }

        // jig owns the path inside the pod, so no test has to invent a convention for it.
        let basename = std::path::Path::new(&program)
            .file_name()
            .map_or_else(|| program.clone(), |n| n.to_string_lossy().to_string());
        let remote = format!("/tmp/jig-{basename}");

        // Copied on every run rather than cached: `cluster-operation` invokes the same program
        // before and after a restart, and the pod in between was destroyed and recreated.
        // Absolute: this runs with the case directory as its working directory, so a case-relative
        // path would be resolved against itself. Existence was just checked, so canonicalising
        // cannot fail for a reason the message above has not already covered.
        let host_path = host_path.canonicalize().unwrap_or(host_path);
        // Every interpolation is quoted, not just the `args` a case supplies: the host path is
        // wherever the repository happens to be checked out, and a directory with a space in it
        // would otherwise split into two arguments and fail the copy for a reason naming neither.
        let copy = format!(
            "kubectl cp -n {ns} {host} {target}{container} && \
             kubectl exec -n {ns} {pod}{container} -- chmod +x {remote}",
            ns = ctx.namespace,
            host = shell_quote(&host_path.display().to_string()),
            target = shell_quote(&format!("{pod}:{remote}")),
            pod = shell_quote(&pod),
            remote = shell_quote(&remote),
        );
        let output = self.reactor.run_command(&copy, ctx.case_dir, None).await?;
        if output.exit_code != 0 {
            anyhow::bail!(
                "could not copy {program} into {pod}: {}",
                output.stderr.trim()
            );
        }

        let invocation = format!(
            "kubectl exec -n {ns} {pod}{container} -- {remote}{args}",
            ns = ctx.namespace,
            pod = shell_quote(&pod),
            remote = shell_quote(&remote),
            args = if args.is_empty() {
                String::new()
            } else {
                format!(" {}", args.join(" "))
            },
        );
        let described = format!(
            "{program}{} (in {pod})",
            if spec.args.is_empty() {
                String::new()
            } else {
                format!(" {}", args.join(" "))
            }
        );
        Ok((invocation, described))
    }

    /// Read a task's `vars:` out of the live cluster.
    ///
    /// Polled rather than read once: `needs:` usually guarantees the resource exists by now, but
    /// not always, and a race that fails intermittently is the worst kind to debug. The machinery
    /// is the same one assertions use, so this costs nothing.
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
            let binding = &vars[name];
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
            .with_context(|| format!("var '{name}' never became readable"))?;

            let _ = ctx.event_tx.send(Event::VarBound {
                task_id: task_id.to_string(),
                name: name.clone(),
                value: value.clone(),
            });
            resolved.insert(name.clone(), value);
        }
        Ok(resolved)
    }

    /// One evaluation of one assertion. Shared by the poll-until-it-matches phase and the
    /// `remains:` hold, so the two can never disagree about what "matching" means.
    async fn check_assertion(
        &self,
        spec: &crate::manifest::AssertionSpec,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        match spec.mode {
            AssertionMode::Exists => {
                // No extra context: the reactor's message already names the resource, and doubling
                // it up is noise in the failure report.
                let actual = self
                    .reactor
                    .get(ctx.namespace, &spec.api_version, &spec.kind, &spec.name)
                    .await?;
                // Which lists are identified by a key rather than by position. An unreadable schema
                // is not a failure: no keys means positional, which is what jig did before it could
                // ask.
                let keys = self
                    .reactor
                    .list_keys(&spec.api_version, &spec.kind)
                    .await
                    .unwrap_or_default();
                match match_fields_with_keys(&spec.expected_fields, &actual, &keys) {
                    Ok(()) => Ok(()),
                    // Typed rather than a formatted string, because the caller needs the two
                    // registers separately: the diff goes under the failure, the summary goes in
                    // the one-line-per-task list above it.
                    Err(field_diff) => Err(anyhow::Error::new(AssertionFailure {
                        summary: summarise_diff(&spec.kind, &spec.name, &field_diff),
                        diff: render_diff(&spec.kind, &spec.name, &field_diff),
                    })),
                }
            }
            // Deletion is not instant, so this polls like any other assertion.
            AssertionMode::Absent => {
                let exists = self
                    .reactor
                    .resource_exists(ctx.namespace, &spec.api_version, &spec.kind, &spec.name)
                    .await?;
                if exists {
                    anyhow::bail!("{}/{} still exists", spec.kind, spec.name)
                }
                Ok(())
            }
        }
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
        // The assertions this file has already proven, in declaration order, for the hold below.
        let mut held: Vec<&crate::manifest::AssertionSpec> = Vec::new();
        // Every assertion that did not match, so one run reports every mistake in the file rather
        // than the first one.
        let mut failures: Vec<String> = Vec::new();
        let file_path = ctx.case_dir.join(path);
        let raw_content = std::fs::read_to_string(&file_path)
            .with_context(|| format!("failed to read manifest file: {}", file_path.display()))?;

        let rendered = ctx.renderer.render_string(&raw_content)?;
        let mut docs = parse_manifest_documents(&rendered)?;

        // After parsing, so a fixture's quoting and indentation cannot change the document's shape.
        for doc in &mut docs {
            if let ManifestDocument::Apply(value) = doc {
                crate::manifest::resolve_from_file(value, ctx.case_dir)
                    .with_context(|| format!("in {}", file_path.display()))?;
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

        let _ = ctx.event_tx.send(Event::ManifestApplying {
            task_id: task_id.to_string(),
            path: path.to_string(),
        });

        for doc in &docs {
            match doc {
                ManifestDocument::Apply(value) => {
                    // Stamped rather than applied as declared, so an object can be traced back to
                    // the run, combination and task that made it. Declared labels win, and
                    // assertions strip jig's own before matching.
                    let mut stamped = value.clone();
                    ctx.stamp.apply_to(&mut stamped, task_id, path);
                    self.reactor.apply(ctx.namespace, &stamped).await?;
                    ctx.applied.record(&stamped);
                }
                ManifestDocument::Assert(spec) if ctx.opts.assertions_enabled => {
                    let _ = ctx.event_tx.send(Event::AssertionPolling {
                        task_id: task_id.to_string(),
                        kind: spec.kind.clone(),
                        name: spec.name.clone(),
                    });

                    let start = Instant::now();

                    // Reported while polling rather than only at the end. The diff is computed on
                    // every attempt anyway, and a ten-minute wait that says what is wrong at second
                    // five is the difference between watching and guessing.
                    let mut last_reported: Option<String> = None;
                    let outcome = poll_until_reporting(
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
                    )
                    .await;

                    match outcome {
                        Ok(()) => {
                            let _ = ctx.event_tx.send(Event::AssertionMatched {
                                task_id: task_id.to_string(),
                                kind: spec.kind.clone(),
                                name: spec.name.clone(),
                                elapsed: start.elapsed(),
                            });
                            held.push(spec);
                        }
                        Err(e) => {
                            // What the cluster is complaining about is a property of the namespace,
                            // not of one assertion, so it is fetched for the first failure and not
                            // repeated underneath every one after it.
                            let complaints = if failures.is_empty() {
                                self.cluster_complaints(ctx.namespace).await
                            } else {
                                String::new()
                            };
                            // An `Absent` assertion and a failure reaching the cluster produce
                            // ordinary errors, which have nothing structured to summarise — their
                            // message is already the whole story.
                            let failure = e.downcast_ref::<AssertionFailure>();
                            let diff = match failure {
                                Some(failure) => failure.diff.clone(),
                                None => format!("{e:#}"),
                            };
                            let summary = match failure {
                                Some(failure) => failure.summary.clone(),
                                None => format!("{e:#}"),
                            };

                            let _ = ctx.event_tx.send(Event::AssertionFailed {
                                task_id: task_id.to_string(),
                                kind: spec.kind.clone(),
                                name: spec.name.clone(),
                                diff: format!("{diff}{complaints}"),
                            });
                            failures.push(summary);
                            // Deliberately no bail. Stopping here is what made a wrong assertion
                            // cost one cluster round-trip *per mistake*: the rest of the file was
                            // never evaluated, so three typos took three runs to find. The deadline
                            // has usually gone by now, which is fine — `poll_until` still attempts
                            // once, and anything the cluster already satisfies matches on it.
                        }
                    }
                }
                ManifestDocument::Assert(_) => {
                    // Assertions disabled (demo mode), skip
                }
            }
        }

        if !failures.is_empty() {
            // Named rather than counted: the report replays each diff above this line, and the
            // names are what tie this summary to them.
            if failures.len() == 1 {
                anyhow::bail!("{}", failures[0]);
            }
            // Each failure may itself be several lines, so every line is indented rather than
            // only the first — otherwise a nested field list sits at the same level as the
            // assertion it belongs to.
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
            anyhow::bail!(
                "{} assertions in {path} never matched:\n{}",
                failures.len(),
                indented.join("\n")
            );
        }

        // Every assertion in the file is now true. If the step asked for it, keep all of them under
        // observation together — one window covering the file, not one window each.
        if let (Some(window), false) = (remains, held.is_empty()) {
            let what = format!("{} assertion(s) in {path}", held.len());
            let _ = ctx.event_tx.send(Event::Holding {
                task_id: task_id.to_string(),
                what: what.clone(),
                window,
            });

            // Which assertion gave way, so the failure can name it the way any other assertion
            // failure does rather than pointing at the file.
            let broke: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);
            let outcome = hold_for(window, deadline, ctx.opts.poll_interval, &what, || async {
                for spec in &held {
                    if let Err(e) = self.check_assertion(spec, ctx).await {
                        *broke.lock().expect("the lock must not be poisoned") =
                            Some((spec.kind.clone(), spec.name.clone()));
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
                        diff: format!("{e:#}{}", self.cluster_complaints(ctx.namespace).await),
                    });
                    // `{e}` rather than `{e:#}`: the top of the chain says which of the two
                    // happened — the claim gave way, or the task ran out of deadline before the
                    // window could prove anything — and the diff underneath it is already on the
                    // event above. Flattening the whole chain into the task error is what printed
                    // one failure three times.
                    anyhow::bail!("{kind}/{name}: {e}");
                }
            }
        }

        let _ = ctx.event_tx.send(Event::ManifestApplied {
            task_id: task_id.to_string(),
            path: path.to_string(),
        });

        Ok(())
    }

    /// Send a partial object to the cluster as a merge patch.
    ///
    /// Nothing goes into `AppliedLog`: a patch creates no object, and the thing it changed is
    /// either jig's to delete already or was never jig's to begin with.
    async fn execute_patch_step(
        &self,
        task_id: &str,
        step: &crate::config::PatchStep,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        // Round-tripped through YAML to template it. The scenario file was parsed before anything
        // was rendered, so the body still holds `{{ namespace }}` as a literal — the same order a
        // manifest goes through, in the same direction.
        let raw = serde_yaml::to_string(&step.body).context("failed to serialise patch body")?;
        let rendered = ctx
            .renderer
            .render_string(&raw)
            .with_context(|| format!("failed to render patch for {}", step.target()))?;
        let body: serde_yaml::Value = serde_yaml::from_str(&rendered)
            .with_context(|| format!("failed to parse rendered patch for {}", step.target()))?;

        // No `.context` here: the reactor's error already names the target, and adding a second
        // "failed to patch X" printed it twice.
        self.reactor.patch(ctx.namespace, &body).await?;

        let _ = ctx.event_tx.send(Event::Patched {
            task_id: task_id.to_string(),
            target: step.target(),
        });

        Ok(())
    }

    /// Install a chart, and record the release so teardown removes it at its reverse position.
    ///
    /// No deadline is enforced here beyond the task's own: helm blocks until it has applied the
    /// chart, and the readiness of what it applied is an assertion's job in a later step.
    async fn execute_helm_step(
        &self,
        task_id: &str,
        step: &crate::config::HelmStep,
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
        let output = self
            .reactor
            .run_command(&command, ctx.case_dir, values.as_deref())
            .await?;
        if output.exit_code != 0 {
            // The child has its own process group, so a signal it did not ask for is unusual — but
            // if one lands mid-install, saying "cancelled" beats a failure report for a test that
            // was never given the chance to fail.
            if crate::interrupt::is_interrupted() {
                anyhow::bail!("cancelled while installing helm release '{release}'");
            }
            anyhow::bail!("helm release '{release}' failed: {}", output.stderr.trim());
        }

        let _ = ctx.event_tx.send(Event::HelmInstalled {
            task_id: task_id.to_string(),
            release,
            elapsed: started.elapsed(),
        });
        Ok(())
    }

    async fn execute_run_step(
        &self,
        task_id: &str,
        command: &crate::config::Command,
        deadline: Instant,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let (rendered_command, described) = self.prepare_command(command, ctx).await?;

        let _ = ctx.event_tx.send(Event::RunStarted {
            task_id: task_id.to_string(),
            command: described.clone(),
        });

        // Bounded by the task deadline, which is the only thing standing between a command that
        // never returns and a run that never ends.
        let output = match with_deadline(
            deadline,
            &format!("command '{rendered_command}'"),
            self.reactor
                .run_command(&rendered_command, ctx.case_dir, None),
        )
        .await
        {
            Ok(output) => output,
            Err(e) => {
                let error = format!("{e:#}");
                // A timeout produces no output at all — the command never returned.
                let _ = ctx.event_tx.send(Event::RunFailed {
                    task_id: task_id.to_string(),
                    error: error.clone(),
                    stdout: String::new(),
                    stderr: String::new(),
                });
                anyhow::bail!(error);
            }
        };

        if output.exit_code == 0 {
            let _ = ctx.event_tx.send(Event::RunCompleted {
                task_id: task_id.to_string(),
                exit_code: output.exit_code,
                stdout: output.stdout,
                stderr: output.stderr,
            });
            Ok(())
        } else {
            // A `run:` step is imperative, so its own stderr is usually the answer — but when it is a
            // kubectl that failed because the cluster is unhappy, the cluster's version is better.
            let error = format!(
                "command exited with code {}{}",
                output.exit_code,
                self.cluster_complaints(ctx.namespace).await
            );
            let _ = ctx.event_tx.send(Event::RunFailed {
                task_id: task_id.to_string(),
                error: error.clone(),
                stdout: output.stdout.clone(),
                stderr: output.stderr.clone(),
            });
            anyhow::bail!(
                "{error}\nstdout: {}\nstderr: {}",
                output.stdout,
                output.stderr
            )
        }
    }

    /// Run a command until it exits 0 or the deadline passes.
    ///
    /// This is the kuttl `TestAssert` + `commands:` equivalent: a check that is legitimately false
    /// for the first few seconds after a deploy, so running it once is meaningless.
    async fn execute_assert_step(
        &self,
        task_id: &str,
        command: &crate::config::Command,
        deadline: Instant,
        remains: Option<Duration>,
        ctx: &RunContext<'_>,
    ) -> Result<()> {
        let interval = ctx.opts.poll_interval;
        let (rendered_command, described) = self.prepare_command(command, ctx).await?;
        let start = Instant::now();

        let _ = ctx.event_tx.send(Event::AssertStarted {
            task_id: task_id.to_string(),
            command: described.clone(),
        });

        // Remembers the last attempt so a failure can report what the command actually said,
        // not just that it kept exiting non-zero.
        let last_attempt: std::sync::Mutex<Option<CommandOutput>> = std::sync::Mutex::new(None);

        let mut last_reported: Option<String> = None;
        let outcome = poll_until_reporting(
            deadline,
            interval,
            || async {
                let output = with_deadline(
                    deadline,
                    &format!("assert command '{rendered_command}'"),
                    self.reactor
                        .run_command(&rendered_command, ctx.case_dir, None),
                )
                .await?;

                *last_attempt.lock().expect("the lock must not be poisoned") = Some(output.clone());

                if output.exit_code == 0 {
                    Ok(output)
                } else {
                    anyhow::bail!("exited with code {}", output.exit_code)
                }
            },
            |error| {
                // The exit code alone repeats what the `assert` line already implies, so the last
                // line of stderr comes with it — that is where a script says what went wrong.
                let last_line = last_attempt
                    .lock()
                    .expect("the lock must not be poisoned")
                    .as_ref()
                    .and_then(|output| {
                        crate::output::sanitize(&output.stderr)
                            .lines()
                            .rev()
                            .find(|line| !line.trim().is_empty())
                            .map(str::to_string)
                    });
                let detail = match last_line {
                    Some(line) => format!("{error}: {line}"),
                    None => error.to_string(),
                };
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

        let (stdout, stderr) = last_attempt
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
            .map(|output| (output.stdout, output.stderr))
            .unwrap_or_default();

        match outcome {
            Ok(_) => {
                if let Some(window) = remains {
                    let _ = ctx.event_tx.send(Event::Holding {
                        task_id: task_id.to_string(),
                        what: rendered_command.clone(),
                        window,
                    });

                    let holding = format!("assert command '{rendered_command}'");
                    if let Err(e) = hold_for(window, deadline, interval, &holding, || async {
                        let output = self
                            .reactor
                            .run_command(&rendered_command, ctx.case_dir, None)
                            .await?;
                        if output.exit_code == 0 {
                            Ok(())
                        } else {
                            anyhow::bail!("exited with code {}", output.exit_code)
                        }
                    })
                    .await
                    {
                        let error =
                            format!("{e:#}{}", self.cluster_complaints(ctx.namespace).await);
                        let _ = ctx.event_tx.send(Event::AssertFailed {
                            task_id: task_id.to_string(),
                            command: rendered_command,
                            error: error.clone(),
                            elapsed: start.elapsed(),
                            stdout: stdout.clone(),
                            stderr: stderr.clone(),
                        });
                        anyhow::bail!("{error}");
                    }

                    let _ = ctx.event_tx.send(Event::Held {
                        task_id: task_id.to_string(),
                        what: rendered_command.clone(),
                        window,
                    });
                }

                let _ = ctx.event_tx.send(Event::AssertPassed {
                    task_id: task_id.to_string(),
                    command: rendered_command,
                    elapsed: start.elapsed(),
                    stdout,
                    stderr,
                });
                Ok(())
            }
            Err(e) => {
                // Same reasoning as a failed manifest assertion: an `assert:` that never went green
                // is usually waiting on something the cluster has already explained.
                let error = format!("{e:#}{}", self.cluster_complaints(ctx.namespace).await);
                let _ = ctx.event_tx.send(Event::AssertFailed {
                    task_id: task_id.to_string(),
                    command: rendered_command,
                    error: error.clone(),
                    elapsed: start.elapsed(),
                    stdout: stdout.clone(),
                    stderr: stderr.clone(),
                });
                anyhow::bail!("{error}\nstdout: {stdout}\nstderr: {stderr}")
            }
        }
    }
}

/// What a run ctx.applied, in order, so teardown can delete in reverse.
///
/// Best-effort by design: it records what *jig* ctx.applied. Resources created inside a `run:` step
/// are invisible here, which is why teardown keeps its discovery sweep. Operator-created children
/// (StatefulSets, Pods, PVCs) are deliberately not tracked either — owner-reference GC removes
/// them when their CR goes, and they appear asynchronously long after the step returns, so there
/// is no honest window in which to watch for them.
#[derive(Default)]
struct AppliedLog(std::sync::Mutex<Vec<Applied>>);

impl AppliedLog {
    /// A helm release, recorded in the same log as applied resources so teardown removes it at its
    /// reverse position. That ordering is the point: a chart installed before a CR that depends on
    /// it has to be uninstalled after that CR is gone.
    fn record_release(&self, release: &str) {
        self.0
            .lock()
            .expect("the lock must not be poisoned")
            .push(Applied::Release(release.to_string()));
    }

    fn record(&self, resource: &serde_yaml::Value) {
        let (Some(api_version), Some(kind), Some(name)) = (
            resource.get("apiVersion").and_then(|v| v.as_str()),
            resource.get("kind").and_then(|v| v.as_str()),
            resource
                .get("metadata")
                .and_then(|m| m.get("name"))
                .and_then(|n| n.as_str()),
        ) else {
            // apply() would have rejected it; nothing to record.
            return;
        };

        self.0
            .lock()
            .expect("the lock must not be poisoned")
            .push(Applied::Resource(ResourceRef {
                kind: KindRef::new(api_version, kind),
                name: name.to_string(),
            }));
    }

    fn in_apply_order(&self) -> Vec<Applied> {
        self.0
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }
}

/// The `helm upgrade --install` line for a step.
///
/// Pure, so the interesting half of a `helm:` step is testable without a reactor, a cluster, or a
/// helm binary. Always `upgrade --install`: idempotent, and it covers `upgrade` without a knob.
///
/// `--values -` reads the rendered values from stdin. Nothing is written to disk, so there is no
/// temp file to clean up and no stale copy to read by accident.
pub fn helm_command(
    step: &crate::config::HelmStep,
    namespace: &str,
    renderer: &TemplateRenderer,
) -> Result<String> {
    let mut parts = vec![
        "helm".to_string(),
        "upgrade".to_string(),
        shell_quote(&renderer.render_string(&step.release)?),
        shell_quote(&renderer.render_string(&step.chart)?),
        "--install".to_string(),
        "--namespace".to_string(),
        shell_quote(namespace),
    ];

    if let Some(repo) = &step.repo {
        parts.push("--repo".to_string());
        parts.push(shell_quote(&renderer.render_string(repo)?));
    }
    if let Some(version) = &step.version {
        parts.push("--version".to_string());
        parts.push(shell_quote(&renderer.render_string(version)?));
    }
    if step.values.is_some() {
        parts.push("--values".to_string());
        parts.push("-".to_string());
    }

    Ok(parts.join(" "))
}

/// Wraps an argument so a space or a quote in a value cannot become shell syntax.
fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// A bound value reaches a template as text, so a port number and a hostname read the same way.
fn format_scalar(value: &serde_yaml::Value) -> String {
    match value {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Number(n) => n.to_string(),
        serde_yaml::Value::Bool(b) => b.to_string(),
        other => serde_yaml::to_string(other)
            .unwrap_or_default()
            .trim_end()
            .to_string(),
    }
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
/// This exists so twelve cases across two operator repos can stop opening with a `kubectl patch`
/// that adds `pod-security.kubernetes.io/enforce: privileged` on OpenShift. jig applies what the
/// config declares and decides nothing: a case wanting `baseline` writes `baseline`.
///
/// The condition uses the same expression as a task's `if:` — same renderer, same facts, same
/// dimensions — because two condition languages in one file is one too many.
fn declared_namespace_labels(
    config: &crate::config::NamespaceConfig,
    renderer: &TemplateRenderer,
) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for label in &config.labels {
        if let Some(condition) = &label.if_condition {
            let verdict = renderer
                .render_string(&format!("{{% if {condition} %}}true{{% endif %}}"))
                .with_context(|| {
                    format!(
                        "failed to evaluate if condition for namespace label '{}'",
                        label.name
                    )
                })?;
            if verdict.trim() != "true" {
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

/// Suffix for the generated test namespace.
///
/// Must be unique across concurrent runs: matrix combinations start simultaneously in-process, and
/// several jig processes can share one cluster in CI. A collision means two runs adopt the same
/// namespace and tear down each other's resources. The counter guarantees uniqueness within a
/// process, the random half separates processes.
fn random_suffix() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed) as u16;
    let random = rand::random::<u16>();
    format!("{random:04x}{seq:04x}")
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
            "{} concurrent runs produced only {} distinct ctx.namespace suffixes",
            threads,
            suffixes.len()
        );
    }
}

/// An assertion that did not match, carrying both registers the report needs.
///
/// The full diff belongs under the failure; the one-line summary belongs in the list of tasks above
/// it. Rendering only the diff and deriving the summary from `Kind/name` made every entry in that
/// list read `<Kind>/<name> never matched`, which repeated the diff's own heading and said nothing
/// about what was wrong.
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
