//! Running one case across every combination of its dimensions, several at a time.
//!
//! Each combination is an independent scenario in its own namespace and they interleave freely, so
//! every event carries its index.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Result;
use tokio::sync::{Semaphore, mpsc};

use crate::{
    config::{RunConfig, Scenario},
    events::MatrixEvent,
    executor::{RunOptions, Runner},
    reactor::Reactor,
};

pub struct MatrixOptions {
    pub parallel: usize,
    /// How often each combination runs, each time in its own namespace. At least 1.
    pub repeat: usize,
}

pub struct MatrixResult {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub total: usize,
    /// Why the run stopped early, when a combination failed for a reason outside the test.
    pub stopped: Option<String>,
    /// The operators a combination's `operators:` installed and left, as
    /// [`crate::executor::RunResult::kept_operators`]. A later combination's install refuses the
    /// cluster they are on.
    pub kept_operators: Vec<String>,
}

pub struct MatrixRunner;

impl MatrixRunner {
    /// Run every combination, emitting events as they happen.
    ///
    /// Nothing is printed and nothing is buffered: each combination forwards its events to
    /// `event_tx` as they happen, and every event carries its index.
    #[expect(
        clippy::too_many_arguments,
        reason = "the same argument as `run_scenario`: these arrive from different places"
    )]
    pub async fn run(
        name: &str,
        scenario: &Scenario,
        config: &RunConfig,
        case_dir: &Path,
        opts: &RunOptions,
        matrix_opts: &MatrixOptions,
        combinations: &[HashMap<String, yaml_serde::Value>],
        facts: &crate::facts::ClusterFacts,
        reactor: Arc<dyn Reactor>,
        event_tx: mpsc::UnboundedSender<MatrixEvent>,
    ) -> Result<MatrixResult> {
        // Every combination once per round rather than each one N times in a row, so a run that
        // stops early has run as many combinations as it could at least once.
        let units: Vec<(&HashMap<String, yaml_serde::Value>, usize)> = (1..=matrix_opts.repeat)
            .flat_map(|attempt| combinations.iter().map(move |dims| (dims, attempt)))
            .collect();
        let _ = event_tx.send(MatrixEvent::Planned {
            total: units.len(),
            combinations: units
                .iter()
                .map(|(dims, _)| dimension_pairs(dims))
                .collect(),
            attempts: units.iter().map(|(_, attempt)| *attempt).collect(),
            repeat: matrix_opts.repeat,
            parallel: matrix_opts.parallel,
        });

        let semaphore = Arc::new(Semaphore::new(matrix_opts.parallel));
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let kept_operators: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let fail_fast = opts.fail_fast;

        let mut handles = Vec::new();

        for (index, (dims, _)) in units.iter().enumerate() {
            let permit = semaphore.clone().acquire_owned().await?;
            let combination = Combination {
                index,
                name: name.to_string(),
                scenario: scenario.clone(),
                config: config.clone(),
                case_dir: case_dir.to_path_buf(),
                opts: opts.clone(),
                dims: (*dims).clone(),
                facts: facts.clone(),
                reactor: reactor.clone(),
                cancel: cancel.clone(),
                stopped: stopped.clone(),
                kept_operators: kept_operators.clone(),
                event_tx: event_tx.clone(),
            };
            let panic_tx = event_tx.clone();
            let panic_cancel = cancel.clone();

            let handle = tokio::spawn(async move {
                let _permit = permit;
                // A task of its own, so a panic is seen here at once, while this combination still
                // holds its permit: fail-fast stops the next one starting, and the row gets its
                // terminal event instead of reading as running until the loop below reaches it.
                match tokio::spawn(combination.run()).await {
                    Ok(outcome) => outcome,
                    Err(e) => {
                        if fail_fast {
                            panic_cancel.store(true, Ordering::Relaxed);
                        }
                        let _ = panic_tx.send(MatrixEvent::CombinationErrored {
                            index,
                            error: format!("{e}"),
                        });
                        Outcome::Failed
                    }
                }
            });

            handles.push(handle);
        }

        let mut passed = 0;
        let mut failed = 0;
        let mut skipped = 0;

        for handle in handles {
            match handle.await? {
                Outcome::Passed => passed += 1,
                Outcome::Failed => failed += 1,
                Outcome::Skipped => skipped += 1,
            }
        }

        let stopped = lock(&stopped).clone();
        let kept_operators = kept_operators
            .lock()
            .expect("the lock must not be poisoned")
            .clone();
        Ok(MatrixResult {
            passed,
            failed,
            skipped,
            total: units.len(),
            stopped,
            kept_operators,
        })
    }
}

/// One combination, with everything it reads once its task is spawned.
struct Combination {
    index: usize,
    name: String,
    scenario: Scenario,
    config: RunConfig,
    case_dir: PathBuf,
    opts: RunOptions,
    dims: HashMap<String, yaml_serde::Value>,
    facts: crate::facts::ClusterFacts,
    reactor: Arc<dyn Reactor>,
    cancel: Arc<AtomicBool>,
    stopped: Arc<Mutex<Option<String>>>,
    kept_operators: Arc<Mutex<Vec<String>>>,
    event_tx: mpsc::UnboundedSender<MatrixEvent>,
}

