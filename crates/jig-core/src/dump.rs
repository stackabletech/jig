//! What `--dump-dir` writes for a failed scenario, or for every scenario under `--dump-on always`,
//! before teardown deletes the namespace.
//!
//! One directory per scenario, named after its namespace:
//!
//! ```text
//! <dump-dir>/<namespace>/
//!   namespace.yaml                     carries the case, the run and the dimensions as labels
//!   events.txt                         every event, oldest first
//!   resources/<Kind>.<group>.yaml      every object of every listable kind, one document each
//!   logs/<pod>/<container>.log
//!   logs/<pod>/<container>.previous.log    only for a container that has restarted
//!   problems.txt                       only when something could not be written
//! ```
//!
//! The cluster calls are in `KubeReactor::dump_namespace`. This module holds what needs no cluster.
use std::{
    collections::BTreeMap,
    fmt::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use k8s_openapi::{
    api::core::v1::{Event, Pod},
    jiff::Timestamp,
};

/// How long a dump may hold up teardown. Whatever was written by then stays.
pub const TIME_LIMIT: Duration = Duration::from_mins(1);

/// Per log file.
pub const LOG_TAIL_LINES: i64 = 10_000;

/// Per log file, so 10,000 very long lines cannot hold megabytes per container in memory. The
/// API server counts from the first of the tail lines, so past it the newest lines are the ones
/// missing, and the dump says so.
pub const LOG_LIMIT_BYTES: i64 = 4 * 1024 * 1024;

/// Requests in flight at once within one dump: list calls and log fetches together. Every
/// combination of a `--parallel` run dumps at the same time.
pub const CONCURRENT_REQUESTS: usize = 8;

/// Which scenarios get their state written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DumpOn {
    /// Only a scenario in which a task failed.
    #[default]
    Failure,
    /// Every scenario, so a passing run leaves the evidence that it passed for the right reason.
    Always,
}

/// Where a scenario's state goes, which scenarios write it, and how long writing it may take.
#[derive(Debug, Clone)]
pub struct StateDump {
    /// Each scenario writes to `<dir>/<namespace>`.
    pub dir: PathBuf,
    pub on: DumpOn,
    pub time_limit: Duration,
    /// Operator pods by namespace, whose logs go under `<dir>/<namespace>/operators`.
    pub operator_pods: BTreeMap<String, Vec<String>>,
}

impl StateDump {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            on: DumpOn::Failure,
            time_limit: TIME_LIMIT,
            operator_pods: BTreeMap::new(),
        }
    }
}

/// `Pod.yaml` for the core group, `StatefulSet.apps.yaml` otherwise, so two kinds of one name in
/// different groups do not share a file.
pub fn resource_file(group: &str, kind: &str) -> String {
    if group.is_empty() {
        format!("{kind}.yaml")
    } else {
        format!("{kind}.{group}.yaml")
    }
}

/// Drops `managedFields` and `last-applied-configuration` from every object. From a Secret it also
/// drops the values in `data`, keeping the keys, `stringData`, and every annotation outside
/// [`crate::stamp::PREFIX`].
///
/// Values outside Secrets are kept: an env literal or a field of a custom resource is what someone
/// debugging the failure needs, and telling a credential from a setting there is guesswork.
pub fn redact(object: &mut serde_json::Value) {
    if let Some(metadata) = object
        .get_mut("metadata")
        .and_then(serde_json::Value::as_object_mut)
    {
        metadata.remove("managedFields");
        if let Some(annotations) = metadata
            .get_mut("annotations")
            .and_then(serde_json::Value::as_object_mut)
        {
            annotations.remove("kubectl.kubernetes.io/last-applied-configuration");
        }
    }
    if object.get("kind").and_then(serde_json::Value::as_str) != Some("Secret") {
        return;
    }
    if let Some(annotations) = object
        .pointer_mut("/metadata/annotations")
        .and_then(serde_json::Value::as_object_mut)
    {
        annotations.retain(|key, _| key.starts_with(crate::stamp::PREFIX));
    }
    let Some(fields) = object.as_object_mut() else {
        return;
    };
    fields.remove("stringData");
    if let Some(data) = fields
        .get_mut("data")
        .and_then(serde_json::Value::as_object_mut)
    {
        for value in data.values_mut() {
            *value = serde_json::Value::String("(redacted)".to_string());
        }
    }
}

