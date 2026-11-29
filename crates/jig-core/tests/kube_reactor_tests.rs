//! The one thing in `kube_reactor` that can be tested without a cluster: which URL a resource gets.
//!
//! `delete` built a namespaced path for every resource, so deleting a cluster-scoped one asked for a
//! URL that cannot exist, got a 404, and had it swallowed by the arm that means "owner-reference GC
//! got there first". Three objects survived 21 hours while every run reported clean. A fake client is
//! enough to catch it: no request is ever sent.

use jig_core::{kube_reactor::api_for, reactor::Instance};
use kube::{
    Client, Config,
    api::ApiResource,
    discovery::{ApiCapabilities, Scope},
};

// Needs a tokio runtime present even though no request is ever sent: the client wraps a tower
// buffer service, which spawns.
fn offline_client() -> Client {
    // Never contacted — only the URL it would build is under test.
    let config = Config::new(
        "http://127.0.0.1:1"
            .parse()
            .expect("the fixture must be valid"),
    );
    Client::try_from(config).expect("an offline client must be buildable")
}

fn caps(scope: Scope) -> ApiCapabilities {
    ApiCapabilities {
        scope,
        subresources: Vec::new(),
        operations: Vec::new(),
    }
}

fn secret_class() -> ApiResource {
    ApiResource {
        group: "secrets.stackable.tech".to_string(),
        version: "v1alpha1".to_string(),
        api_version: "secrets.stackable.tech/v1alpha1".to_string(),
        kind: "SecretClass".to_string(),
        plural: "secretclasses".to_string(),
    }
}

#[tokio::test]
async fn a_cluster_scoped_resource_gets_a_url_without_a_namespace() {
    let api = api_for(
        &offline_client(),
        &secret_class(),
        &caps(Scope::Cluster),
        "jig-zk-smoke-8cdb0000",
    );

    let url = api.resource_url();
    assert!(
        !url.contains("namespaces"),
        "a cluster-scoped resource must not be addressed through a namespace: {url}"
    );
    assert!(url.contains("secretclasses"), "{url}");
}

#[tokio::test]
async fn a_namespaced_resource_is_still_addressed_through_its_namespace() {
    let mut config_map = secret_class();
    config_map.kind = "ConfigMap".to_string();
    config_map.plural = "configmaps".to_string();

    let api = api_for(
        &offline_client(),
        &config_map,
        &caps(Scope::Namespaced),
        "jig-zk-smoke-8cdb0000",
    );

    let url = api.resource_url();
    assert!(url.contains("namespaces/jig-zk-smoke-8cdb0000"), "{url}");
}

/// The install side quotes every field it interpolates; the uninstall side must match, since both
/// build a line for a shell.
#[test]
fn the_uninstall_line_quotes_what_it_interpolates() {
    let line = jig_core::kube_reactor::helm_uninstall_command("a release", "a namespace");
    assert_eq!(
        line,
        "helm uninstall 'a release' --namespace 'a namespace' --ignore-not-found"
    );
}

