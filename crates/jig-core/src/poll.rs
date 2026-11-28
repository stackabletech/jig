//! Deadline-bounded waiting, in three shapes: retry until it works, bound a one-shot, or hold
//! something already true and fail when it stops.
//!
//! All three take a deadline and not a retry count: `N × interval` is not a time limit once each
//! attempt's own runtime counts.

use std::{
    future::Future,
    time::{Duration, Instant},
};

use anyhow::Result;

use crate::interrupt::Interrupted;

/// Retry `attempt` every `interval` until it succeeds or `deadline` passes.
///
/// Always attempts at least once, even if the deadline has already passed. On expiry the last
/// error is returned rather than a bare timeout, so callers can report what was actually wrong.
pub async fn poll_until<F, Fut, T>(deadline: Instant, interval: Duration, attempt: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    poll_until_reporting(deadline, interval, attempt, |_| {}).await
}

/// `poll_until`, plus a look at each failure that is about to be retried.
///
/// The callback runs after a failure and before the sleep, so only when there will be another try.
/// It never sees the final error, which the caller receives.
pub async fn poll_until_reporting<F, Fut, T, R>(
    deadline: Instant,
    interval: Duration,
    attempt: F,
    on_retry: R,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
    R: FnMut(&anyhow::Error),
{
    poll(deadline, interval, attempt, on_retry, true).await
}

/// `poll_until`, carrying on after an interrupt.
///
/// For teardown, which has to finish whether or not the run was interrupted.
pub async fn poll_until_through_interrupt<F, Fut, T>(
    deadline: Instant,
    interval: Duration,
    attempt: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    poll(deadline, interval, attempt, |_| {}, false).await
}

async fn poll<F, Fut, T, R>(
    deadline: Instant,
    interval: Duration,
    mut attempt: F,
    mut on_retry: R,
    interruptible: bool,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
    R: FnMut(&anyhow::Error),
{
    loop {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                if Instant::now() >= deadline {
                    return Err(error);
                }
                on_retry(&error);
                tokio::time::sleep(interval).await;
                // A ten-minute assertion should not keep an interrupted run alive.
                if interruptible && crate::interrupt::is_interrupted() {
                    return Err(Interrupted(format!("interrupted while waiting: {error:#}")).into());
                }
                // An attempt started past the deadline is cut off at once, and its report would
                // replace this error.
                if Instant::now() >= deadline {
                    return Err(error);
                }
            }
        }
    }
}

/// Re-checks `attempt` every `interval` for `window`, failing the moment it stops succeeding.
///
/// Assumes the caller has already proven `attempt` succeeds, so it sleeps before re-checking.
/// Exhausting `deadline` mid-window fails. Each attempt is bounded by `deadline` in its own right.
/// Samples rather than observes: a regression shorter than `interval` is caught only by luck.
pub async fn hold_for<F, Fut, T>(
    window: Duration,
    deadline: Instant,
    interval: Duration,
    what: &str,
    mut attempt: F,
) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let start = Instant::now();
    loop {
        let held = start.elapsed();
        if held >= window {
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "the task deadline passed {held:.1?} into a {window:.1?} hold, so it never \
                 got the evidence it asked for — give the task a longer timeout"
            );
        }

        // Clamped so a long interval cannot overshoot the window and charge the run for time it
        // did not need, or overshoot the deadline.
        let nap = interval
            .min(window - held)
            .min(deadline.saturating_duration_since(Instant::now()));
        tokio::time::sleep(nap).await;
        if crate::interrupt::is_interrupted() {
            return Err(Interrupted("interrupted while holding".to_string()).into());
        }
        // An attempt started now would be cut off at once and reported as the claim breaking.
        if Instant::now() >= deadline {
            continue;
        }

        if let Err(error) = with_deadline(deadline, what, attempt()).await {
            return Err(error.context(format!(
                "held for {:.1?} of {window:.1?}, then stopped matching",
                start.elapsed()
            )));
        }
    }
}

/// Bound a one-shot operation by `deadline`. `what` names the operation in the timeout error.
pub async fn with_deadline<T>(
    deadline: Instant,
    what: &str,
    operation: impl Future<Output = Result<T>>,
) -> Result<T> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    match tokio::time::timeout(remaining, operation).await {
        Ok(result) => result,
        Err(_) => anyhow::bail!("{what} timed out after {remaining:.1?}"),
    }
}
