//! What a pod's status and an event say, read without a cluster.
//!
//! [`crate::kube_reactor::KubeReactor`] lists the objects. Everything here only interprets them.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Duration,
};

use k8s_openapi::api::core::v1::{Event, Pod};

use crate::{
    dump,
    reactor::{ClusterEvent, Instance, PodTrouble},
};

/// What is keeping `pod` from being ready, one entry per container with something to say.
///
/// `containerStatuses` is empty on a pod that was never scheduled, so such a pod gets one entry
/// with container `-`: the scheduler's reason and message where its `PodScheduled` condition is
/// `False`, the pod phase otherwise.
pub fn pod_troubles(pod: &Pod) -> Vec<PodTrouble> {
    /// The scheduler's message runs on into what preemption would have done, which never matters
    /// to a test and pushes the reason off the end of a terminal line.
    const MAX_SCHEDULER_MESSAGE: usize = 200;

    let name = pod.metadata.name.clone().unwrap_or_default();
    let Some(status) = &pod.status else {
        return Vec::new();
    };

    let ready = status
        .conditions
        .iter()
        .flatten()
        .any(|c| c.type_ == "Ready" && c.status == "True");
    if ready {
        return Vec::new();
    }

    let mut troubled = Vec::new();
    // Counted apart from what is reported: a finished Job's only container status is the
    // `Completed` skipped below, and that is no reason to fall back to the never-scheduled entry.
    let observed = status.init_container_statuses.iter().flatten().count()
        + status.container_statuses.iter().flatten().count();
    // Deleting a pod stops every container, and one that exits 0 on SIGTERM reads `Completed`
    // until the pod is gone. `deletionTimestamp` is the delete request plus the grace period, in
    // seconds like `finishedAt`.
    let delete_requested = pod
        .metadata
        .deletion_timestamp
        .as_ref()
        .map(|at| at.0.as_second() - pod.metadata.deletion_grace_period_seconds.unwrap_or(0));
    // Whether a main container is started again after it exits 0, which makes its `Completed` a
    // crash. A wrapper script that waits for the server and then exits 0 reports every crash of
    // the server that way.
    let restarts_completed = pod
        .spec
        .as_ref()
        .and_then(|spec| spec.restart_policy.as_deref())
        .is_none_or(|policy| policy == "Always");
    // A native sidecar, an init container with `restartPolicy: Always`, is started again whatever
    // the pod's own policy says, so its `Completed` is a crash as well.
    let sidecar = |name: &str| {
        pod.spec.as_ref().is_some_and(|spec| {
            spec.init_containers
                .iter()
                .flatten()
                .any(|init| init.name == name && init.restart_policy.as_deref() == Some("Always"))
        })
    };
    let containers = status
        .init_container_statuses
        .iter()
        .flatten()
        .map(|container| (container, sidecar(&container.name)))
        .chain(
            status
                .container_statuses
                .iter()
                .flatten()
                .map(|container| (container, restarts_completed)),
        );
    for (container, restarted) in containers {
        let state = container.state.as_ref();
        let waiting = state.and_then(|state| state.waiting.as_ref());
        let terminated = state.and_then(|state| state.terminated.as_ref());
        // An exit from before the delete request is still the crash it was.
        let stopped_by_delete = delete_requested.is_some_and(|requested| {
            terminated
                .and_then(|terminated| terminated.finished_at.as_ref())
                .is_none_or(|finished| finished.0.as_second() >= requested)
        });
        let restarts_completed = restarted && !stopped_by_delete;
        let running = state.is_some_and(|state| state.running.is_some());
        let last_terminated = container
            .last_state
            .as_ref()
            .and_then(|last| last.terminated.as_ref());
        let times = if container.restart_count == 1 {
            "time"
        } else {
            "times"
        };
        let (reason, message) = if let Some(waiting) = waiting {
            (waiting.reason.clone(), waiting.message.clone())
        } else if let Some(terminated) = terminated {
            let message = terminated.message.clone().or_else(|| {
                (restarts_completed && container.restart_count > 0)
                    .then(|| format!("restarted {} {times}", container.restart_count))
            });
            (terminated.reason.clone(), message)
        } else if let Some(last) = last_terminated
            && running
            && !container.ready
            && container.restart_count > 0
        {
            // A crash loop spends part of every round running, so a deadline can find it here
            // rather than in back-off. A container that is ready again is left out whatever its
            // restart count, or every pod that once restarted would be listed on every failure.
            let last_reason = last
                .reason
                .as_deref()
                .map(|reason| format!("{reason}, "))
                .unwrap_or_default();
            (
                Some("Running".to_string()),
                Some(format!(
                    "not ready, restarted {} {times} (last: {last_reason}exit code {})",
                    container.restart_count, last.exit_code
                )),
            )
        } else {
            continue;
        };
        // A container merely starting up says `ContainerCreating` or `PodInitializing`, and
        // reporting those on a failure would be the same noise this whole method replaces.
        let Some(reason) = reason else { continue };
        if matches!(reason.as_str(), "ContainerCreating" | "PodInitializing")
            || (reason == "Completed" && !restarts_completed)
        {
            continue;
        }
        troubled.push(PodTrouble {
            pod: name.clone(),
            container: container.name.clone(),
            reason,
            message: message.unwrap_or_default(),
            exited: if terminated.is_some() {
                Some(Instance::Current)
            } else if last_terminated.is_some() {
                Some(Instance::Previous)
            } else {
                None
            },
        });
    }

    if observed == 0 {
        let unscheduled = status
            .conditions
            .iter()
            .flatten()
            .find(|c| c.type_ == "PodScheduled" && c.status == "False");
        troubled.push(PodTrouble {
            pod: name,
            container: "-".to_string(),
            reason: unscheduled
                .and_then(|c| c.reason.clone())
                .or_else(|| status.phase.clone())
                .unwrap_or_else(|| "Unknown".to_string()),
            message: unscheduled
                .and_then(|c| c.message.as_deref())
                .map(|message| one_line(message, MAX_SCHEDULER_MESSAGE))
                .unwrap_or_default(),
            exited: None,
        });
    }
    troubled
}

