//! The `http:` step: a request sent with curl from a pod, and its answer judged.
use std::{
    fmt::Write,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};

use super::{
    FailedJob, MIN_SECRET_CHARS, RunContext, Runner, announce_step, expect_rejection,
    interrupted_waiting, redact_diff, report_not_yet, send_held_back,
};
use crate::{
    config::Refusal,
    events::{Event, RejectionOutcome},
    interrupt::Interrupted,
    poll::{hold_for, poll_until_reporting},
    reactor::Stdin,
};

impl Runner {
    /// An `http:` step: `run:` sends its request once, `check:` until it gets its answer.
    ///
    /// Each attempt sends the `control:` first, which has to get its own answer. With `rejected:`,
    /// an answer fails the step at once, since the request got through.
    #[expect(
        clippy::too_many_arguments,
        reason = "the step's parts are passed as execute_run_step and execute_check_step have them"
    )]
    pub(super) async fn execute_http_step(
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
        let line = {
            let (request, namespace) = in_its_namespace(&call.request, ctx);
            crate::http::curl::call(&request, None, &namespace).line
        };
        let verb = if polled { "check" } else { "run" };
        announce_step(task_id, polled, &described, ctx);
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
                |error| report_not_yet(&mut last_reported, error, task_id, ctx),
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

        send_held_back(&answered, ctx);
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
        Err(self
            .fail_step(task_id, polled, line, &error, start, ctx)
            .await)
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
                send_held_back(&answered, ctx);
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
        let (sent, namespace) = in_its_namespace(request, ctx);
        let call = crate::http::curl::call(&sent, auth.as_ref(), &namespace);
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
        if let Some(probe) = crate::http::curl::connect_probe(&sent, &exchange, &namespace) {
            let probed = self
                .reactor
                .run_command(&probe, ctx.case_dir, Stdin::Closed, Some(deadline))
                .await?;
            if let crate::http::Exchange::NoAnswer { raw, .. } = exchange {
                return Ok(crate::http::curl::after_connect_probe(raw, &probed));
            }
        }
        if let Some(probe) = crate::http::curl::tls_probe(&sent, &exchange, &namespace) {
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

/// `request` with its `pod:` as `kubectl` takes it, and the namespace the pod is in.
fn in_its_namespace(
    request: &crate::http::Request,
    ctx: &RunContext<'_>,
) -> (crate::http::Request, String) {
    let (namespace, pod) = super::pod_target(&request.pod, ctx);
    let mut sent = request.clone();
    sent.pod = pod.to_string();
    (sent, namespace)
}

/// An `http:` step's request and its control, rendered and checked.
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