/// The keyed lists a real schema declares, found through the `allOf`-wrapped `$ref` Kubernetes emits.
#[test]
fn keyed_lists_are_found_through_the_wrapped_reference() {
    let document = serde_json::json!({
        "components": { "schemas": {
            "io.k8s.api.apps.v1.StatefulSet": {
                "x-kubernetes-group-version-kind": [
                    {"group": "apps", "version": "v1", "kind": "StatefulSet"}
                ],
                "properties": {
                    "spec": {
                        "description": "the spec",
                        "allOf": [{"$ref": "#/components/schemas/io.k8s.api.apps.v1.StatefulSetSpec"}]
                    }
                }
            },
            "io.k8s.api.apps.v1.StatefulSetSpec": {
                "properties": {
                    "template": {
                        "allOf": [{"$ref": "#/components/schemas/io.k8s.api.core.v1.PodTemplateSpec"}]
                    }
                }
            },
            "io.k8s.api.core.v1.PodTemplateSpec": {
                "properties": {
                    "spec": {"allOf": [{"$ref": "#/components/schemas/io.k8s.api.core.v1.PodSpec"}]}
                }
            },
            "io.k8s.api.core.v1.PodSpec": {
                "properties": {
                    "containers": {
                        "type": "array",
                        "x-kubernetes-list-map-keys": ["name"],
                        "items": {"$ref": "#/components/schemas/io.k8s.api.core.v1.Container"}
                    }
                }
            },
            "io.k8s.api.core.v1.Container": {
                "properties": {
                    "env": {
                        "type": "array",
                        "x-kubernetes-list-map-keys": ["name"],
                        "items": {"$ref": "#/components/schemas/io.k8s.api.core.v1.EnvVar"}
                    }
                }
            },
            "io.k8s.api.core.v1.EnvVar": { "properties": { "name": {"type": "string"} } }
        }}
    });

    let keys = jig_core::kube_reactor::keys_for_kind(&document, "apps/v1", "StatefulSet");

    assert_eq!(
        keys.get("spec.template.spec.containers").map(Vec::as_slice),
        Some(["name".to_string()].as_slice()),
        "containers is keyed by name: {keys:?}"
    );
    assert_eq!(
        keys.get("spec.template.spec.containers.env")
            .map(Vec::as_slice),
        Some(["name".to_string()].as_slice()),
        "env inside a container is keyed too, which is the nesting that matters: {keys:?}"
    );
}

/// A schema that refers to itself is entered once, as `JSONSchemaProps` in every CRD does.
#[test]
fn a_self_reference_is_entered_once() {
    let document = serde_json::json!({
        "components": { "schemas": {
            "io.k8s.apiextensions.v1.CustomResourceDefinition": {
                "x-kubernetes-group-version-kind": [
                    {"group": "apiextensions.k8s.io", "version": "v1", "kind": "CustomResourceDefinition"}
                ],
                "properties": {
                    "schema": {
                        "allOf": [{"$ref": "#/components/schemas/io.k8s.apiextensions.v1.JSONSchemaProps"}]
                    }
                }
            },
            "io.k8s.apiextensions.v1.JSONSchemaProps": {
                "properties": {
                    // The self-reference, wrapped exactly as Kubernetes wraps it.
                    "not": {
                        "allOf": [{"$ref": "#/components/schemas/io.k8s.apiextensions.v1.JSONSchemaProps"}]
                    },
                    "ports": {
                        "type": "array",
                        "x-kubernetes-list-map-keys": ["port"],
                        "items": {"type": "object"}
                    }
                }
            }
        }}
    });

    let keys = jig_core::kube_reactor::keys_for_kind(
        &document,
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
    );

    // Terminating at all is the claim. The keyed list one level in proves it walked rather than
    // bailed out immediately.
    assert_eq!(
        keys.get("schema.ports").map(Vec::as_slice),
        Some(["port".to_string()].as_slice()),
        "the walk should reach the first level and stop at the cycle: {keys:?}"
    );
    assert!(
        !keys.keys().any(|k| k.matches("not").count() > 1),
        "the self-reference must be entered once, not repeatedly: {keys:?}"
    );
}

/// The failure report keeps only events seen within the last minute, and a series written through
/// events.k8s.io/v1 carries its first occurrence in `eventTime`, so an operator refusing on every
/// reconcile reads as old unless the series is consulted.
#[test]
fn a_repeating_event_is_aged_by_its_latest_occurrence() {
    let event: k8s_openapi::api::core::v1::Event = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "e", "creationTimestamp": "2026-10-21T00:44:50Z"},
        "involvedObject": {"kind": "TrinoCluster", "name": "trino"},
        "type": "Warning",
        "reason": "BuildRoleGroupConfigMap",
        "message": "Trino version 483 is not supported",
        "eventTime": "2026-10-21T00:44:50.000000Z",
        "series": {"count": 7, "lastObservedTime": "2026-10-21T00:46:20.000000Z"},
    }))
    .expect("the fixture must be a valid Event");
    let now: k8s_openapi::jiff::Timestamp = "2026-10-21T00:46:30Z"
        .parse()
        .expect("the fixture must be a valid timestamp");

    let reported = jig_core::cluster_status::cluster_event(&event, now);

    assert_eq!(reported.age, Some(std::time::Duration::from_secs(10)));
    assert_eq!(reported.count, 7);
    assert_eq!(reported.object, "TrinoCluster/trino");
}

