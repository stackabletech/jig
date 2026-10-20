//! Which waits an interrupt cuts short.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global, and setting it poisons every other test sharing the process.

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use jig_core::poll::{poll_until, poll_until_through_interrupt};

const INTERVAL: Duration = Duration::from_millis(5);

/// A test's wait stops at the interrupt however long its deadline, and teardown's does not.
///
/// The trap is an exemption keyed on "teardown has started" rather than on which wait is asking:
/// the signal handler starts its teardown while the run path is still polling an assertion, and
/// that assertion then sits out its whole deadline, so the run never writes its report.
#[tokio::test]
async fn an_interrupt_stops_a_test_wait_and_not_a_teardown_wait() {
    jig_core::interrupt::mark_interrupted();
    let deadline = Instant::now() + Duration::from_secs(30);

    let started = Instant::now();
    let error = poll_until(deadline, INTERVAL, || async {
        anyhow::bail!("not ready");
        #[expect(unreachable_code)]
        Ok(())
    })
    .await
    .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(format!("{error:#}").contains("interrupted"), "{error:#}");

    let attempts = AtomicUsize::new(0);
    poll_until_through_interrupt(deadline, INTERVAL, || async {
        if attempts.fetch_add(1, Ordering::SeqCst) < 3 {
            anyhow::bail!("namespace is still terminating");
        }
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 4);
}
