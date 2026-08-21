//! The one thing in `kube_reactor` that can be tested without a cluster: which URL a resource gets.
//!
//! `delete` built a namespaced path for every resource, so deleting a cluster-scoped one asked for a
//! URL that cannot exist, got a 404, and had it swallowed by the arm that means "owner-reference GC
//! got there first". Three objects survived 21 hours while every run reported clean. A fake client is
//! enough to catch it: no request is ever sent.

use jig_core::kube_reactor::api_for;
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
///
/// A pure function over a document, so the only way to know it walks one correctly is to hand it one.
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

/// A schema that refers to itself terminates.
///
/// `JSONSchemaProps` does exactly this, and every CRD carries it. The seen-set is keyed on the
/// schema name resolved for the property itself, so an object property has to contribute to it —
/// resolving an already-resolved node yields no name and leaves the set empty.
#[test]
fn a_self_referring_schema_does_not_recurse_forever() {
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

use k8s_openapi::api::core::v1::{PodCondition, PodStatus};

fn ready(status: &str, reason: Option<&str>, message: Option<&str>) -> PodStatus {
    PodStatus {
        conditions: Some(vec![PodCondition {
            type_: "Ready".to_string(),
            status: status.to_string(),
            reason: reason.map(str::to_string),
            message: message.map(str::to_string),
            ..Default::default()
        }]),
        ..Default::default()
    }
}

/// A pod whose containers are all up but whose readiness probe fails.
///
/// Every container is Running, so none carries a waiting or terminated reason, and the phase says
/// `Running` — true and useless. The Ready condition is the only place the kubelet says why, and a
/// failed readiness probe is the most ordinary way for a test to sit waiting.
#[test]
fn a_pod_running_but_not_ready_still_explains_itself() {
    let status = ready(
        "False",
        Some("ContainersNotReady"),
        Some("containers with unready status: [zookeeper]"),
    );

    let trouble = jig_core::kube_reactor::ready_condition_trouble(&status)
        .expect("a pod that is not Ready must say why");
    assert_eq!(trouble.0, "ContainersNotReady");
    assert!(
        trouble.1.contains("zookeeper"),
        "the message names the container: {trouble:?}"
    );
}

/// A finished Job's pod is Ready=False for the rest of its life and is not a problem.
#[test]
fn a_completed_pod_is_not_reported_as_trouble() {
    let status = ready("False", Some("PodCompleted"), None);
    assert!(
        jig_core::kube_reactor::ready_condition_trouble(&status).is_none(),
        "a completed pod must not be listed as trouble"
    );
}

/// A ready pod has nothing to explain, and a condition with no reason says nothing worth printing.
#[test]
fn a_ready_pod_and_a_reasonless_condition_report_nothing() {
    assert!(jig_core::kube_reactor::ready_condition_trouble(&ready("True", None, None)).is_none());
    assert!(jig_core::kube_reactor::ready_condition_trouble(&ready("False", None, None)).is_none());
}
