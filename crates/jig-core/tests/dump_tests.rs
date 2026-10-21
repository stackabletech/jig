use jig_core::dump::{
    LogTarget, event_line, kubelet_refusal, log_file, log_targets, redact, resource_file,
};
use k8s_openapi::api::core::v1::{Event, Pod};
use serde_json::json;

fn pod(status: &serde_json::Value) -> Pod {
    serde_json::from_value(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": "p"},
        "status": status,
    }))
    .expect("a valid Pod")
}

fn current(container: &str) -> LogTarget {
    LogTarget {
        container: container.to_string(),
        previous: false,
    }
}

fn previous(container: &str) -> LogTarget {
    LogTarget {
        container: container.to_string(),
        previous: true,
    }
}

#[test]
fn a_core_kind_has_no_group_in_its_file_name() {
    assert_eq!(resource_file("", "Pod"), "Pod.yaml");
    assert_eq!(
        resource_file("apps", "StatefulSet"),
        "StatefulSet.apps.yaml"
    );
}

#[test]
fn a_secret_keeps_its_keys_and_loses_its_values() {
    let mut secret = json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": "creds",
            "managedFields": [{"manager": "kubectl"}],
            "annotations": {
                "kubectl.kubernetes.io/last-applied-configuration": "{\"data\":{\"password\":\"aHVudGVyMg==\"}}",
                "example.com/token": "hunter2",
                "jig.stackable.tech/dimensions": "zookeeper_version=3.9.5",
            },
        },
        "data": {"password": "aHVudGVyMg==", "user": "YWRtaW4="},
        "stringData": {"token": "plain"},
    });

    redact(&mut secret);

    assert_eq!(
        secret,
        json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {
                "name": "creds",
                "annotations": {"jig.stackable.tech/dimensions": "zookeeper_version=3.9.5"},
            },
            "data": {"password": "(redacted)", "user": "(redacted)"},
        })
    );
}

#[test]
fn a_config_map_keeps_its_data() {
    let mut config_map = json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {"name": "c", "managedFields": []},
        "data": {"zoo.cfg": "tickTime=2000"},
    });

    redact(&mut config_map);

    assert_eq!(
        config_map,
        json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": "c"},
            "data": {"zoo.cfg": "tickTime=2000"},
        })
    );
}

#[test]
fn a_running_container_has_a_current_log_only() {
    let pod = pod(&json!({
        "containerStatuses": [{
            "name": "main", "image": "i", "imageID": "", "ready": true, "restartCount": 0,
            "state": {"running": {}},
        }],
    }));
    assert_eq!(log_targets(&pod), vec![current("main")]);
}

/// The previous instance is the one that crashed and said why.
#[test]
fn a_crash_looping_container_has_a_current_and_a_previous_log() {
    let pod = pod(&json!({
        "containerStatuses": [{
            "name": "main", "image": "i", "imageID": "", "ready": false, "restartCount": 3,
            "state": {"waiting": {"reason": "CrashLoopBackOff"}},
            "lastState": {"terminated": {"exitCode": 1}},
        }],
    }));
    assert_eq!(log_targets(&pod), vec![current("main"), previous("main")]);
}

#[test]
fn a_container_that_never_started_has_no_log() {
    let pod = pod(&json!({
        "containerStatuses": [{
            "name": "main", "image": "i", "imageID": "", "ready": false, "restartCount": 0,
            "state": {"waiting": {"reason": "ImagePullBackOff"}},
        }],
    }));
    assert!(log_targets(&pod).is_empty());
}

#[test]
fn init_containers_come_first() {
    let pod = pod(&json!({
        "initContainerStatuses": [{
            "name": "prepare", "image": "i", "imageID": "", "ready": true, "restartCount": 0,
            "state": {"terminated": {"exitCode": 0, "reason": "Completed"}},
        }],
        "containerStatuses": [{
            "name": "main", "image": "i", "imageID": "", "ready": true, "restartCount": 0,
            "state": {"running": {}},
        }],
    }));
    assert_eq!(log_targets(&pod), vec![current("prepare"), current("main")]);
}

