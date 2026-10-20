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

    assert!(!report.has_violations(), "{:?}", report.violations);
}

#[tokio::test]
async fn a_namespaced_object_is_not_checked() {
    // The mock reports every kind as namespaced unless told otherwise, so the fixed name is fine.
    let reactor = MockReactor::new();

    let report = run(&config(), "scenario-bad.yaml", &reactor).await.unwrap();

    assert!(!report.has_violations(), "{:?}", report.violations);
}

#[tokio::test]
async fn an_unresolvable_kind_is_a_warning_not_a_silent_pass() {
    // The kind's fixed name would be a violation, but the cluster cannot say whether it is
    // cluster-scoped — a CRD a task installs later. That must surface, not pass unchecked.
    let reactor = MockReactor::new();
    reactor.mark_scope_unresolvable("AuthenticationClass");

    let report = run(&config(), "scenario-bad.yaml", &reactor).await.unwrap();

    assert!(report.violations.is_empty(), "{:?}", report.violations);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].contains("AuthenticationClass"),
        "the warning must name the kind: {}",
        report.warnings[0]
    );
    assert!(
        report.warnings[0].contains("failed to discover API resource"),
        "the warning must carry the reason, or a permission error reads as a missing CRD: {}",
        report.warnings[0]
    );
}

#[tokio::test]
async fn a_document_gated_behind_a_dimension_is_still_checked() {
    // The fixed-named object renders only under gate=on, and the default is off. Finding it
    // proves the check walks every combination rather than the default one.
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");

    let config: Config = yaml_serde::from_str(
        r#"
dimensions:
  gate:
    values: ["on", "off"]
    default: "off"
"#,
    )
    .unwrap();

    let report = run(&config, "scenario-gated.yaml", &reactor).await.unwrap();

    assert_eq!(report.violations.len(), 1, "{:?}", report.violations);
    assert_eq!(report.violations[0].name, "nifi-users");
}

#[tokio::test]
async fn a_file_reading_vars_is_a_warning_not_a_silent_pass() {
    // The manifest's fixed name would be a violation, but the file reads {{ vars.server }} and so
    // cannot render before its task runs. That must surface as a warning, not pass unchecked.
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");

    let report = run(&config(), "scenario-vars.yaml", &reactor)
        .await
        .unwrap();

    assert!(report.violations.is_empty(), "{:?}", report.violations);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].contains("vars-name.yaml"),
        "the warning must name the file: {}",
        report.warnings[0]
    );
}

#[tokio::test]
async fn an_allowed_object_is_exempt() {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");

    let mut config = config();
    config.cluster_scoped.allow.push(AllowEntry {
        kind: "AuthenticationClass".to_string(),
        api_version: None,
        name: Some("nifi-users".to_string()),
    });

    let report = run(&config, "scenario-bad.yaml", &reactor).await.unwrap();

    assert!(!report.has_violations(), "{:?}", report.violations);
}
