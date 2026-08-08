use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::assertion::{match_fields, render_diff};
use crate::config::{Config, Scenario, Step};
use crate::dag::TaskDag;
use crate::events::Event;
use crate::manifest::{parse_manifest_documents, ManifestDocument};
use crate::reactor::Reactor;
use crate::template::TemplateRenderer;

pub struct Runner {
    reactor: Arc<dyn Reactor>,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub assertions_enabled: bool,
    pub cleanup: CleanupMode,
    pub fail_fast: bool,
    pub timeout: Duration,
    pub poll_interval: Duration,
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
    pub tasks_passed: usize,
    pub tasks_failed: usize,
    pub tasks_skipped: usize,
    pub elapsed: Duration,
}

impl Runner {
    pub fn new(reactor: Arc<dyn Reactor>) -> Self {
        Self { reactor }
    }

    pub async fn run_scenario(
        &self,
        name: &str,
        scenario: &Scenario,
        config: &Config,
        test_dir: &Path,
        opts: &RunOptions,
        dimensions: &HashMap<String, serde_yaml::Value>,
        event_tx: mpsc::UnboundedSender<Event>,
    ) -> Result<RunResult> {
        let start = Instant::now();

        // Generate namespace
        let namespace = format!("bbq-{name}-{}", &random_suffix());

        let _ = event_tx.send(Event::ScenarioStarted {
            name: name.to_string(),
            namespace: namespace.clone(),
        });

        // Create namespace
        self.reactor
            .create_namespace(&namespace)
            .await
            .context("failed to create namespace")?;

        // Build template renderer
        let renderer = TemplateRenderer::new(&namespace, &config.consts, dimensions)?;

        // Build DAG
        let mut dag = TaskDag::build(&scenario.tasks)?;

        // Execute DAG
        let mut any_failed = false;
        'dag: while !dag.is_done() {
            let ready = dag.ready_tasks();
            if ready.is_empty() {
                break;
            }

            for task_id in &ready {
                let task = scenario
                    .tasks
                    .iter()
                    .find(|t| t.id == *task_id)
                    .expect("task must exist in scenario");

                // Evaluate if: condition
                if let Some(condition) = &task.if_condition {
                    let rendered = renderer
                        .render_string(&format!("{{% if {condition} %}}true{{% endif %}}"))
                        .with_context(|| {
                            format!("failed to evaluate if condition for task '{task_id}'")
                        })?;

                    if rendered.trim() != "true" {
                        dag.mark_skipped_conditional(task_id);
                        let _ = event_tx.send(Event::TaskSkipped {
                            task_id: task_id.clone(),
                            reason: format!("condition '{condition}' is false"),
                        });
                        continue;
                    }
                }

                dag.mark_running(task_id);
                let _ = event_tx.send(Event::TaskStarted {
                    task_id: task_id.clone(),
                });

                let task_timeout = task.timeout.unwrap_or(opts.timeout);

                match self
                    .execute_task(task_id, &task.steps, test_dir, &renderer, &namespace, opts, task_timeout, &event_tx)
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

                        // Emit skip events for dependents
                        for (id, _) in scenario.tasks.iter().map(|t| (&t.id, ())) {
                            if dag.is_skipped(id) {
                                let _ = event_tx.send(Event::TaskSkipped {
                                    task_id: id.clone(),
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

        if should_cleanup {
            let _ = event_tx.send(Event::CleanupStarted);
            // A discarded error here means a leaked namespace nobody hears about. It does not fail
            // the run: the scenario itself already passed or failed on its own merits.
            match self.reactor.delete_namespace(&namespace).await {
                Ok(()) => {
                    let _ = event_tx.send(Event::CleanupCompleted);
                }
                Err(e) => {
                    let _ = event_tx.send(Event::CleanupFailed {
                        error: format!("{e:#}"),
                    });
                }
            }
        }

        let result = RunResult {
            passed: !any_failed,
            tasks_passed: passed,
            tasks_failed: failed,
            tasks_skipped: skipped,
            elapsed,
        };

        let _ = event_tx.send(Event::ScenarioCompleted {
            passed: result.passed,
            elapsed: result.elapsed,
        });

        Ok(result)
    }

    async fn execute_task(
        &self,
        task_id: &str,
        steps: &[Step],
        test_dir: &Path,
        renderer: &TemplateRenderer,
        namespace: &str,
        opts: &RunOptions,
        timeout: Duration,
        event_tx: &mpsc::UnboundedSender<Event>,
    ) -> Result<()> {
        for step in steps {
            match step {
                Step::Manifests(path) => {
                    self.execute_manifests_step(
                        task_id, path, test_dir, renderer, namespace, opts, timeout, event_tx,
                    )
                    .await?;
                }
                Step::Run(command) => {
                    self.execute_run_step(task_id, command, renderer, event_tx)
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn execute_manifests_step(
        &self,
        task_id: &str,
        path: &str,
        test_dir: &Path,
        renderer: &TemplateRenderer,
        namespace: &str,
        opts: &RunOptions,
        timeout: Duration,
        event_tx: &mpsc::UnboundedSender<Event>,
    ) -> Result<()> {
        let file_path = test_dir.join(path);
        let raw_content = std::fs::read_to_string(&file_path)
            .with_context(|| format!("failed to read manifest file: {}", file_path.display()))?;

        let rendered = renderer.render_string(&raw_content)?;
        let docs = parse_manifest_documents(&rendered)?;

        let _ = event_tx.send(Event::ManifestApplying {
            task_id: task_id.to_string(),
            path: path.to_string(),
        });

        for doc in &docs {
            match doc {
                ManifestDocument::Apply(value) => {
                    self.reactor.apply(namespace, value).await?;
                }
                ManifestDocument::Assert(spec) if opts.assertions_enabled => {
                    let _ = event_tx.send(Event::AssertionPolling {
                        task_id: task_id.to_string(),
                        kind: spec.kind.clone(),
                        name: spec.name.clone(),
                    });

                    let start = Instant::now();
                    let deadline = Instant::now() + timeout;

                    loop {
                        match self
                            .reactor
                            .get(namespace, &spec.api_version, &spec.kind, &spec.name)
                            .await
                        {
                            Ok(actual) => match match_fields(&spec.expected_fields, &actual) {
                                Ok(()) => {
                                    let _ = event_tx.send(Event::AssertionMatched {
                                        task_id: task_id.to_string(),
                                        kind: spec.kind.clone(),
                                        name: spec.name.clone(),
                                        elapsed: start.elapsed(),
                                    });
                                    break;
                                }
                                Err(field_diff) => {
                                    if Instant::now() >= deadline {
                                        let diff = render_diff(
                                            &spec.kind,
                                            &spec.name,
                                            &field_diff,
                                        );
                                        let _ = event_tx.send(Event::AssertionFailed {
                                            task_id: task_id.to_string(),
                                            kind: spec.kind.clone(),
                                            name: spec.name.clone(),
                                            diff,
                                        });
                                        anyhow::bail!(
                                            "assertion timeout for {}/{}",
                                            spec.kind,
                                            spec.name
                                        );
                                    }
                                    // Resource exists but fields don't match yet, keep polling
                                    tokio::time::sleep(opts.poll_interval).await;
                                }
                            },
                            Err(_) if Instant::now() < deadline => {
                                tokio::time::sleep(opts.poll_interval).await;
                            }
                            Err(e) => {
                                anyhow::bail!(
                                    "failed to get {}/{}: {e:#}",
                                    spec.kind,
                                    spec.name
                                );
                            }
                        }
                    }
                }
                ManifestDocument::Assert(_) => {
                    // Assertions disabled (demo mode), skip
                }
            }
        }

        let _ = event_tx.send(Event::ManifestApplied {
            task_id: task_id.to_string(),
            path: path.to_string(),
        });

        Ok(())
    }

    async fn execute_run_step(
        &self,
        task_id: &str,
        command: &str,
        renderer: &TemplateRenderer,
        event_tx: &mpsc::UnboundedSender<Event>,
    ) -> Result<()> {
        let rendered_command = renderer.render_string(command)?;

        let _ = event_tx.send(Event::RunStarted {
            task_id: task_id.to_string(),
            command: rendered_command.clone(),
        });

        let output = self.reactor.run_command(&rendered_command).await?;

        if output.exit_code == 0 {
            let _ = event_tx.send(Event::RunCompleted {
                task_id: task_id.to_string(),
                exit_code: output.exit_code,
            });
            Ok(())
        } else {
            let error = format!(
                "command exited with code {}\nstdout: {}\nstderr: {}",
                output.exit_code, output.stdout, output.stderr
            );
            let _ = event_tx.send(Event::RunFailed {
                task_id: task_id.to_string(),
                error: error.clone(),
            });
            anyhow::bail!(error)
        }
    }
}

/// Suffix for the generated test namespace.
///
/// Must be unique across concurrent runs: matrix combinations start simultaneously in-process, and
/// several bbq processes can share one cluster in CI. A collision means two runs adopt the same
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
    use super::*;
    use std::collections::HashSet;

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
}
