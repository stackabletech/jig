use std::{collections::HashMap, path::PathBuf};

use anyhow::Result;
use jig_core::{
    config::{AllowEntry, Config, KindEntry, RunConfig, TestCase},
    facts::ClusterFacts,
    preflight::{MissingKind, Report, check_cluster_scoped_names, check_kinds_served},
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
        operators: std::collections::BTreeMap::new(),
        teardown: None,
        consts: HashMap::new(),
        dimensions: HashMap::new(),
        presets: HashMap::new(),
        default_preset: None,
        namespace: jig_core::config::NamespaceConfig::default(),
        cluster_scoped: jig_core::config::ClusterScopedConfig::default(),
        unserved_kinds: jig_core::config::UnservedKindsConfig::default(),
    }
}

async fn run(config: &Config, scenario: &str, reactor: &MockReactor) -> Result<Report> {
    check_cluster_scoped_names(
        &RunConfig::from(config.clone()),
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
async fn a_cluster_scoped_object_declaring_a_namespace_is_a_warning() {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");

    let report = run(&config(), "scenario-namespaced.yaml", &reactor)
        .await
        .unwrap();

    assert!(!report.has_violations(), "{:?}", report.violations);
    assert_eq!(
        report.warnings,
        [
            "AuthenticationClass/auth-{{ namespace }} in namespaced-name.yaml (case nifi, task \
          apply) declares metadata.namespace {{ namespace }}, which the API server discards \
          because AuthenticationClass is cluster-scoped. Remove it: only the name keeps \
          combinations apart."
        ]
    );
}

#[tokio::test]
async fn a_declared_namespace_warns_once_when_a_dimension_varies_the_name() {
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

    let report = run(&config, "scenario-dimension-namespaced.yaml", &reactor)
        .await
        .unwrap();

    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
}

/// The same check `jig lint` makes, at the start of a run, since a run is where the missing
/// assertion goes unnoticed: the document applies and the step passes.
#[tokio::test]
async fn an_applied_document_declaring_status_warns_once_per_document() {
    let reactor = MockReactor::new();
    let config: Config = yaml_serde::from_str(
        r#"
dimensions:
  gate:
    values: ["on", "off"]
    default: "off"
"#,
    )
    .unwrap();

    let report = run(&config, "scenario-status.yaml", &reactor)
        .await
        .unwrap();

    assert_eq!(
        report.warnings,
        [
            "unlabelled-status.yaml (case nifi, task apply): StatefulSet/db-on-{{ namespace }} \
             declares status: and has no 'jig.stackable.tech/assertion' label, so it is applied \
             and the API server discards its status — label it to assert it"
        ]
    );
}

#[tokio::test]
async fn an_allow_listed_object_declaring_a_namespace_is_not_warned_about() {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");
    let mut config = config();
    config.cluster_scoped.allow.push(AllowEntry {
        kind: "AuthenticationClass".to_string(),
        api_version: None,
        name: None,
    });

    let report = run(&config, "scenario-namespaced.yaml", &reactor)
        .await
        .unwrap();

    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

#[tokio::test]
async fn a_declared_namespace_is_found_on_a_kind_the_case_installs() {
    let reactor = MockReactor::new();
    reactor.mark_scope_unresolvable("AuthenticationClass");

    let report = run(&config(), "scenario-crd-namespaced.yaml", &reactor)
        .await
        .unwrap();

    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].contains("declares metadata.namespace"),
        "{}",
        report.warnings[0]
    );
}

#[tokio::test]
async fn a_declared_namespace_that_is_not_a_string_is_shown_as_written() {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");

    let report = run(&config(), "scenario-number-namespace.yaml", &reactor)
        .await
        .unwrap();

    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].contains("declares metadata.namespace 3, which"),
        "{}",
        report.warnings[0]
    );
}