/// A pod the scheduler cannot place has no container statuses, so its phase alone says `Pending`
/// and the cause is only in the `PodScheduled` condition.
#[test]
fn an_unschedulable_pod_reports_the_schedulers_reason() {
    let pod: k8s_openapi::api::core::v1::Pod = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "greedy"},
        "status": {
            "phase": "Pending",
            "conditions": [{
                "type": "PodScheduled",
                "status": "False",
                "reason": "Unschedulable",
                "message": "0/4 nodes are available: 1 node(s) had untolerated taint \
                    {node-role.kubernetes.io/control-plane: }, 3 Insufficient cpu. preemption: \
                    0/4 nodes are available: 1 Preemption is not helpful for scheduling, \
                    3 No preemption victims found for incoming pod.\n",
            }],
        },
    }))
    .expect("the fixture must be a valid Pod");

    let troubles = jig_core::cluster_status::pod_troubles(&pod);

    assert_eq!(troubles.len(), 1, "{troubles:?}");
    let line = troubles[0].to_string();
    assert!(
        line.starts_with(
            "Pod/greedy (-) Unschedulable: 0/4 nodes are available: 1 node(s) had untolerated \
             taint {node-role.kubernetes.io/control-plane: }, 3 Insufficient cpu."
        ),
        "{line}"
    );
    assert!(line.ends_with('…'), "{line}");
    assert!(!line.contains('\n'), "{line}");
}

/// A pod that is pending for any other reason, such as one the scheduler has not looked at yet,
/// keeps the phase.
#[test]
fn a_pending_pod_without_a_scheduling_verdict_reports_its_phase() {
    let pod: k8s_openapi::api::core::v1::Pod = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "fresh"},
        "status": {"phase": "Pending"},
    }))
    .expect("the fixture must be a valid Pod");

    let troubles = jig_core::cluster_status::pod_troubles(&pod);

    assert_eq!(
        troubles.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["Pod/fresh (-) Pending"]
    );
}

/// The kubelet keeps one stopped instance per container, so once the current one has stopped too,
/// the instance before it is gone and the current one has the log that says why.
#[test]
fn a_stopped_container_points_at_the_instance_whose_log_says_why() {
    let status = |name: &str, state: serde_json::Value, last: serde_json::Value| {
        serde_json::json!({
            "name": name, "image": "busybox", "imageID": "", "ready": false, "restartCount": 3,
            "state": state, "lastState": last,
        })
    };
    let terminated = serde_json::json!({"terminated": {"exitCode": 1, "reason": "Error"}});
    let pod: k8s_openapi::api::core::v1::Pod = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "crashing-0"},
        "status": {
            "phase": "Running",
            "containerStatuses": [
                status(
                    "waiting",
                    serde_json::json!({"waiting": {"reason": "CrashLoopBackOff"}}),
                    terminated.clone(),
                ),
                status("exited", terminated.clone(), terminated),
                status(
                    "pulling",
                    serde_json::json!({"waiting": {"reason": "ImagePullBackOff"}}),
                    serde_json::json!({}),
                ),
            ],
        },
    }))
    .expect("the fixture must be a valid Pod");

    let troubles = jig_core::cluster_status::pod_troubles(&pod);

    assert_eq!(
        troubles
            .iter()
            .map(|t| (t.container.as_str(), t.exited))
            .collect::<Vec<_>>(),
        [
            ("waiting", Some(Instance::Previous)),
            ("exited", Some(Instance::Current)),
            ("pulling", None),
        ]
    );
}