#[test]
fn a_pod_with_no_status_has_no_logs() {
    let pod: Pod = serde_json::from_value(json!({"metadata": {"name": "p"}})).unwrap();
    assert!(log_targets(&pod).is_empty());
}

#[test]
fn a_previous_log_has_its_own_file() {
    assert_eq!(
        log_file("p", &previous("main")),
        std::path::Path::new("logs/p/main.previous.log")
    );
    assert_eq!(
        log_file("p", &current("main")),
        std::path::Path::new("logs/p/main.log")
    );
}

/// A series written through events.k8s.io/v1 leaves `lastTimestamp` and `count` null, and
/// `eventTime` is its first occurrence.
#[test]
fn a_series_is_dated_and_counted_by_its_latest_occurrence() {
    let event: Event = serde_json::from_value(json!({
        "metadata": {"name": "e", "creationTimestamp": "2026-10-21T00:44:50Z"},
        "involvedObject": {"kind": "TrinoCluster", "name": "trino"},
        "type": "Warning",
        "reason": "BuildRoleGroupConfigMap",
        "message": "Trino version 483 is not supported\n",
        "eventTime": "2026-10-21T00:44:50.000000Z",
        "series": {"count": 7, "lastObservedTime": "2026-10-21T00:46:20.000000Z"},
    }))
    .unwrap();

    let (when, line) = event_line(&event);

    assert_eq!(
        when.map(|t| t.to_string()).as_deref(),
        Some("2026-10-21T00:46:20Z")
    );
    assert_eq!(
        line,
        "2026-10-21T00:46:20Z  Warning  TrinoCluster/trino  BuildRoleGroupConfigMap: Trino version 483 is not supported (x7)"
    );
}

#[test]
fn a_legacy_event_is_dated_by_its_last_timestamp() {
    let event: Event = serde_json::from_value(json!({
        "metadata": {"name": "e"},
        "involvedObject": {"kind": "Pod", "name": "p"},
        "type": "Normal",
        "reason": "Pulled",
        "message": "pulled",
        "lastTimestamp": "2026-10-21T01:00:00Z",
        "eventTime": "2026-10-21T00:59:58.123456Z",
        "count": 1,
    }))
    .unwrap();

    assert_eq!(
        event_line(&event).1,
        "2026-10-21T01:00:00Z  Normal  Pod/p  Pulled: pulled"
    );
}

/// Printed to the second whatever precision the cluster wrote, so the column lines up.
#[test]
fn a_fractional_timestamp_is_printed_to_the_second() {
    let event: Event = serde_json::from_value(json!({
        "metadata": {"name": "e"},
        "involvedObject": {"kind": "Pod", "name": "p"},
        "type": "Normal",
        "reason": "Scheduled",
        "message": "assigned",
        "eventTime": "2026-10-21T04:14:37.981142Z",
    }))
    .unwrap();

    assert_eq!(
        event_line(&event).1,
        "2026-10-21T04:14:37Z  Normal  Pod/p  Scheduled: assigned"
    );
}

/// Outside a Secret only the bookkeeping goes: an annotation can be what someone debugging needs.
#[test]
fn annotations_outside_a_secret_are_kept() {
    let mut config_map = json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {"name": "c", "annotations": {"example.com/note": "x"}},
    });
    redact(&mut config_map);
    assert_eq!(
        config_map["metadata"]["annotations"]["example.com/note"],
        "x"
    );
}

/// The kubelet answers 200 for a previous instance it has removed, with this text as the body.
#[test]
fn a_kubelet_message_in_place_of_a_log_is_recognised() {
    assert_eq!(
        kubelet_refusal(b"unable to retrieve container logs for containerd://e817db67\n")
            .as_deref(),
        Some("unable to retrieve container logs for containerd://e817db67")
    );
    assert_eq!(kubelet_refusal(b"starting at 04:15:20\n"), None);
    assert_eq!(kubelet_refusal(b""), None);
}
