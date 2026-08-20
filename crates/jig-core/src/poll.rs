//! Deadline-bounded waiting.
//!
//! jig waits for things in several places — a manifest assertion becoming true, an `assert:`
//! command exiting 0, a `run:` command returning, and (later) a namespace finishing its teardown.
//! They are the same two shapes: retry until it works, or bound a one-shot. Both take a deadline
//! rather than a retry count, because `N × interval` is not a time limit once each attempt's own
//! runtime counts.
//!
//! `hold_for` is the third shape and the mirror image of the first: keep checking something that is
//! *already* true and fail the moment it stops being. Retrying until success can only ever prove a
//! state was reached; it cannot express "the operator did not act", because that claim is about a
//! stretch of time rather than a moment in it.

use std::{
    future::Future,
    time::{Duration, Instant},
};

use anyhow::Result;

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
/// A ten-minute assertion otherwise says only what it is waiting *for*, never what is currently
/// wrong with it, and throws away a perfectly good diff on every attempt. The callback runs after a
/// failure and before the sleep — so only when there will be another try, never for the final
/// error, which the caller already receives.
pub async fn poll_until_reporting<F, Fut, T, R>(
    deadline: Instant,
    interval: Duration,
    mut attempt: F,
    mut on_retry: R,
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
                // A ten-minute assertion should not keep a interrupted run alive. Teardown polls
                // through here too, but only after the interrupt, so it is never cut short.
                if crate::interrupt::is_interrupted() && !crate::interrupt::is_tearing_down() {
                    anyhow::bail!("interrupted while waiting: {error:#}");
                }
            }
        }
    }
}

/// Keep checking `attempt` every `interval` for `window`, failing the moment it stops succeeding.
///
/// The caller has already proven `attempt` succeeds once, so this sleeps before re-checking rather
/// than after: an immediate re-check would only repeat what the caller just learned.
///
/// Running out of `deadline` mid-window is a failure, not a pass. Asking for thirty seconds of
/// evidence and accepting ten is how an assertion goes quietly vacuous, which is the whole thing
/// this function exists to prevent.
///
/// **This samples; it does not observe.** A regression that persists is caught reliably, and one
/// shorter than `interval` is caught only by luck. Catching a blip needs a watch rather than a
/// poll — see the task list.
///
/// Each attempt is bounded by `deadline` in its own right. The deadline check below only runs
/// between attempts, so an attempt that hangs — a `kubectl exec` into a wedged pod, say — would
/// never return to it, and the hold would outlive the task deadline it was given.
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
        // did not need.
        let nap = interval.min(window - held);
        tokio::time::sleep(nap).await;
        if crate::interrupt::is_interrupted() && !crate::interrupt::is_tearing_down() {
            anyhow::bail!("interrupted while holding");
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
