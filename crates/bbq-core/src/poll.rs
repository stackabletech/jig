//! Deadline-bounded waiting.
//!
//! bbq waits for things in several places — a manifest assertion becoming true, an `assert:`
//! command exiting 0, a `run:` command returning, and (later) a namespace finishing its teardown.
//! They are the same two shapes: retry until it works, or bound a one-shot. Both take a deadline
//! rather than a retry count, because `N × interval` is not a time limit once each attempt's own
//! runtime counts.

use anyhow::Result;
use std::future::Future;
use std::time::{Duration, Instant};

/// Retry `attempt` every `interval` until it succeeds or `deadline` passes.
///
/// Always attempts at least once, even if the deadline has already passed. On expiry the last
/// error is returned rather than a bare timeout, so callers can report what was actually wrong.
pub async fn poll_until<F, Fut, T>(
    deadline: Instant,
    interval: Duration,
    mut attempt: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    loop {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                if Instant::now() >= deadline {
                    return Err(error);
                }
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
