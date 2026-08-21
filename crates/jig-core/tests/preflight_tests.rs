use std::{collections::HashMap, path::PathBuf};

use anyhow::Result;
use jig_core::{
    config::{AllowEntry, Config, TestCase},
    facts::ClusterFacts,
    preflight::{Report, check_cluster_scoped_names},
    reactor::MockReactor,
};

fn case(scenario: &str) -> TestCase {
    let dir = PathBuf::from("tests/fixtures/preflight");
    TestCase {
        name: "nifi".to_string(),
        scenario_file: dir.join(scenario),
        dir,
    }
}

fn config() -> Config {
    Config {
        consts: HashMap::new(),
        dimensions: HashMap::new(),
        presets: HashMap::new(),
        default_preset: None,
        namespace: jig_core::config::NamespaceConfig::default(),
        cluster_scoped: jig_core::config::ClusterScopedConfig::default(),
    }
}

async fn run(config: &Config, scenario: &str, reactor: &MockReactor) -> Result<Report> {
    check_cluster_scoped_names(
        config,
        &[case(scenario)],
        &HashMap::new(),
        None,
        &ClusterFacts::detect(&[]),
        reactor,
    )
    .await
}

#[tokio::test]
async fn a_fixed_named_cluster_scoped_object_is_a_violation() {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");

    let report = run(&config(), "scenario-bad.yaml", &reactor).await.unwrap();

    assert_eq!(report.violations.len(), 1);
    let violation = &report.violations[0];
    assert_eq!(violation.kind, "AuthenticationClass");
    assert_eq!(violation.name, "nifi-users");
    assert_eq!(violation.task, "apply");
    assert_eq!(violation.path, "bad-name.yaml");
}

#[tokio::test]
async fn a_namespace_carrying_name_passes() {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");

    let report = run(&config(), "scenario-good.yaml", &reactor)
        .await
        .unwrap();

    assert!(report.is_empty(), "{:?}", report.violations);
}

#[tokio::test]
async fn a_namespaced_object_is_not_checked() {
    // The mock reports every kind as namespaced unless told otherwise, so the fixed name is fine.
    let reactor = MockReactor::new();

    let report = run(&config(), "scenario-bad.yaml", &reactor).await.unwrap();

    assert!(report.is_empty(), "{:?}", report.violations);
}

#[tokio::test]
async fn a_whitelisted_object_is_exempt() {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");

    let mut config = config();
    config.cluster_scoped.allow.push(AllowEntry {
        kind: "AuthenticationClass".to_string(),
        api_version: None,
        name: Some("nifi-users".to_string()),
    });

    let report = run(&config, "scenario-bad.yaml", &reactor).await.unwrap();

    assert!(report.is_empty(), "{:?}", report.violations);
}
