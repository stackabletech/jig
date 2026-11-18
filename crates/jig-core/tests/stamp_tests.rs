use std::collections::HashMap;

use jig_core::stamp::{Stamp, label_value};
use yaml_serde::Value;

fn dims(pairs: &[(&str, &str)]) -> HashMap<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
        .collect()
}

fn stamp() -> Stamp {
    Stamp::new(
        "zk-smoke",
        "a1b2c3d4",
        "jig-zk-smoke-9f8e7d6c",
        &dims(&[("zookeeper_version", "3.9.4"), ("use_server_tls", "true")]),
    )
}

fn labels_of(object: &Value) -> HashMap<String, String> {
    object["metadata"]["labels"]
        .as_mapping()
        .expect("the object must have labels")
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().unwrap_or_default().to_string(),
                v.as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn annotations_of(object: &Value) -> HashMap<String, String> {
    object["metadata"]["annotations"]
        .as_mapping()
        .expect("the object must have annotations")
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().unwrap_or_default().to_string(),
                v.as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn configmap() -> Value {
    yaml_serde::from_str("apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: demo\ndata:\n  a: b")
        .expect("the fixture must be valid")
}

#[test]
fn an_applied_object_carries_the_run_the_combination_and_the_task() {
    let mut object = configmap();
    stamp().apply_to(&mut object, "install-zookeeper", "zookeeper.yaml");
    let labels = labels_of(&object);

    assert_eq!(labels["app.kubernetes.io/managed-by"], "jig");
    assert_eq!(labels["jig.stackable.tech/case"], "zk-smoke");
    assert_eq!(labels["jig.stackable.tech/run"], "a1b2c3d4");
    assert_eq!(labels["jig.stackable.tech/task"], "install-zookeeper");
}

/// The namespace doubles as the combination identifier: it is already unique per combination, and for
/// a cluster-scoped object it is the only thing that says where the object came from.
#[test]
fn the_combination_label_is_the_namespace() {
    let mut object = configmap();
    stamp().apply_to(&mut object, "t", "f.yaml");
    assert_eq!(
        labels_of(&object)["jig.stackable.tech/combination"],
        "jig-zk-smoke-9f8e7d6c"
    );
}

/// One label per dimension, because a label value may not contain `=` or `,` and so cannot hold a
/// joined `zookeeper_version=3.9.4,use_server_tls=true`.
#[test]
fn each_dimension_gets_its_own_label() {
    let mut object = configmap();
    stamp().apply_to(&mut object, "t", "f.yaml");
    let labels = labels_of(&object);
    assert_eq!(labels["jig.stackable.tech/dim-zookeeper_version"], "3.9.4");
    assert_eq!(labels["jig.stackable.tech/dim-use_server_tls"], "true");
}

#[test]
fn annotations_carry_what_a_label_cannot() {
    let mut object = configmap();
    stamp().apply_to(&mut object, "t", "zookeeper.yaml");
    let annotations = annotations_of(&object);

    assert_eq!(annotations["jig.stackable.tech/manifest"], "zookeeper.yaml");
    assert_eq!(
        annotations["jig.stackable.tech/dimensions"],
        "use_server_tls=true, zookeeper_version=3.9.4"
    );
    // The flags that get you back to this combination, from an object found by selector.
    assert_eq!(
        annotations["jig.stackable.tech/reproduce"],
        "--set use_server_tls=true,zookeeper_version=3.9.4"
    );
}

/// An `image` dimension's value is a mapping, and its custom image is a registry reference with `/`
/// and `:` in it — illegal in a label value. The version is both legal and the thing anyone selects
/// on, so that is what the label carries.
#[test]
fn an_image_dimension_contributes_its_version_not_its_reference() {
    let mut dimensions = HashMap::new();
    dimensions.insert(
        "zookeeper_version".to_string(),
        yaml_serde::from_str::<Value>(
            "version: 3.9.5\ncustom_image: oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev",
        )
        .unwrap(),
    );
    let mut object = configmap();
    Stamp::new("smoke", "run1", "jig-smoke-1", &dimensions).apply_to(&mut object, "t", "f.yaml");

    assert_eq!(
        labels_of(&object)["jig.stackable.tech/dim-zookeeper_version"],
        "3.9.5"
    );
    assert_eq!(
        annotations_of(&object)["jig.stackable.tech/dimensions"],
        "zookeeper_version=3.9.5"
    );
}

/// Omitted rather than mangled: a label trimmed to fit would let two different values select as one,
/// which is the failure a selector cannot see.
#[test]
fn a_value_no_label_can_hold_is_left_off() {
    let long = "x".repeat(64);
    for illegal in ["has/slash", "has:colon", "-leading-dash", &long, ""] {
        assert_eq!(
            label_value(illegal),
            None,
            "{illegal:?} is not a label value"
        );
    }
    for legal in ["3.9.4", "true", "a", "zk-smoke", "a_b.c-d"] {
        assert_eq!(label_value(legal).as_deref(), Some(legal));
    }
}

#[test]
fn a_dimension_whose_value_cannot_be_a_label_still_reaches_the_annotation() {
    let mut object = configmap();
    Stamp::new(
        "smoke",
        "run1",
        "jig-smoke-1",
        &dims(&[("registry", "oci.stackable.tech/sdp")]),
    )
    .apply_to(&mut object, "t", "f.yaml");

    assert!(
        !labels_of(&object).contains_key("jig.stackable.tech/dim-registry"),
        "an illegal value must not become a label"
    );
    assert_eq!(
        annotations_of(&object)["jig.stackable.tech/dimensions"],
        "registry=oci.stackable.tech/sdp"
    );
}

/// The document is the specification; jig is only adding provenance to it.
#[test]
fn a_declared_label_is_not_overwritten() {
    let mut object: Value = yaml_serde::from_str(
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: demo\n  labels:\n    \
         app.kubernetes.io/managed-by: an-operator",
    )
    .unwrap();
    stamp().apply_to(&mut object, "t", "f.yaml");
    assert_eq!(
        labels_of(&object)["app.kubernetes.io/managed-by"],
        "an-operator"
    );
}

#[test]
fn an_object_without_metadata_gains_it() {
    let mut object: Value = yaml_serde::from_str("apiVersion: v1\nkind: ConfigMap").unwrap();
    stamp().apply_to(&mut object, "t", "f.yaml");
    assert_eq!(labels_of(&object)["jig.stackable.tech/case"], "zk-smoke");
}

/// The namespace is created before any task runs, so it has no task label — but it carries the rest,
/// which is what makes `-l jig.stackable.tech/run=<id>` find a whole invocation's namespaces.
#[test]
fn the_namespace_gets_everything_except_a_task() {
    let labels: HashMap<String, String> = stamp().labels(None).into_iter().collect();
    assert!(labels.contains_key("jig.stackable.tech/run"));
    assert!(labels.contains_key("jig.stackable.tech/case"));
    assert!(!labels.contains_key("jig.stackable.tech/task"));
}

/// The printed cleanup command has to select what the labels put on the namespace.
#[test]
fn the_run_selector_matches_the_namespace_label() {
    let selector = jig_core::stamp::run_selector("a1b2c3d4");
    let (key, value) = selector.split_once('=').expect("a selector is key=value");

    assert!(
        stamp()
            .labels(None)
            .contains(&(key.to_string(), value.to_string())),
        "{selector} is not among {:?}",
        stamp().labels(None)
    );
}

/// An overridden fact changes which tasks run, so the flags without it select something else.
#[test]
fn the_reproduce_annotation_keeps_an_overridden_fact() {
    let mut facts = jig_core::facts::ClusterFacts::detect(&[]);
    facts
        .apply_overrides(&HashMap::from([(
            "openshift".to_string(),
            "true".to_string(),
        )]))
        .unwrap();
    let mut object = configmap();
    stamp()
        .with_facts(&facts)
        .apply_to(&mut object, "t", "zookeeper.yaml");

    assert_eq!(
        annotations_of(&object)["jig.stackable.tech/reproduce"],
        "--set use_server_tls=true,zookeeper_version=3.9.4 --fact openshift=true"
    );
}

#[test]
fn the_reproduce_annotation_keeps_a_given_max_timeout() {
    let mut object = configmap();
    stamp()
        .with_max_timeout(Some(std::time::Duration::from_secs(45)))
        .apply_to(&mut object, "t", "zookeeper.yaml");

    assert_eq!(
        annotations_of(&object)["jig.stackable.tech/reproduce"],
        "--set use_server_tls=true,zookeeper_version=3.9.4 --max-timeout 45s"
    );
}