#[tokio::test]
async fn a_namespaced_object_declaring_its_namespace_is_not_warned_about() {
    let reactor = MockReactor::new();

    let report = run(&config(), "scenario-namespaced.yaml", &reactor)
        .await
        .unwrap();

    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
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

/// kube answers a kind it does not serve with a 404 dump, which says nothing the kind name does not.
#[tokio::test]
async fn a_kind_the_cluster_does_not_serve_is_named_without_the_discovery_error() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let report = run(&config(), "scenario-bad.yaml", &reactor).await.unwrap();

    assert_eq!(
        report.warnings,
        [
            "authentication.stackable.tech/v1alpha1/AuthenticationClass is not served yet, so its \
          scope was not checked. If it is cluster-scoped, its name must carry {{ namespace }} or be \
          listed under cluster_scoped.allow."
        ]
    );
}

#[tokio::test]
async fn an_allow_listed_kind_the_cluster_does_not_serve_says_it_is_allowed() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");
    let mut config = config();
    config.unserved_kinds.allow.push(KindEntry {
        kind: "AuthenticationClass".to_string(),
        api_version: None,
    });

    let report = run(&config, "scenario-bad.yaml", &reactor).await.unwrap();

    assert_eq!(
        report.warnings,
        [
            "authentication.stackable.tech/v1alpha1/AuthenticationClass is not served yet, which \
          unserved_kinds.allow permits, so its scope was not checked. If it is cluster-scoped, its \
          name must carry {{ namespace }} or be listed under cluster_scoped.allow."
        ]
    );
}

#[tokio::test]
async fn a_kind_the_case_installs_takes_its_scope_from_the_crd() {
    let reactor = MockReactor::new();
    reactor.mark_scope_unresolvable("AuthenticationClass");

    let report = run(&config(), "scenario-crd-first.yaml", &reactor)
        .await
        .unwrap();

    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.violations.len(), 1, "{:?}", report.violations);
    assert_eq!(report.violations[0].kind, "AuthenticationClass");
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
async fn a_file_reading_vars_is_still_checked() {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");

    let report = run(&config(), "scenario-vars.yaml", &reactor)
        .await
        .unwrap();

    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.violations.len(), 1, "{:?}", report.violations);
    assert_eq!(report.violations[0].name, "nifi-users");
}

#[tokio::test]
async fn an_assertion_only_file_reading_vars_is_not_warned_about() {
    let reactor = MockReactor::new();

    let report = run(&config(), "scenario-vars-assert.yaml", &reactor)
        .await
        .unwrap();

    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert!(report.violations.is_empty(), "{:?}", report.violations);
}

#[tokio::test]
async fn a_file_that_cannot_be_rendered_is_a_warning_not_a_silent_pass() {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("AuthenticationClass");

    let report = run(&config(), "scenario-unrenderable-first.yaml", &reactor)
        .await
        .unwrap();

    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].contains("unrenderable.yaml"),
        "the warning must name the file: {}",
        report.warnings[0]
    );
    assert_eq!(report.violations.len(), 1, "{:?}", report.violations);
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

async fn missing(
    config: &Config,
    scenario: &str,
    matrix: bool,
    reactor: &MockReactor,
) -> Result<Vec<MissingKind>> {
    check_kinds_served(
        &RunConfig::from(config.clone()),
        &[case(scenario)],
        &HashMap::new(),
        None,
        matrix,
        &ClusterFacts::detect(&[]),
        reactor,
    )
    .await
    .map(|check| check.missing)
}

#[tokio::test]
async fn a_kind_the_cluster_does_not_serve_is_reported_with_who_applies_it() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let found = missing(&config(), "scenario-bad.yaml", false, &reactor)
        .await
        .unwrap();

    assert_eq!(
        found,
        vec![MissingKind {
            api_version: "authentication.stackable.tech/v1alpha1".to_string(),
            kind: "AuthenticationClass".to_string(),
            case: "nifi".to_string(),
            task: "apply".to_string(),
            path: "bad-name.yaml".to_string(),
        }]
    );
}

#[tokio::test]
async fn a_kind_applied_from_a_file_reading_vars_is_reported() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let found = missing(&config(), "scenario-vars.yaml", false, &reactor)
        .await
        .unwrap();

    assert_eq!(found.len(), 1, "{found:?}");
}

