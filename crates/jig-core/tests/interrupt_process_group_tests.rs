//! What is left of a command's process group once Ctrl+C has terminated it.
//!
//! Its own test binary for the reason `interrupt_tests.rs` gives: the interrupt flag is
//! process-global, and setting it poisons every other test sharing the process.

use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

use jig_core::{
    interrupt::{mark_interrupted, terminate_test_process_groups},
    kube_reactor::KubeReactor,
    reactor::{Reactor, Stdin},
};

fn pids_running(pattern: &str) -> Vec<String> {
    let output = Command::new("pgrep")
        .args(["-f", pattern])
        .output()
        .expect("pgrep must be on PATH");
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .map(String::from)
        .collect()
}

/// A process the SIGTERM did not end stands in for the child a SIGTERM misses while bash forks
/// it: that one has no handler and no pending signal, and outlives the shell all the same.
#[tokio::test]
async fn a_process_that_outlives_the_interrupt_is_killed_before_the_command_returns() {
    // Never contacted: running a command does not go through the client.
    let config = kube::Config::new(
        "http://127.0.0.1:1"
            .parse()
            .expect("the fixture must be valid"),
    );
    let reactor = KubeReactor::from_config(config).expect("an offline client must be buildable");
    let survivor = format!("sleep 600.{}", std::process::id());

    let command = format!("(trap '' TERM; exec {survivor}) & wait");
    let running = reactor.run_command(&command, Path::new("."), Stdin::Closed, None);
    let interrupt = async {
        let limit = Instant::now() + Duration::from_secs(10);
        while pids_running(&survivor).is_empty() {
            assert!(Instant::now() < limit, "the command's sleep did not start");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        mark_interrupted();
        terminate_test_process_groups();
    };
    let (output, ()) = tokio::join!(running, interrupt);
    output.expect("a command the interrupt terminated still reports its exit");

    let left = pids_running(&survivor);
    for pid in &left {
        let _ = Command::new("kill").args(["-s", "KILL", pid]).status();
    }
    assert!(
        left.is_empty(),
        "the command returned with a process of its group still running"
    );
}