/// A crash loop spends part of every round running, and a deadline that falls then must still find
/// the container. One that is ready again has recovered from its restarts, and one that has never
/// restarted is starting up.
#[test]
fn a_running_container_is_listed_when_it_has_restarted_and_is_not_ready() {
    let status = |name: &str, ready: bool, restarts: i32, last: serde_json::Value| {
        serde_json::json!({
            "name": name, "image": "busybox", "imageID": "", "ready": ready,
            "restartCount": restarts,
            "state": {"running": {"startedAt": "2026-11-18T10:00:00Z"}}, "lastState": last,
        })
    };
    let crashed = serde_json::json!({"terminated": {"exitCode": 1, "reason": "Error"}});
    let pod: k8s_openapi::api::core::v1::Pod = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "zookeeper-server-default-0"},
        "status": {
            "phase": "Running",
            "conditions": [{"type": "Ready", "status": "False"}],
            "containerStatuses": [
                status("crashing", false, 4, crashed.clone()),
                status("recovered", true, 2, crashed),
                status("starting", false, 0, serde_json::json!({})),
            ],
        },
    }))
    .expect("the fixture must be a valid Pod");

    let troubles = jig_core::cluster_status::pod_troubles(&pod);

    assert_eq!(
        troubles.iter().map(ToString::to_string).collect::<Vec<_>>(),
        [
            "Pod/zookeeper-server-default-0 (crashing) Running: not ready, restarted 4 times (last: Error, exit code 1)"
        ]
    );
    assert_eq!(troubles[0].exited, Some(Instance::Previous));
}

/// A server whose wrapper script exits 0 after the server has crashed reads as `Completed`, and is
/// started again because its pod restarts on any exit. A finished init container or Job is not.
#[test]
fn a_completed_container_is_listed_only_when_it_will_be_started_again() {
    let pod = |name: &str, restart_policy: &str| -> k8s_openapi::api::core::v1::Pod {
        let completed = |name: &str| {
            serde_json::json!({
                "name": name, "image": "zookeeper", "imageID": "", "ready": false,
                "restartCount": 4,
                "state": {"terminated": {"exitCode": 0, "reason": "Completed"}},
                "lastState": {"terminated": {"exitCode": 0, "reason": "Completed"}},
            })
        };
        serde_json::from_value(serde_json::json!({
            "metadata": {"name": name},
            "spec": {"restartPolicy": restart_policy, "containers": []},
            "status": {
                "phase": "Running",
                "initContainerStatuses": [completed("prepare")],
                "containerStatuses": [completed("zookeeper")],
            },
        }))
        .expect("the fixture must be a valid Pod")
    };

    let server =
        jig_core::cluster_status::pod_troubles(&pod("zookeeper-server-default-0", "Always"));
    let job = jig_core::cluster_status::pod_troubles(&pod("migrate-abcde", "OnFailure"));
    let finished: k8s_openapi::api::core::v1::Pod = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "migrate-fghij"},
        "spec": {"restartPolicy": "Never", "containers": []},
        "status": {
            "phase": "Succeeded",
            "conditions": [{"type": "Ready", "status": "False", "reason": "PodCompleted"}],
            "containerStatuses": [{
                "name": "migrate", "image": "migrate", "imageID": "", "ready": false,
                "restartCount": 0,
                "state": {"terminated": {"exitCode": 0, "reason": "Completed"}},
            }],
        },
    }))
    .expect("the fixture must be a valid Pod");

    assert_eq!(
        server.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["Pod/zookeeper-server-default-0 (zookeeper) Completed: restarted 4 times"]
    );
    assert_eq!(server[0].exited, Some(Instance::Current));
    assert!(job.is_empty(), "{job:?}");
    let finished = jig_core::cluster_status::pod_troubles(&finished);
    assert!(finished.is_empty(), "{finished:?}");
}

fn completed_status(name: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name, "image": "vector", "imageID": "", "ready": false,
        "restartCount": 3,
        "state": {"terminated": {"exitCode": 0, "reason": "Completed"}},
        "lastState": {"terminated": {"exitCode": 0, "reason": "Completed"}},
    })
}

