//! Cluster facts: properties of the cluster jig is pointed at, detected rather than declared.
//!
//! `openshift` was a *dimension* upstream, which meant every case carried a value for it and the
//! matrix expanded over something nobody chooses. It is a fact about the target, so jig sniffs it.

use std::collections::HashMap;

use jig_core::facts::ClusterFacts;

#[test]
fn openshift_is_detected_from_its_api_groups() {
    // A real OpenShift cluster serves a dozen of these; the check is that any exist.
    let facts = ClusterFacts::detect(&[
        "v1".to_string(),
        "apps/v1".to_string(),
        "route.openshift.io/v1".to_string(),
        "project.openshift.io/v1".to_string(),
    ]);
    assert!(facts.openshift);
}

#[test]
fn a_plain_cluster_is_not_openshift() {
    // Measured on the k3d cluster this is developed against: 47 groups, none of them openshift.io.
    let facts = ClusterFacts::detect(&[
        "v1".to_string(),
        "apps/v1".to_string(),
        "zookeeper.stackable.tech/v1alpha1".to_string(),
    ]);
    assert!(!facts.openshift);
}

#[test]
fn a_group_merely_containing_the_word_does_not_count() {
    // `openshift` has to be the API group's domain, not a substring of somebody's CRD group —
    // `openshift.example.com` is not OpenShift, and neither is a product called `openshiftly`.
    let facts = ClusterFacts::detect(&[
        "openshift.example.com/v1".to_string(),
        "notopenshift.io/v1".to_string(),
    ]);
    assert!(!facts.openshift);
}

#[test]
fn an_override_wins_over_detection() {
    // The escape hatch: detection can be wrong, or you may want the code path deliberately.
    let mut facts = ClusterFacts::detect(&["v1".to_string()]);
    assert!(!facts.openshift);

    facts
        .apply_overrides(&HashMap::from([(
            "openshift".to_string(),
            "true".to_string(),
        )]))
        .unwrap();
    assert!(facts.openshift);
    assert_eq!(facts.source_of("openshift"), "overridden");
}

#[test]
fn an_unknown_fact_is_rejected_rather_than_ignored() {
    // Same near-miss guard as `$jig/` directives and the assertion label: a typo that silently does
    // nothing would leave a run behaving differently from what was asked, with nothing to say so.
    let mut facts = ClusterFacts::detect(&["v1".to_string()]);
    let err = facts
        .apply_overrides(&HashMap::from([(
            "openshfit".to_string(),
            "true".to_string(),
        )]))
        .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("openshfit") && msg.contains("openshift"),
        "the error should name the typo and what is known: {msg}"
    );
}

#[test]
fn a_non_boolean_override_is_rejected() {
    let mut facts = ClusterFacts::detect(&["v1".to_string()]);
    let err = facts
        .apply_overrides(&HashMap::from([(
            "openshift".to_string(),
            "yes".to_string(),
        )]))
        .unwrap_err();
    assert!(format!("{err:#}").contains("true or false"));
}

#[test]
fn facts_report_how_they_were_arrived_at() {
    // Lars: print them, and make it clear why a step ran or was skipped. A value alone does not
    // explain itself — "false" reads very differently from "false, because nothing detected it".
    let facts = ClusterFacts::detect(&["v1".to_string()]);
    assert_eq!(facts.source_of("openshift"), "detected");

    let rendered = facts.summary();
    assert!(rendered.contains("openshift"), "{rendered}");
    assert!(rendered.contains("false"), "{rendered}");
    assert!(rendered.contains("detected"), "{rendered}");
}
