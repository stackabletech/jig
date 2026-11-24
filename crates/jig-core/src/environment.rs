//! Failures that belong to the environment rather than to the test, which stop a run instead of
//! recurring in every combination it has left.
//!
//! Only what can be positively identified counts. Anything else stays a test failure, because
//! stopping on a failure that was the test's hides the results of everything not yet run.
use anyhow::Result;

use crate::{config::TeardownPolicy, executor::RunResult, reactor::Reactor};

/// The exit code of a run the environment stopped, or of one whose cluster did not answer at the
/// start.
pub const EXIT_STOPPED: i32 = 3;

/// The exit code of a `jig run` that got as far as running something.
///
/// An interrupt (130) wins over a stop, and a stop over failed combinations (1), because the
/// combinations a stop skipped have no result.
pub fn run_exit_code(interrupted: bool, stopped: bool, all_passed: bool) -> i32 {
    match (interrupted, stopped, all_passed) {
        (true, _, _) => 130,
        (false, true, _) => EXIT_STOPPED,
        (false, false, true) => 0,
        (false, false, false) => 1,
    }
}

/// A step failure whose cause is outside the test.
///
/// Displays as the step's own error, so the task's failure reads as it would without the
/// classification. `reason` is the one line that explains why the run stops.
#[derive(Debug)]
pub struct EnvironmentalFailure {
    pub reason: String,
    pub error: String,
}

impl std::fmt::Display for EnvironmentalFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.error)
    }
}

impl std::error::Error for EnvironmentalFailure {}

/// Why the run stops after a teardown that an API group failing discovery held, or `None` when it
/// does not.
///
/// The group holds every namespace on the cluster, so under `must_succeed` each combination still
/// to run would fail at teardown the same way. Under `best_effort` their tasks still give a valid
/// result, so the run goes on.
pub fn held_by_discovery_failure(
    policy: TeardownPolicy,
    namespace: &str,
    discovery_failure: Option<&str>,
) -> Option<String> {
    let message = discovery_failure?;
    (policy == TeardownPolicy::MustSucceed).then(|| {
        format!(
            "namespace {namespace} cannot finish terminating while an API group fails discovery, \
             and neither could the namespace of any combination still to run: {message}"
        )
    })
}

/// Where helm's stderr says it could not reach the chart's source, from that point to the end of
/// the line, if it says so at all.
///
/// The source is `repo:`, or the registry of an `oci://` chart; a chart on disk has none. Only a
/// line naming the source's host counts, and only when helm got no further than fetching: an
/// install or upgrade that failed, or a webhook the API server could not call, is the cluster
/// answering, and a webhook that is not up yet is usually the operator under test.
///
/// Go's dialer writes `dial tcp` for every failure to connect, including a name that does not
/// resolve. An HTTP answer, such as a 404 for a wrong repository path or a chart version the
/// repository does not have, is the test's and does not match.
pub fn helm_connection_failure<'a>(
    stderr: &'a str,
    repo: Option<&str>,
    chart: &str,
) -> Option<&'a str> {
    let source = repo.or_else(|| chart.starts_with("oci://").then_some(chart))?;
    let host = source.split_once("://")?.1.split('/').next()?;
    if host.is_empty()
        || [
            "INSTALLATION FAILED",
            "UPGRADE FAILED",
            "failed calling webhook",
        ]
        .iter()
        .any(|marker| stderr.contains(marker))
    {
        return None;
    }
    stderr
        .lines()
        .filter(|line| line.contains(host))
        .find_map(|line| {
            ["dial tcp", "net/http: TLS handshake timeout"]
                .iter()
                .find_map(|marker| line.find(marker))
                .map(|at| line[at..].trim_end())
        })
}

/// Why the run cannot go on after this scenario, or `None` when the outcome says nothing about the
/// environment.
///
/// Probes the API server after every scenario that failed or errored, whatever the error was, so
/// a `run:` step's kubectl failing on a cluster that went away counts too. A probe that answers
/// leaves the failure a test failure.
pub async fn stop_reason(reactor: &dyn Reactor, outcome: &Result<RunResult>) -> Option<String> {
    match outcome {
        Ok(result) if result.passed || result.cancelled => return None,
        Ok(result) => {
            if let Some(reason) = &result.environmental {
                return Some(reason.clone());
            }
        }
        Err(_) => {}
    }
    if crate::interrupt::is_interrupted() {
        return None;
    }
    reactor
        .check_reachable()
        .await
        .err()
        .map(|failure| format!("{:#}", failure.error))
}