#[tokio::test]
async fn a_served_kind_is_not_reported() {
    let reactor = MockReactor::new();

    assert!(
        missing(&config(), "scenario-bad.yaml", false, &reactor)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_kind_discovery_cannot_answer_for_is_not_reported() {
    // A refused discovery request says nothing about whether the CRD exists.
    let reactor = MockReactor::new();
    reactor.mark_scope_unresolvable("AuthenticationClass");

    assert!(
        missing(&config(), "scenario-bad.yaml", false, &reactor)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_crd_the_case_applies_first_covers_its_kind() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    assert!(
        missing(&config(), "scenario-crd-first.yaml", false, &reactor)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_crd_applied_only_by_a_task_needing_the_apply_does_not_cover_it() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let found = missing(&config(), "scenario-crd-after.yaml", false, &reactor)
        .await
        .unwrap();

    assert_eq!(found.len(), 1, "{found:?}");
}

#[tokio::test]
async fn a_command_that_may_run_first_could_install_it() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    assert!(
        missing(&config(), "scenario-run-first.yaml", false, &reactor)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_command_in_a_task_needing_the_apply_cannot_install_it() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let found = missing(&config(), "scenario-run-after.yaml", false, &reactor)
        .await
        .unwrap();

    assert_eq!(found.len(), 1, "{found:?}");
}

#[tokio::test]
async fn only_combinations_and_tasks_the_run_executes_are_checked() {
    // The apply task runs only under gate=on, and the default is off: a plain run never applies
    // the kind, so refusing it would refuse a run that cannot fail this way.
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let config: Config = yaml_serde::from_str(
        r#"
dimensions:
  gate:
    values: ["on", "off"]
    default: "off"
"#,
    )
    .unwrap();

    assert!(
        missing(&config, "scenario-if-gated.yaml", false, &reactor)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        missing(&config, "scenario-if-gated.yaml", true, &reactor)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_crd_later_in_the_same_file_does_not_cover_the_resource_before_it() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let found = missing(
        &config(),
        "scenario-crd-after-in-file.yaml",
        false,
        &reactor,
    )
    .await
    .unwrap();

    assert_eq!(found.len(), 1, "{found:?}");
}

#[tokio::test]
async fn a_crd_for_another_version_does_not_cover_it() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let found = missing(
        &config(),
        "scenario-crd-wrong-version.yaml",
        false,
        &reactor,
    )
    .await
    .unwrap();

    assert_eq!(found.len(), 1, "{found:?}");
}

#[tokio::test]
async fn a_command_earlier_in_the_same_task_could_install_it() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let found = missing(
        &config(),
        "scenario-run-earlier-in-task.yaml",
        false,
        &reactor,
    )
    .await
    .unwrap();

    assert!(found.is_empty(), "{found:?}");
}

#[tokio::test]
async fn a_command_later_in_the_same_task_cannot_install_it() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let found = missing(
        &config(),
        "scenario-run-later-in-task.yaml",
        false,
        &reactor,
    )
    .await
    .unwrap();

    assert_eq!(found.len(), 1, "{found:?}");
}

#[tokio::test]
async fn a_command_needing_the_apply_through_another_task_cannot_install_it() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let found = missing(&config(), "scenario-run-after-middle.yaml", false, &reactor)
        .await
        .unwrap();

    assert_eq!(found.len(), 1, "{found:?}");
}

#[tokio::test]
async fn a_file_that_does_not_render_first_could_install_anything() {
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");

    let found = missing(
        &config(),
        "scenario-unrenderable-first.yaml",
        false,
        &reactor,
    )
    .await
    .unwrap();

    assert!(found.is_empty(), "{found:?}");
}

#[tokio::test]
async fn a_listed_unserved_kind_is_let_through() {
    // The operator task's Deployment registers the CRD once running, which jig cannot see, so
    // without the entry this case is refused.
    let reactor = MockReactor::new();
    reactor.mark_not_served("AuthenticationClass");
    let mut config = config();

    let found = missing(&config, "scenario-operator-first.yaml", false, &reactor)
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");

    config.unserved_kinds.allow.push(KindEntry {
        kind: "AuthenticationClass".to_string(),
        api_version: Some("authentication.stackable.tech/v1alpha1".to_string()),
    });
    let found = missing(&config, "scenario-operator-first.yaml", false, &reactor)
        .await
        .unwrap();
    assert!(found.is_empty(), "{found:?}");
}
