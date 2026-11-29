//! The `log:` step: containers' logs read and judged line by line.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use anyhow::Result;

use super::{
    RunContext, Runner, announce_step, interrupted_waiting, report_not_yet, send_held_back,
};
use crate::{
    events::Event,
    interrupt::Interrupted,
    poll::{hold_for, poll_until_reporting},
};

impl Runner {
    /// A `log:` step: `run:` reads the logs once, `check:` until every `contains:` line is there.
    ///
    /// A `lacks:` line fails the step at once, since a written line does not go away. So does a
    /// log cut at the cap, and with `lacks:` a container that has restarted at all, before or
    /// while the step reads it, whose lines from before are out of reach.
    pub(super) async fn execute_log_step(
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
        announce_step(task_id, polled, &described, ctx);

        let seen = std::sync::Mutex::new(HashMap::new());
        // The reads of the latest attempt, sent once the step knows which attempt was its last.
        let reads: std::sync::Mutex<Vec<Event>> = std::sync::Mutex::new(Vec::new());
        let attempt = || self.log_attempt(task_id, log, &read, &seen, &reads, ctx);
        let outcome = if polled {
            let mut last_reported: Option<String> = None;
            let outcome =
                poll_until_reporting(deadline, ctx.opts.poll_interval, attempt, |error| {
                    report_not_yet(&mut last_reported, error, task_id, ctx);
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
        send_held_back(&reads, ctx);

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
                    send_held_back(&reads, ctx);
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
        Err(self
            .fail_step(task_id, polled, described, &error, start, ctx)
            .await)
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
        if !log.lacks.is_empty() {
            let current: Vec<String> = pods.iter().map(pod_name).collect();
            let seen = seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut gone: Vec<&String> = seen
                .keys()
                .map(|(name, _)| name)
                .filter(|name| !current.contains(name))
                .collect();
            gone.sort();
            gone.dedup();
            for name in gone {
                broken.push(format!(
                    "pod {name} left the selection after the step read it, so the lines it wrote \
                     since are out of reach and 'lacks:' cannot be checked"
                ));
            }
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
}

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
