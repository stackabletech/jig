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