/// One container log to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTarget {
    pub container: String,
    /// The instance before the current one, which is where a crash-looping container says why.
    pub previous: bool,
}

/// The logs worth asking for: the current one of every container that has started at least once,
/// and the previous one of every container that has restarted. Init containers included.
///
/// A container that never started, such as one in `ImagePullBackOff`, has no log, and asking for
/// it only produces an error.
pub fn log_targets(pod: &Pod) -> Vec<LogTarget> {
    let Some(status) = &pod.status else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    let containers = status
        .init_container_statuses
        .iter()
        .flatten()
        .chain(status.container_statuses.iter().flatten());
    for container in containers {
        let state = container.state.as_ref();
        let started = state.is_some_and(|s| s.running.is_some() || s.terminated.is_some())
            || container
                .last_state
                .as_ref()
                .is_some_and(|s| s.terminated.is_some());
        if started {
            targets.push(LogTarget {
                container: container.name.clone(),
                previous: false,
            });
        }
        if container.restart_count > 0 {
            targets.push(LogTarget {
                container: container.name.clone(),
                previous: true,
            });
        }
    }
    targets
}

/// What the kubelet sends in place of a log it no longer has, such as the previous instance of a
/// container it has already removed. It arrives as a successful response, so only the text says it
/// is not a log.
pub fn kubelet_refusal(body: &[u8]) -> Option<String> {
    const MARKER: &[u8] = b"unable to retrieve container logs for ";
    if !body.starts_with(MARKER) || body.len() > 512 {
        return None;
    }
    Some(String::from_utf8_lossy(body).trim().to_string())
}

/// Relative to the scenario's dump directory.
pub fn log_file(pod: &str, target: &LogTarget) -> PathBuf {
    let name = if target.previous {
        format!("{}.previous.log", target.container)
    } else {
        format!("{}.log", target.container)
    };
    Path::new("logs").join(pod).join(name)
}

/// The latest occurrence, which is `None` for an event with no timestamp at all.
///
/// An event written through events.k8s.io/v1 as a series keeps it in `series.lastObservedTime` and
/// leaves `lastTimestamp` null, while its `eventTime` is the first occurrence, so the series is read
/// first. The scheduler's events carry only `eventTime`.
pub fn last_seen(event: &Event) -> Option<Timestamp> {
    event
        .series
        .as_ref()
        .and_then(|series| series.last_observed_time.as_ref())
        .map(|t| t.0)
        .or_else(|| event.last_timestamp.as_ref().map(|t| t.0))
        .or_else(|| event.event_time.as_ref().map(|t| t.0))
        .or_else(|| event.metadata.creation_timestamp.as_ref().map(|t| t.0))
}

/// How many times the event occurred. A series leaves the legacy `count` null.
pub fn occurrences(event: &Event) -> i32 {
    event
        .series
        .as_ref()
        .and_then(|series| series.count)
        .or(event.count)
        .unwrap_or(1)
}

/// `Kind/name` of the object the event is about.
pub fn involved_object(event: &Event) -> String {
    let involved = &event.involved_object;
    match (&involved.kind, &involved.name) {
        (Some(kind), Some(name)) => format!("{kind}/{name}"),
        (None, Some(name)) => name.clone(),
        _ => "<unknown>".to_string(),
    }
}

/// One `events.txt` line, and the time it sorts by: [`last_seen`], printed to the second.
pub fn event_line(event: &Event) -> (Option<Timestamp>, String) {
    let last_seen = last_seen(event);
    let when = last_seen.map_or_else(
        || "-".to_string(),
        |t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
    );
    let count = occurrences(event);
    let object = involved_object(event);
    let mut line = format!(
        "{when}  {}  {object}  {}: {}",
        event.type_.as_deref().unwrap_or("-"),
        event.reason.as_deref().unwrap_or("-"),
        event.message.as_deref().unwrap_or_default().trim_end(),
    );
    if count > 1 {
        let _ = write!(line, " (x{count})");
    }
    (last_seen, line)
}
