use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use jig_core::poll::{hold_for, poll_until, with_deadline};

const INTERVAL: Duration = Duration::from_millis(5);

#[tokio::test]
async fn succeeds_on_the_first_attempt_without_waiting() {
    let attempts = AtomicUsize::new(0);
    let deadline = Instant::now() + Duration::from_secs(5);

    let result: i32 = poll_until(deadline, INTERVAL, || async {
        attempts.fetch_add(1, Ordering::SeqCst);
        Ok(42)
    })
    .await
    .unwrap();

    assert_eq!(result, 42);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn retries_until_the_attempt_succeeds() {
    let attempts = AtomicUsize::new(0);
    let deadline = Instant::now() + Duration::from_secs(5);

    poll_until(deadline, INTERVAL, || async {
        let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
        if n < 3 {
            anyhow::bail!("not ready yet");
        }
        Ok(())
    })
    .await
    .unwrap();

    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn reports_the_last_error_when_the_deadline_passes() {
    let deadline = Instant::now() + Duration::from_millis(30);

    let err = poll_until(deadline, INTERVAL, || async {
        Err::<(), _>(anyhow::anyhow!("statefulset has 2/3 ready replicas"))
    })
    .await
    .unwrap_err();

    // The caller must be able to say *why* it failed, not only that it timed out.
    assert!(
        err.to_string().contains("2/3 ready replicas"),
        "expected the last attempt's error, got: {err}"
    );
}

#[tokio::test]
async fn makes_one_attempt_even_if_the_deadline_already_passed() {
    let attempts = AtomicUsize::new(0);
    let deadline = Instant::now() - Duration::from_secs(1);

    let _ = poll_until(deadline, INTERVAL, || async {
        attempts.fetch_add(1, Ordering::SeqCst);
        Err::<(), _>(anyhow::anyhow!("nope"))
    })
    .await;

    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "an already-expired deadline must still attempt once"
    );
}

/// An attempt started after the deadline is ended at once, and its "cut off after 0.0s" would
/// replace the previous attempt's real error.
#[tokio::test]
async fn starts_no_attempt_once_the_wait_between_attempts_passes_the_deadline() {
    let attempts = AtomicUsize::new(0);
    let deadline = Instant::now() + Duration::from_millis(30);

    let err = poll_until(deadline, Duration::from_millis(100), || async {
        let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
        Err::<(), _>(anyhow::anyhow!("attempt {n} exited with code 3"))
    })
    .await
    .expect_err("an attempt that never succeeds must fail");

    assert_eq!(attempts.load(Ordering::SeqCst), 1, "{err}");
    assert_eq!(err.to_string(), "attempt 1 exited with code 3");
}

#[tokio::test]
async fn with_deadline_passes_through_a_prompt_result() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let value = with_deadline(deadline, "quick thing", async { Ok(7) })
        .await
        .unwrap();
    assert_eq!(value, 7);
}

#[tokio::test]
async fn with_deadline_gives_up_on_a_hanging_operation() {
    let deadline = Instant::now() + Duration::from_millis(20);

    let err = with_deadline(deadline, "kubectl exec", async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(())
    })
    .await
    .unwrap_err();

    assert!(
        err.to_string().contains("kubectl exec"),
        "error should name the operation: {err}"
    );
}

/// A hold the deadline cuts off says so, rather than blaming a claim that never broke, and ends at
/// the deadline rather than a nap after it.
///
/// The interval dwarfs the deadline, so ending at the deadline and overrunning it are a minute
/// apart, and a loaded machine cannot blur the two.
#[tokio::test]
async fn a_hold_cut_off_by_the_deadline_says_the_deadline_ended_it() {
    let deadline = Instant::now() + Duration::from_millis(300);

    let hold = hold_for(
        Duration::from_mins(10),
        deadline,
        Duration::from_mins(1),
        "assertion",
        // Takes a moment, as a call to the API server does, so one started at the deadline is cut
        // off and reads as the claim breaking.
        || async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            Ok(())
        },
    );
    let error = tokio::time::timeout(Duration::from_secs(30), hold)
        .await
        .expect("the hold overran the deadline by a whole interval")
        .unwrap_err();

    assert!(
        format!("{error:#}").contains("the task deadline passed"),
        "{error:#}"
    );
}