/// `text` sanitized, on one line, and cut to `max` characters with a trailing `…`.
fn one_line(text: &str, max: usize) -> String {
    let flat = crate::output::sanitize(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut: String = flat.chars().take(max - 1).collect();
    cut.push('…');
    cut
}

/// The report's view of `event`, aged against `now` by its latest occurrence.
///
/// A negative age is an event stamped in the future, which counts as undatable rather than recent.
pub fn cluster_event(event: &Event, now: k8s_openapi::jiff::Timestamp) -> ClusterEvent {
    // `Time` is a jiff timestamp, so the arithmetic uses k8s-openapi's re-exported jiff rather
    // than a second copy of the crate.
    let age = dump::last_seen(event)
        .and_then(|t| std::time::Duration::try_from(now.duration_since(t)).ok());
    ClusterEvent {
        event_type: event.type_.clone().unwrap_or_default(),
        reason: event.reason.clone().unwrap_or_default(),
        object: dump::involved_object(event),
        message: event.message.clone().unwrap_or_default(),
        count: dump::occurrences(event),
        age,
    }
}

/// `event` read as core `v1`, from either view the API server serves Events in: `events.k8s.io/v1`
/// names the same fields `regarding`, `note` and `deprecated…`. `None` for what is no Event.
pub fn core_event(event: &yaml_serde::Value) -> Option<Event> {
    const RENAMED: [(&str, &str); 6] = [
        ("regarding", "involvedObject"),
        ("note", "message"),
        ("deprecatedCount", "count"),
        ("deprecatedFirstTimestamp", "firstTimestamp"),
        ("deprecatedLastTimestamp", "lastTimestamp"),
        ("deprecatedSource", "source"),
    ];
    let mut event = event.clone();
    let map = event.as_mapping_mut()?;
    for (from, to) in RENAMED {
        if let Some(value) = map.remove(from) {
            map.insert(to.into(), value);
        }
    }
    // k8s-openapi refuses any other apiVersion for the core kind.
    map.insert("apiVersion".into(), "v1".into());
    // Optional in `events.k8s.io/v1`, required in core.
    if !map.contains_key("involvedObject") {
        map.insert("involvedObject".into(), yaml_serde::Mapping::new().into());
    }
    yaml_serde::from_value(event).ok()
}

/// How long ago each Ready pod became Ready, by pod name. A pod without a `lastTransitionTime` on
/// its `Ready` condition, or one stamped after `now`, is left out.
pub(crate) fn ready_for(
    pods: &[Pod],
    now: k8s_openapi::jiff::Timestamp,
) -> HashMap<String, Duration> {
    pods.iter()
        .filter_map(|pod| {
            let became_ready = pod
                .status
                .as_ref()?
                .conditions
                .iter()
                .flatten()
                .find(|c| c.type_ == "Ready" && c.status == "True")?
                .last_transition_time
                .as_ref()?
                .0;
            let ago = Duration::try_from(now.duration_since(became_ready)).ok()?;
            Some((pod.metadata.name.clone()?, ago))
        })
        .collect()
}

/// Each image the pods' containers name in their spec, to the `imageID`s their statuses report.
pub(crate) fn pod_images(pods: &[Pod]) -> BTreeMap<String, BTreeSet<String>> {
    let mut images: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for pod in pods {
        let (Some(spec), Some(status)) = (&pod.spec, &pod.status) else {
            continue;
        };
        let statuses = status
            .init_container_statuses
            .iter()
            .flatten()
            .chain(status.container_statuses.iter().flatten());
        for status in statuses.filter(|status| !status.image_id.is_empty()) {
            // Keyed by the spec's image, because the status names whichever tag the node has
            // for the digest: a container started from `repo@sha256:…` reports `repo:tag`.
            let image = spec
                .init_containers
                .iter()
                .flatten()
                .chain(&spec.containers)
                .find(|container| container.name == status.name)
                .and_then(|container| container.image.clone())
                .unwrap_or_else(|| status.image.clone());
            images
                .entry(image)
                .or_default()
                .insert(status.image_id.clone());
        }
    }
    images
}