impl Combination {
    async fn run(self) -> Outcome {
        let index = self.index;
        let event_tx = &self.event_tx;
        let cancel = &self.cancel;
        let fail_fast = self.opts.fail_fast;

        // A combination that has not started when the signal arrives never starts. Starting
        // one creates a namespace for a scenario that will abandon its first task.
        if crate::interrupt::is_interrupted() {
            let _ = event_tx.send(MatrixEvent::CombinationSkipped {
                index,
                reason: "interrupted".to_string(),
            });
            return Outcome::Skipped;
        }

        if cancel.load(Ordering::Relaxed) {
            let reason = if lock(&self.stopped).is_some() {
                "run stopped"
            } else {
                "fail-fast"
            };
            let _ = event_tx.send(MatrixEvent::CombinationSkipped {
                index,
                reason: reason.to_string(),
            });
            return Outcome::Skipped;
        }

        let _ = event_tx.send(MatrixEvent::CombinationStarted { index });

        // Forward scenario events onward as they arrive rather than draining afterwards.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let forward_tx = event_tx.clone();
        let forwarder = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let _ = forward_tx.send(MatrixEvent::Scenario { index, event });
            }
        });

        let result = Runner::new(self.reactor.clone())
            .run_scenario(
                &self.name,
                &self.scenario,
                &self.config,
                &self.case_dir,
                &self.opts,
                &self.dims,
                &self.facts,
                tx,
            )
            .await;

        // run_scenario drops its sender, so the forwarder finishes once drained.
        let _ = forwarder.await;

        // Decided while this combination still holds its permit, so with `--parallel 1`
        // the next one cannot start before the verdict.
        let stop = crate::environment::stop_reason(self.reactor.as_ref(), &result).await;
        // Filled before fail-fast can set `cancel`, so a combination that starts in between
        // is skipped as `run stopped` rather than `fail-fast`.
        let first_stop = stop.as_ref().is_some_and(|reason| {
            let mut slot = lock(&self.stopped);
            let first = slot.is_none();
            slot.get_or_insert_with(|| reason.clone());
            first
        });

        // Before the cancelled branch: an interrupted combination keeps its operators under
        // `--cleanup never`, and when their uninstall fails.
        if let Ok(result) = &result
            && !result.kept_operators.is_empty()
        {
            let mut kept = self
                .kept_operators
                .lock()
                .expect("the lock must not be poisoned");
            if kept.is_empty() {
                kept.clone_from(&result.kept_operators);
            }
        }

        let outcome = match result {
            // Abandoned partway through. Without a terminal event every start/finish-keyed
            // consumer — the live row, the report entry, the telemetry span — sees this
            // combination running for the rest of the process.
            Ok(result) if result.cancelled => {
                let _ = event_tx.send(MatrixEvent::CombinationSkipped {
                    index,
                    reason: "interrupted".to_string(),
                });
                Outcome::Skipped
            }
            Ok(result) => {
                if !result.passed && fail_fast {
                    cancel.store(true, Ordering::Relaxed);
                }
                let _ = event_tx.send(MatrixEvent::CombinationFinished {
                    index,
                    passed: result.passed,
                    elapsed: result.elapsed,
                });
                if result.passed {
                    Outcome::Passed
                } else {
                    Outcome::Failed
                }
            }
            Err(e) => {
                if fail_fast {
                    cancel.store(true, Ordering::Relaxed);
                }
                let _ = event_tx.send(MatrixEvent::CombinationErrored {
                    index,
                    error: format!("{e:#}"),
                });
                Outcome::Failed
            }
        };

        if let Some(reason) = stop {
            cancel.store(true, Ordering::Relaxed);
            if first_stop {
                let _ = event_tx.send(MatrixEvent::Stopped { index, reason });
            }
        }
        outcome
    }
}

fn lock(stopped: &Mutex<Option<String>>) -> std::sync::MutexGuard<'_, Option<String>> {
    stopped.lock().expect("the lock must not be poisoned")
}

enum Outcome {
    Passed,
    Failed,
    Skipped,
}

/// Dimension values as sorted (name, value) pairs, so output is stable and a reader can rebuild
/// the --set flags that reproduce this combination.
pub fn dimension_pairs(dims: &HashMap<String, yaml_serde::Value>) -> Vec<(String, String)> {
    let mut pairs: Vec<_> = dims.iter().collect();
    pairs.sort_by_key(|(k, _)| (*k).clone());
    pairs
        .iter()
        .map(|(name, value)| {
            // These pairs become the combination label, which the reproduce command pastes back
            // after `--set` — so a value that cannot be named there must not be rendered as if it
            // could. The parser rejects every such value, leaving this unreachable in practice.
            let pinned =
                crate::config::pin_string(value).unwrap_or_else(|| "<unpinnable>".to_string());
            ((*name).clone(), pinned)
        })
        .collect()
}