/// A native sidecar is started again after it exits, whatever the pod's own restart policy, so
/// its `Completed` is a crash. An ordinary init container in the same pod finished normally.
#[test]
fn a_completed_native_sidecar_is_listed() {
    let pod: k8s_openapi::api::core::v1::Pod = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "spark-driver"},
        "spec": {
            "restartPolicy": "Never",
            "initContainers": [
                {"name": "prepare"},
                {"name": "vector", "restartPolicy": "Always"},
            ],
            "containers": [],
        },
        "status": {
            "phase": "Pending",
            "initContainerStatuses": [completed_status("prepare"), completed_status("vector")],
        },
    }))
    .expect("the fixture must be a valid Pod");

    let troubles = jig_core::cluster_status::pod_troubles(&pod);
    assert_eq!(
        troubles.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["Pod/spark-driver (vector) Completed: restarted 3 times"]
    );
}

fn completed_at(name: &str, finished_at: &str) -> serde_json::Value {
    let mut status = completed_status(name);
    status["state"]["terminated"]["finishedAt"] = finished_at.into();
    status
}

/// Deleting a pod stops every container, so an exit 0 after the delete request is the shutdown a
/// test asked for. One from before the request is still a crash.
#[test]
fn a_container_that_exits_0_because_its_pod_is_deleted_is_not_listed() {
    let pod: k8s_openapi::api::core::v1::Pod = serde_json::from_value(serde_json::json!({
        "metadata": {
            "name": "zookeeper-server-default-0",
            "deletionTimestamp": "2026-11-27T10:00:30Z",
            "deletionGracePeriodSeconds": 30,
        },
        "spec": {
            "restartPolicy": "Always",
            "initContainers": [{"name": "vector", "restartPolicy": "Always"}],
            "containers": [],
        },
        "status": {
            "phase": "Running",
            "initContainerStatuses": [completed_at("vector", "2026-11-27T10:00:01Z")],
            "containerStatuses": [completed_at("zookeeper", "2026-11-27T09:59:50Z")],
        },
    }))
    .expect("the fixture must be a valid Pod");

    let troubles = jig_core::cluster_status::pod_troubles(&pod);
    assert_eq!(
        troubles.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["Pod/zookeeper-server-default-0 (zookeeper) Completed: restarted 3 times"]
    );
}

/// What a `run:` with `as:` hands its command: the cluster jig talks to, and nothing of jig's own
/// identity.
#[test]
fn a_service_account_s_kubeconfig_carries_the_cluster_and_the_token_only() {
    let mut config = kube::Config::new("https://203.0.113.7:6443".parse().unwrap());
    config.root_cert = Some(vec![b"not really DER".to_vec()]);
    config.auth_info = serde_json::from_value(serde_json::json!({
        "client-certificate-data": "amlnJ3M=",
        "client-key-data": "amlnJ3M=",
    }))
    .unwrap();

    let written =
        jig_core::kube_reactor::kubeconfig_for(&config, "jig-x-tenant", "the-token").unwrap();

    let parsed = kube::config::Kubeconfig::from_yaml(&written).expect("a valid kubeconfig");
    let cluster = parsed.clusters[0].cluster.as_ref().unwrap();
    assert_eq!(cluster.server.as_deref(), Some("https://203.0.113.7:6443/"));
    let ca = cluster.certificate_authority_data.as_deref().unwrap();
    let decoded: k8s_openapi::ByteString = serde_json::from_value(ca.into()).unwrap();
    let pem = String::from_utf8(decoded.0).unwrap();
    assert!(
        pem.starts_with("-----BEGIN CERTIFICATE-----\nbm90IHJlYWxseSBERVI=\n"),
        "{pem}"
    );
    let user = parsed.auth_infos[0].auth_info.as_ref().unwrap();
    assert!(user.client_certificate_data.is_none() && user.client_key_data.is_none());
    assert!(written.contains("token: the-token"), "{written}");
    let context = parsed.contexts[0].context.as_ref().unwrap();
    assert_eq!(context.namespace.as_deref(), Some("jig-x-tenant"));
}
