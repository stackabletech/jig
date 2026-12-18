//! `jig.yaml`'s `operators:`: the operators a suite needs, installed before the first case when the
//! cluster lacks them, and never replaced or removed.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use jig_core::{
    config::{Config, TestCase},
    exclusive::{Conflict, NAMESPACE, RunLease, VERSIONS_KEY, lease_name},
    reactor::{MockReactor, Reactor},
    release,
    suite_operators::{
        Mismatch, Outcome, case_refusal, ensure, install_command, installed_command,
        mismatch_advice, parse_installed, stackablectl_refusal, wanted, wanted_at_release,
    },
};
use yaml_serde::Value;

const INSTALLED: &str = "stackablectl operator installed -o json --no-cache";
const LEASES: &str = "coordination.k8s.io/v1";

fn yaml(text: &str) -> Value {
    yaml_serde::from_str(text).expect("valid YAML in the test")
}

fn versions(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, version)| ((*name).to_string(), (*version).to_string()))
        .collect()
}

fn listed() -> BTreeMap<String, String> {
    versions(&[
        ("commons", "0.0.0-dev"),
        ("secret", "0.0.0-dev"),
        ("zookeeper", "0.0.0-dev"),
    ])
}

/// stackablectl's answer, in the shape 1.5 prints.
fn installed_json(pairs: &[(&str, &str)]) -> String {
    let releases: Vec<String> = pairs
        .iter()
        .map(|(name, version)| {
            format!(
                r#""{name}-operator":{{"name":"{name}-operator","version":"{version}","namespace":"stackable-operators","status":"deployed","lastUpdated":"2026-11-27 11:28:35 +0100 CET"}}"#
            )
        })
        .collect();
    format!("{{{}}}", releases.join(","))
}

/// An operator as `find_stackable` sees it: a CRD whose conversion webhook names
/// `<namespace>/<name>-operator`, the Service, and a running pod behind it logging `version`.
fn running_operator(reactor: &MockReactor, name: &str, namespace: &str, version: &str) {
    let service = format!("{name}-operator");
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        &format!("things.{name}.stackable.tech"),
        yaml(&format!(
            "metadata: {{name: things.{name}.stackable.tech}}
spec:
  group: {name}.stackable.tech
  conversion:
    webhook:
      clientConfig:
        service: {{namespace: {namespace}, name: {service}}}"
        )),
    );
    reactor.set_resource(
        "v1",
        "Service",
        &service,
        yaml(&format!(
            "metadata: {{name: {service}}}\nspec: {{selector: {{app: {service}}}}}"
        )),
    );
    let pod = format!("{service}-pod");
    reactor.set_resource(
        "v1",
        "Pod",
        &pod,
        yaml(&format!(
            "metadata: {{name: {pod}, labels: {{app: {service}}}}}
spec: {{containers: [{{name: {service}, image: {service}}}]}}
status:
  phase: Running
  containerStatuses: [{{name: {service}, image: {service}}}]"
        )),
    );
    reactor.set_log(
        &pod,
        &service,
        &format!("INFO Starting built_info.pkg_version=\"{version}\"\n"),
    );
}

async fn ensure_on(
    reactor: &MockReactor,
    wanted: &BTreeMap<String, String>,
    timeout: Duration,
) -> (anyhow::Result<Outcome>, Vec<BTreeMap<String, String>>) {
    let announced = Mutex::new(Vec::new());
    let outcome = ensure(
        reactor,
        wanted,
        Path::new("."),
        Instant::now() + timeout,
        Duration::from_millis(20),
        &|missing| {
            announced
                .lock()
                .expect("not poisoned")
                .push(missing.clone());
        },
    )
    .await;
    (outcome, announced.into_inner().expect("not poisoned"))
}

#[test]
fn operators_in_jig_yaml_map_each_operator_to_its_version() {
    let config: Config =
        yaml_serde::from_str("operators:\n  commons: 0.0.0-dev\n  zookeeper: 0.0.0-pr123\n")
            .unwrap();
    let none: Config = yaml_serde::from_str("{}").unwrap();

    assert_eq!(
        config.operators,
        versions(&[("commons", "0.0.0-dev"), ("zookeeper", "0.0.0-pr123")])
    );
    assert!(none.operators.is_empty());
}

#[test]
fn operator_flags_replace_a_version_and_leave_an_operator_out() {
    let wanted = wanted(
        &listed(),
        &[("zookeeper".to_string(), "0.0.0-pr123".to_string())],
        &["secret".to_string()],
    )
    .unwrap();

    assert_eq!(
        wanted,
        versions(&[("commons", "0.0.0-dev"), ("zookeeper", "0.0.0-pr123")])
    );
}

#[test]
fn operator_flags_naming_an_operator_jig_yaml_does_not_list_are_refused() {
    let unknown = wanted(
        &listed(),
        &[("kafka".to_string(), "1.0.0".to_string())],
        &[],
    )
    .unwrap_err()
    .to_string();
    let skipped = wanted(&listed(), &[], &["kafka".to_string()])
        .unwrap_err()
        .to_string();
    let none_listed = wanted(&BTreeMap::new(), &[], &["kafka".to_string()])
        .unwrap_err()
        .to_string();
    let both = wanted(
        &listed(),
        &[("secret".to_string(), "1.0.0".to_string())],
        &["secret".to_string()],
    )
    .unwrap_err()
    .to_string();

    assert_eq!(
        unknown,
        "--operator kafka=1.0.0 names an operator jig.yaml's 'operators:' does not list. It \
         lists commons, secret, zookeeper"
    );
    assert!(
        skipped.starts_with("--skip-operator kafka names"),
        "{skipped}"
    );
    assert!(none_listed.ends_with("It lists none"), "{none_listed}");
    assert_eq!(
        both,
        "secret is given to both --operator and --skip-operator"
    );
}

#[test]
fn stackablectl_names_an_operator_by_its_helm_release_without_the_suffix() {
    let installed = parse_installed(&installed_json(&[
        ("zookeeper", "26.11.0"),
        ("spark-k8s", "0.0.0-dev"),
    ]))
    .unwrap();

    assert_eq!(
        installed,
        versions(&[("spark-k8s", "0.0.0-dev"), ("zookeeper", "26.11.0")])
    );
    assert!(parse_installed("{}").unwrap().is_empty());
    assert!(parse_installed("no JSON").is_err());
}

#[test]
fn the_advice_for_several_mismatches_names_each_installed_version() {
    let mismatch = |operator: &str| Mismatch::Version {
        operator: operator.to_string(),
        installed: "26.11.0".to_string(),
        wanted: "0.0.0-dev".to_string(),
    };
    assert_eq!(
        mismatch_advice(&[mismatch("commons"), mismatch("zookeeper")]),
        "To go on, uninstall them, run with the installed versions (--operator \
         commons=26.11.0 --operator zookeeper=26.11.0), or test against what the cluster runs \
         with --skip-operator commons --skip-operator zookeeper, or --skip-release."
    );
}

#[test]
fn a_release_helm_marks_failed_is_not_installed() {
    let installed = parse_installed(
        &installed_json(&[("zookeeper", "0.0.0-dev"), ("kafka", "0.0.0-dev")]).replacen(
            r#""status":"deployed""#,
            r#""status":"failed""#,
            1,
        ),
    )
    .unwrap();

    assert_eq!(installed, versions(&[("kafka", "0.0.0-dev")]));
}

/// The retry after a failed install must not mistake the release that failed for one another run
/// installed.
#[tokio::test]
async fn a_failed_install_whose_release_helm_marks_failed_keeps_stackablectl_s_error() {
    let reactor = MockReactor::new();
    let failed = installed_json(&[("zookeeper", "0.0.0-dev")])
        .replace(r#""status":"deployed""#, r#""status":"failed""#);
    reactor.answer_commands_containing("operator installed", &[(0, "{}", ""), (0, &failed, "")]);
    reactor.set_command_result(
        "stackablectl operator install 'zookeeper=0.0.0-dev' --no-cache",
        1,
        "",
        "timed out waiting for the condition\n",
    );

    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "0.0.0-dev")]),
        Duration::from_secs(2),
    )
    .await;

    let error = format!("{:#}", outcome.expect_err("the install failed"));
    assert!(
        error.ends_with("exited 1: timed out waiting for the condition"),
        "{error}"
    );
}

#[test]
fn the_install_names_each_operator_with_its_version() {
    assert_eq!(
        install_command(&versions(&[
            ("commons", "0.0.0-dev"),
            ("zookeeper", "0.0.0-pr123")
        ])),
        "stackablectl operator install 'commons=0.0.0-dev' 'zookeeper=0.0.0-pr123' --no-cache"
    );
    assert_eq!(installed_command(), INSTALLED);
}

#[tokio::test]
async fn only_the_operators_the_cluster_lacks_are_installed_and_every_one_is_waited_for() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        INSTALLED,
        0,
        &installed_json(&[("commons", "0.0.0-dev")]),
        "",
    );
    let install =
        "stackablectl operator install 'secret=0.0.0-dev' 'zookeeper=0.0.0-dev' --no-cache";
    reactor.set_command_result(install, 0, "", "");
    for name in ["commons", "secret", "zookeeper"] {
        running_operator(&reactor, name, "stackable-operators", "0.0.0-dev");
    }

    let (outcome, announced) = ensure_on(&reactor, &listed(), Duration::from_secs(2)).await;

    assert_eq!(
        outcome.unwrap(),
        Outcome::Ready {
            installed: versions(&[("secret", "0.0.0-dev"), ("zookeeper", "0.0.0-dev")]),
            present: versions(&[("commons", "0.0.0-dev")]),
        }
    );
    assert_eq!(
        announced,
        [versions(&[
            ("secret", "0.0.0-dev"),
            ("zookeeper", "0.0.0-dev")
        ])]
    );
    assert_eq!(reactor.command_log(), [INSTALLED, install]);
}

#[tokio::test]
async fn operators_installed_at_their_versions_are_left_alone() {
    let reactor = MockReactor::new();
    let all = [
        ("commons", "0.0.0-dev"),
        ("secret", "0.0.0-dev"),
        ("zookeeper", "0.0.0-dev"),
    ];
    reactor.set_command_result(INSTALLED, 0, &installed_json(&all), "");
    for (name, version) in all {
        running_operator(&reactor, name, "stackable-operators", version);
    }

    let (outcome, announced) = ensure_on(&reactor, &listed(), Duration::from_secs(2)).await;

    assert_eq!(
        outcome.unwrap(),
        Outcome::Ready {
            installed: BTreeMap::new(),
            present: listed(),
        }
    );
    assert!(announced.is_empty());
    assert_eq!(reactor.command_log(), [INSTALLED]);
}

#[tokio::test]
async fn an_operator_at_another_version_refuses_the_run_and_nothing_is_installed() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        INSTALLED,
        0,
        &installed_json(&[("zookeeper", "26.11.0")]),
        "",
    );

    let (outcome, announced) = ensure_on(&reactor, &listed(), Duration::from_secs(2)).await;

    let Outcome::Refused(mismatches) = outcome.unwrap() else {
        panic!("an operator at another version must refuse the run");
    };
    assert_eq!(
        mismatches,
        [Mismatch::Version {
            operator: "zookeeper".to_string(),
            installed: "26.11.0".to_string(),
            wanted: "0.0.0-dev".to_string(),
        }]
    );
    assert_eq!(
        mismatches[0].to_string(),
        "zookeeper-operator 26.11.0 is installed and this run wants 0.0.0-dev"
    );
    assert_eq!(
        mismatch_advice(&mismatches),
        "To go on, uninstall it, run with the installed version (--operator \
         zookeeper=26.11.0), or test against what the cluster runs with --skip-operator \
         zookeeper, or --skip-release."
    );
    assert!(announced.is_empty());
    assert_eq!(reactor.command_log(), [INSTALLED]);
}

#[tokio::test]
async fn an_operator_serving_its_crds_from_another_namespace_refuses_the_run() {
    let reactor = MockReactor::new();
    reactor.set_command_result(INSTALLED, 0, "{}", "");
    running_operator(&reactor, "zookeeper", "default", "0.0.0-dev");

    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "0.0.0-dev")]),
        Duration::from_secs(2),
    )
    .await;

    assert_eq!(
        outcome.as_ref().unwrap(),
        &Outcome::Refused(vec![Mismatch::Elsewhere {
            operator: "zookeeper".to_string(),
            service: "default/zookeeper-operator".to_string(),
        }])
    );
    let Ok(Outcome::Refused(mismatches)) = outcome else {
        panic!("refused above")
    };
    assert_eq!(
        mismatch_advice(&mismatches),
        "To go on, test against what the cluster runs with --skip-operator zookeeper, or \
         --skip-release."
    );
    assert_eq!(reactor.command_log(), [INSTALLED]);
}

/// An operator removed from another namespace leaves behind the CRDs it registered, whose webhook
/// still names its Service there.
#[tokio::test]
async fn a_crd_naming_a_service_gone_from_another_namespace_does_not_refuse_the_install() {
    let reactor = MockReactor::new();
    reactor.set_command_result(INSTALLED, 0, "{}", "");
    let install = "stackablectl operator install 'zookeeper=0.0.0-dev' --no-cache";
    reactor.set_command_result(install, 0, "", "");
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "things.zookeeper.stackable.tech",
        yaml(
            "metadata: {name: things.zookeeper.stackable.tech}
spec:
  group: zookeeper.stackable.tech
  conversion:
    webhook:
      clientConfig:
        service: {namespace: default, name: zookeeper-operator}",
        ),
    );

    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "0.0.0-dev")]),
        Duration::from_millis(200),
    )
    .await;

    assert_eq!(
        format!("{:#}", outcome.unwrap_err()),
        "the suite's operators did not start: zookeeper-operator: serves no CRD yet, waiting for \
         0.0.0-dev"
    );
    assert_eq!(reactor.command_log(), [INSTALLED, install]);
}

#[tokio::test]
async fn an_operator_that_never_runs_its_version_fails_naming_what_it_runs() {
    let reactor = MockReactor::new();
    reactor.set_command_result(INSTALLED, 0, "{}", "");
    reactor.set_command_result(
        "stackablectl operator install 'zookeeper=0.0.0-dev' --no-cache",
        0,
        "",
        "",
    );
    running_operator(&reactor, "zookeeper", "stackable-operators", "26.11.0");

    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "0.0.0-dev")]),
        Duration::from_millis(200),
    )
    .await;

    let error = format!("{:#}", outcome.unwrap_err());
    assert_eq!(
        error,
        "the suite's operators did not start: zookeeper-operator: 26.11.0, waiting for 0.0.0-dev"
    );
}

#[tokio::test]
async fn a_failed_install_fails_with_stackablectl_s_error() {
    let reactor = MockReactor::new();
    reactor.set_command_result(INSTALLED, 0, "{}", "");
    reactor.set_command_result(
        "stackablectl operator install 'zookeeper=0.0.0-pr9' --no-cache",
        1,
        "",
        "no such chart version\n",
    );

    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "0.0.0-pr9")]),
        Duration::from_secs(2),
    )
    .await;

    assert_eq!(
        format!("{:#}", outcome.unwrap_err()),
        "installing zookeeper failed. If something else deployed one of them, such as Tilt, \
         --skip-operator <name> tests against that one: stackablectl operator install \
         'zookeeper=0.0.0-pr9' --no-cache exited 1: no such chart version"
    );
}

/// Two runs starting together both find the operators missing, and Helm fails the second install.
#[tokio::test]
async fn a_failed_install_carries_on_when_another_run_installed_the_operators_meanwhile() {
    let reactor = MockReactor::new();
    reactor.answer_commands_containing(
        "operator installed",
        &[
            (0, "{}", ""),
            (0, &installed_json(&[("zookeeper", "0.0.0-dev")]), ""),
        ],
    );
    reactor.set_command_result(
        "stackablectl operator install 'zookeeper=0.0.0-dev' --no-cache",
        1,
        "",
        "cannot re-use a name that is still in use\n",
    );
    running_operator(&reactor, "zookeeper", "stackable-operators", "0.0.0-dev");

    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "0.0.0-dev")]),
        Duration::from_secs(2),
    )
    .await;

    assert!(matches!(outcome, Ok(Outcome::Ready { .. })), "{outcome:?}");
}

#[test]
fn a_suite_installing_operators_cannot_have_a_case_installing_its_own() {
    let dir = std::env::temp_dir().join(format!("jig-suite-operators-{}", std::process::id()));
    let write = |name: &str, scenario: &str| {
        let case_dir = dir.join(name);
        std::fs::create_dir_all(&case_dir).unwrap();
        let file = case_dir.join(format!("{name}.yaml"));
        std::fs::write(&file, scenario).unwrap();
        TestCase {
            name: name.to_string(),
            dir: case_dir,
            scenario_file: file,
        }
    };
    let plain = write("smoke", "tasks: []\n");
    let upgrade = write(
        "upgrade",
        "exclusive: true\noperators:\n  release: \"26.7\"\n  install: [zookeeper]\ntasks: []\n",
    );
    let config: Config = yaml_serde::from_str("operators: {zookeeper: 0.0.0-dev}").unwrap();
    let without: Config = yaml_serde::from_str("{}").unwrap();

    let both = [plain, upgrade];

    let refusal = case_refusal(&config, &both).unwrap();

    assert!(
        refusal.contains("Move case upgrade to a suite"),
        "{refusal}"
    );
    assert_eq!(case_refusal(&config, &both[..1]), None);
    assert_eq!(case_refusal(&without, &both), None);
    let findings = jig_core::lint::lint(&config, &both);
    assert!(
        findings
            .iter()
            .any(|finding| finding.location == "jig.yaml, operators"),
        "{findings:?}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_run_installing_operators_needs_stackablectl_on_path() {
    let empty = std::env::temp_dir().join(format!("jig-no-stackablectl-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();

    let refusal = stackablectl_refusal(&listed(), Some(empty.as_os_str()));

    assert!(
        refusal.is_some_and(
            |refusal| refusal.contains("stackablectl is not an executable file on PATH")
        )
    );
    assert_eq!(
        stackablectl_refusal(&BTreeMap::new(), Some(empty.as_os_str())),
        None
    );
    std::fs::remove_dir_all(&empty).unwrap();
}

/// A Lease as another run wrote it while it needs `versions`.
fn lease_needing(run_id: &str, versions: &str) -> Value {
    yaml(&format!(
        "apiVersion: {LEASES}
kind: Lease
metadata:
  name: {name}
  namespace: {NAMESPACE}
  labels: {{app.kubernetes.io/managed-by: jig, jig.stackable.tech/run: {run_id}}}
  annotations: {{{VERSIONS_KEY}: \"{versions}\"}}
spec: {{holderIdentity: {run_id}, leaseDurationSeconds: 60, renewTime: \"{renewed}\"}}",
        name = lease_name(run_id),
        renewed = k8s_openapi::jiff::Timestamp::now(),
    ))
}

#[tokio::test]
async fn a_run_records_the_operator_versions_it_needs_on_its_lease() {
    let reactor = Arc::new(MockReactor::new());

    let (lease, _) = RunLease::acquire_with_operators(reactor.clone(), "aaaa1111", None, &listed())
        .await
        .unwrap()
        .unwrap();

    let written = reactor
        .get(NAMESPACE, LEASES, "Lease", &lease_name("aaaa1111"))
        .await
        .unwrap();
    assert_eq!(
        written["metadata"]["annotations"][VERSIONS_KEY].as_str(),
        Some("commons=0.0.0-dev,secret=0.0.0-dev,zookeeper=0.0.0-dev")
    );
    lease.release().await;
}

#[tokio::test]
async fn a_run_needing_another_version_of_an_operator_a_live_run_needs_is_refused() {
    let reactor = Arc::new(MockReactor::new());
    let other = lease_needing("bbbb2222", "commons=0.0.0-dev,zookeeper=26.11.0");
    reactor.set_resource(LEASES, "Lease", &lease_name("bbbb2222"), other);

    let conflict = RunLease::acquire_with_operators(reactor.clone(), "aaaa1111", None, &listed())
        .await
        .unwrap()
        .err()
        .unwrap();

    assert_eq!(
        conflict,
        Conflict::OperatorVersion {
            run_id: "bbbb2222".to_string(),
            operator: "zookeeper".to_string(),
            theirs: "26.11.0".to_string(),
            ours: "0.0.0-dev".to_string(),
        }
    );
    assert!(
        conflict.to_string().starts_with(
            "run bbbb2222 needs zookeeper-operator 26.11.0 and this run needs 0.0.0-dev"
        ),
        "{conflict}"
    );
    let names: Vec<String> = reactor
        .list(NAMESPACE, LEASES, "Lease", None)
        .await
        .unwrap()
        .iter()
        .filter_map(|lease| lease["metadata"]["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        names,
        [lease_name("bbbb2222")],
        "the refused run's Lease is deleted"
    );
}

#[tokio::test]
async fn runs_needing_the_same_versions_or_other_operators_share_the_cluster() {
    let reactor = Arc::new(MockReactor::new());
    let other = lease_needing("bbbb2222", "commons=0.0.0-dev,kafka=26.11.0");
    reactor.set_resource(LEASES, "Lease", &lease_name("bbbb2222"), other);

    let acquired =
        RunLease::acquire_with_operators(reactor.clone(), "aaaa1111", None, &listed()).await;

    assert!(acquired.unwrap().is_ok());
}

const DESCRIBE_26_11: &str = "stackablectl release describe '26.11' -o json --no-cache";

fn release_26_11(reactor: &MockReactor) {
    reactor.set_command_result(
        DESCRIBE_26_11,
        0,
        r#"{"products":{"commons":{"operatorVersion":"26.11.0"},"secret":{"operatorVersion":"26.11.0"},"zookeeper":{"operatorVersion":"26.11.0"}}}"#,
        "",
    );
}

async fn at_26_11(
    reactor: &MockReactor,
    listed: &BTreeMap<String, String>,
    overrides: &[(String, String)],
    skipped: &[String],
) -> anyhow::Result<Result<BTreeMap<String, String>, String>> {
    wanted_at_release(
        reactor,
        "26.11",
        listed,
        overrides,
        skipped,
        Path::new("."),
        Instant::now() + Duration::from_secs(2),
    )
    .await
}

#[tokio::test]
async fn a_release_gives_every_listed_operator_its_version_and_operator_flags_still_apply() {
    let reactor = MockReactor::new();
    release_26_11(&reactor);

    let all = at_26_11(&reactor, &listed(), &[], &[])
        .await
        .unwrap()
        .unwrap();
    let flagged = at_26_11(
        &reactor,
        &listed(),
        &[("zookeeper".to_string(), "0.0.0-pr123".to_string())],
        &["secret".to_string()],
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(
        all,
        versions(&[
            ("commons", "26.11.0"),
            ("secret", "26.11.0"),
            ("zookeeper", "26.11.0")
        ])
    );
    assert_eq!(
        flagged,
        versions(&[("commons", "26.11.0"), ("zookeeper", "0.0.0-pr123")])
    );
}

#[tokio::test]
async fn an_operator_the_release_does_not_have_is_an_error_naming_it() {
    let reactor = MockReactor::new();
    release_26_11(&reactor);
    let mut with_kafka = listed();
    with_kafka.insert("kafka".to_string(), "0.0.0-dev".to_string());

    let refusal = at_26_11(&reactor, &with_kafka, &[], &[])
        .await
        .unwrap()
        .unwrap_err();
    let skipped = at_26_11(&reactor, &with_kafka, &[], &["kafka".to_string()]).await;
    let overridden = at_26_11(
        &reactor,
        &with_kafka,
        &[("kafka".to_string(), "0.0.0-dev".to_string())],
        &[],
    )
    .await;

    assert!(
        refusal.starts_with("release 26.11 has no operator 'kafka'"),
        "{refusal}"
    );
    assert!(matches!(skipped, Ok(Ok(_))), "{skipped:?}");
    assert!(matches!(overridden, Ok(Ok(_))), "{overridden:?}");
}

/// A release stackablectl cannot describe is the tool's failure, which stops the run, rather than
/// a refusal of what the suite asked for.
#[tokio::test]
async fn a_release_stackablectl_cannot_describe_is_a_failure_not_a_refusal() {
    let reactor = MockReactor::new();
    reactor.set_command_result(DESCRIBE_26_11, 1, "", "no release '26.11'\n");

    let failed = at_26_11(&reactor, &listed(), &[], &[]).await;

    assert_eq!(
        format!("{:#}", failed.unwrap_err()),
        "stackablectl release describe '26.11' -o json --no-cache exited 1: no release '26.11'"
    );
}

const NOTICE: &str = "\n\nThe current stackablectl version (1.5.2) is out-of-date. The latest version \
                      available is 1.5.3\n";

#[tokio::test]
async fn stackablectl_s_update_notice_after_the_json_is_ignored() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        INSTALLED,
        0,
        &(installed_json(&[("zookeeper", "26.11.0")]) + NOTICE),
        "",
    );
    running_operator(&reactor, "zookeeper", "stackable-operators", "26.11.0");
    reactor.set_command_result(
        DESCRIBE_26_11,
        0,
        &format!(r#"{{"products":{{"zookeeper":{{"operatorVersion":"26.11.0"}}}}}}{NOTICE}"#),
        "",
    );

    let (installed, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "26.11.0")]),
        Duration::from_secs(2),
    )
    .await;
    let described = at_26_11(&reactor, &versions(&[("zookeeper", "0.0.0-dev")]), &[], &[])
        .await
        .expect("the release's versions should be read from the JSON before the notice");
    let for_the_step = release::release_versions(
        &reactor,
        "26.11",
        &["zookeeper".to_string()],
        None,
        Path::new("."),
        Instant::now() + Duration::from_secs(2),
    )
    .await
    .expect("the step's versions should be read from the JSON before the notice");

    assert_eq!(
        installed.expect("the installed operators should be read from the JSON before the notice"),
        Outcome::Ready {
            installed: BTreeMap::new(),
            present: versions(&[("zookeeper", "26.11.0")]),
        }
    );
    assert_eq!(described, Ok(versions(&[("zookeeper", "26.11.0")])));
    assert_eq!(for_the_step, versions(&[("zookeeper", "26.11.0")]));
}

/// What `ensure` fails with when the installed list prints `stdout`.
async fn installed_list_error(stdout: &str) -> String {
    let reactor = MockReactor::new();
    reactor.set_command_result(INSTALLED, 0, stdout, "");
    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "0.0.0-dev")]),
        Duration::from_secs(2),
    )
    .await;
    format!("{:#}", outcome.expect_err("the list cannot be read"))
}

#[tokio::test]
async fn an_installed_list_jig_cannot_read_names_the_command_and_quotes_its_output() {
    let notice_first = format!(
        "The current stackablectl version (1.5.2) is out-of-date.\n\n{}",
        installed_json(&[("zookeeper", "0.0.0-dev")])
    );
    let cut_off = r#"{"zookeeper-operator":{"name":"zookeeper-operator","version":"#;

    assert_eq!(
        installed_list_error(&notice_first).await,
        format!(
            "`{INSTALLED}` did not print a JSON object: expected value at line 1 column 1\n  \
             its output:\n    The current stackablectl version (1.5.2) is out-of-date.\n    \n    \
             {}",
            installed_json(&[("zookeeper", "0.0.0-dev")])
        )
    );
    assert_eq!(
        installed_list_error("true \nno JSON").await,
        format!(
            "`{INSTALLED}` did not print a JSON object: invalid type: boolean `true`, expected a \
             map at line 1 column 4\n  its output:\n    true \n    no JSON"
        )
    );
    assert_eq!(
        installed_list_error(cut_off).await,
        format!(
            "`{INSTALLED}` did not print a JSON object: EOF while parsing a value at line 1 \
             column {}\n  its output:\n    {cut_off}",
            cut_off.len()
        )
    );

    let reactor = MockReactor::new();
    reactor.set_command_result(
        INSTALLED,
        0,
        &format!("\n{}", installed_json(&[("zookeeper", "0.0.0-dev")])),
        "",
    );
    running_operator(&reactor, "zookeeper", "stackable-operators", "0.0.0-dev");
    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "0.0.0-dev")]),
        Duration::from_secs(2),
    )
    .await;
    assert!(matches!(outcome, Ok(Outcome::Ready { .. })), "{outcome:?}");
}

#[tokio::test]
async fn a_release_description_jig_cannot_read_is_a_failure_naming_the_command_and_quoting_it() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        DESCRIBE_26_11,
        0,
        r#"The current stackablectl version (1.5.2) is out-of-date.
{"products":{"commons":{"operatorVersion":"26.11.0"},"secret":{"operatorVersion":"26.11.0"},"zookeeper":{"operatorVersion":"26.11.0"}}}"#,
        "",
    );

    let failed = at_26_11(&reactor, &listed(), &[], &[]).await;
    let all_overridden = at_26_11(
        &reactor,
        &listed(),
        &[
            ("commons".to_string(), "0.0.0-dev".to_string()),
            ("secret".to_string(), "0.0.0-dev".to_string()),
            ("zookeeper".to_string(), "0.0.0-pr123".to_string()),
        ],
        &[],
    )
    .await;

    let error = format!("{:#}", failed.expect_err("the output cannot be read"));
    assert!(
        error.starts_with(&format!(
            "`{DESCRIBE_26_11}` did not print a JSON object: expected value at line 1 column 1\n  \
             its output:\n    The current stackablectl version (1.5.2) is out-of-date.\n"
        )),
        "{error}"
    );
    assert_eq!(
        all_overridden.expect("nothing is read from the release"),
        Ok(versions(&[
            ("commons", "0.0.0-dev"),
            ("secret", "0.0.0-dev"),
            ("zookeeper", "0.0.0-pr123")
        ]))
    );
}

/// What `wanted_at_release` answers when the describe prints `stdout` and `operators` are listed.
async fn described_as(
    stdout: &str,
    operators: &[&str],
    overrides: &[(String, String)],
) -> anyhow::Result<Result<BTreeMap<String, String>, String>> {
    let reactor = MockReactor::new();
    reactor.set_command_result(DESCRIBE_26_11, 0, stdout, "");
    let listed: BTreeMap<String, String> = operators
        .iter()
        .map(|name| ((*name).to_string(), "0.0.0-dev".to_string()))
        .collect();
    at_26_11(&reactor, &listed, overrides, &[]).await
}

#[tokio::test]
async fn a_release_description_of_a_changed_format_is_a_failure_and_a_missing_operator_stays_a_refusal()
 {
    let no_products = r#"{"release":"26.11"}"#;
    let renamed = r#"{"products":{"zookeeper":{"version":"26.11.0"}}}"#;
    let only_kafka = r#"{"products":{"kafka":{"operatorVersion":"26.11.0"}}}"#;

    let error = |result: anyhow::Result<Result<BTreeMap<String, String>, String>>| {
        format!("{:#}", result.expect_err("a changed format stops the run"))
    };
    assert_eq!(
        error(described_as(no_products, &["zookeeper"], &[]).await),
        format!(
            "`{DESCRIBE_26_11}` printed JSON jig cannot read: it has no `products` object\n  its \
             output:\n    {no_products}"
        )
    );
    assert_eq!(
        error(described_as(renamed, &["zookeeper"], &[]).await),
        format!(
            "`{DESCRIBE_26_11}` printed JSON jig cannot read: `products.zookeeper` has no string \
             `operatorVersion`\n  its output:\n    {renamed}"
        )
    );
    for operators in [["kafka", "zookeeper"], ["zookeeper", "kafka"]] {
        let failed = error(described_as(renamed, &operators, &[]).await);
        assert!(
            failed.contains("`products.zookeeper` has no string `operatorVersion`")
                && failed.contains(renamed),
            "{operators:?}: {failed}"
        );
    }

    let refusal = described_as(only_kafka, &["zookeeper"], &[])
        .await
        .expect("a missing operator is no failure")
        .expect_err("a missing operator is refused");
    assert_eq!(
        refusal,
        "release 26.11 has no operator 'zookeeper'. `stackablectl release describe 26.11` lists \
         its operators by the names stackablectl takes"
    );

    let overridden = described_as(
        no_products,
        &["zookeeper"],
        &[("zookeeper".to_string(), "0.0.0-pr123".to_string())],
    )
    .await;
    assert_eq!(
        overridden.expect("nothing is read from the release"),
        Ok(versions(&[("zookeeper", "0.0.0-pr123")]))
    );
}

#[tokio::test]
async fn an_installed_list_of_a_changed_format_names_the_command_quotes_it_and_names_the_entry() {
    let renamed =
        installed_json(&[("zookeeper", "0.0.0-dev")]).replace("\"version\"", "\"chartVersion\"");
    let names = [
        "airflow",
        "commons",
        "druid",
        "hbase",
        "hdfs",
        "hive",
        "kafka",
        "listener",
        "nifi",
        "opa",
        "secret",
        "spark-k8s",
        "superset",
        "trino",
        "zookeeper",
    ];
    let pairs: Vec<(&str, &str)> = names.iter().map(|name| (*name, "0.0.0-pr1234")).collect();
    let long = installed_json(&pairs).replace(" +0100 CET", ".482917305 +0100 CET");
    let last_renamed = format!(
        "{}{}",
        &long[..long
            .rfind("\"version\"")
            .expect("the last entry has a version")],
        long[long.rfind("\"version\"").expect("found above")..].replacen(
            "\"version\"",
            "\"chartVersion\"",
            1
        )
    );
    assert!(
        (2650..2850).contains(&last_renamed.len()),
        "{}",
        last_renamed.len()
    );

    assert_eq!(
        installed_list_error(&renamed).await,
        format!(
            "`{INSTALLED}` printed JSON jig cannot read: stackablectl listed zookeeper-operator \
             without a version\n  its output:\n    {renamed}"
        )
    );
    let error = installed_list_error(&last_renamed).await;
    assert_eq!(
        error,
        format!(
            "`{INSTALLED}` printed JSON jig cannot read: stackablectl listed zookeeper-operator \
             without a version\n  its output:\n    {}\n  (cut here: the output is {} bytes)",
            &last_renamed[..2048],
            last_renamed.len()
        )
    );
}

#[tokio::test]
async fn an_empty_output_is_called_empty_and_whitespace_is_quoted_as_it_is() {
    let reactor = MockReactor::new();
    reactor.set_command_result(DESCRIBE_26_11, 0, "", "");
    let described = at_26_11(&reactor, &listed(), &[], &[]).await;
    let for_the_step = release::release_versions(
        &reactor,
        "26.11",
        &["zookeeper".to_string()],
        None,
        Path::new("."),
        Instant::now() + Duration::from_secs(2),
    )
    .await;

    assert_eq!(
        installed_list_error("").await,
        format!("`{INSTALLED}` printed nothing, where jig reads a JSON object")
    );
    let expected = format!("`{DESCRIBE_26_11}` printed nothing, where jig reads a JSON object");
    assert_eq!(
        format!("{:#}", described.expect_err("nothing is no JSON")),
        expected
    );
    assert_eq!(
        format!("{:#}", for_the_step.expect_err("nothing is no JSON")),
        expected
    );
    assert_eq!(
        installed_list_error("\n").await,
        format!(
            "`{INSTALLED}` did not print a JSON object: EOF while parsing a value at line 2 column \
             0\n  its output:\n    "
        )
    );
}

const INSTALL_ZOOKEEPER: &str = "stackablectl operator install 'zookeeper=0.0.0-dev' --no-cache";

/// What `ensure` fails with when the install fails and the listing after it gives `listing`.
async fn failed_install_error(listing: std::result::Result<(i32, &str, &str), &str>) -> String {
    let reactor = MockReactor::new();
    reactor.set_command_result(INSTALLED, 0, "{}", "");
    reactor.change_command_result_after(INSTALLED, 1, listing);
    reactor.set_command_result(
        INSTALL_ZOOKEEPER,
        1,
        "",
        "Error: rendered manifests contain a resource that already exists\n",
    );
    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "0.0.0-dev")]),
        Duration::from_secs(2),
    )
    .await;
    format!("{:#}", outcome.expect_err("the install failed"))
}

#[tokio::test]
async fn a_failed_install_keeps_its_error_beside_a_failed_listing() {
    let notice_first = format!(
        "The current stackablectl version (1.5.2) is out-of-date.\n{}",
        installed_json(&[("zookeeper", "0.0.0-dev")])
    );
    let renamed =
        installed_json(&[("zookeeper", "0.0.0-dev")]).replace("\"version\"", "\"chartVersion\"");
    let install = format!(
        "installing zookeeper failed. If something else deployed one of them, such as Tilt, \
         --skip-operator <name> tests against that one: {INSTALL_ZOOKEEPER} exited 1: Error: \
         rendered manifests contain a resource that already exists; listing the installed \
         operators after it failed too: "
    );

    let unreadable = failed_install_error(Ok((0, &notice_first, ""))).await;
    let changed = failed_install_error(Ok((0, &renamed, ""))).await;
    let exited = failed_install_error(Ok((1, "", "connection refused\n"))).await;
    let not_run = failed_install_error(Err("no such file or directory")).await;

    assert!(
        unreadable.starts_with(&format!(
            "{install}`{INSTALLED}` did not print a JSON object"
        )),
        "{unreadable}"
    );
    assert!(
        unreadable.contains("\n    The current stackablectl version (1.5.2) is out-of-date."),
        "{unreadable}"
    );
    assert!(
        changed.starts_with(&format!(
            "{install}`{INSTALLED}` printed JSON jig cannot read: stackablectl listed \
             zookeeper-operator without a version"
        )) && changed.contains("chartVersion"),
        "{changed}"
    );
    assert_eq!(
        exited,
        format!("{install}{INSTALLED} exited 1: connection refused")
    );
    assert_eq!(
        not_run,
        format!("{install}failed to run {INSTALLED}: no such file or directory")
    );
}

#[tokio::test]
async fn a_long_output_is_quoted_only_in_part_and_keeps_the_parser_s_position() {
    let many_lines = (1..=10_000)
        .map(|n| format!("line {n} is no JSON"))
        .collect::<Vec<_>>()
        .join("\n");
    let error = installed_list_error(&many_lines).await;

    assert!(error.contains(&format!("`{INSTALLED}`")), "{error}");
    assert!(
        error.contains("\n    line 1 is no JSON\n    line 2 is no JSON\n"),
        "{error}"
    );
    assert!(!error.contains("line 21 is no JSON"), "{error}");
    assert!(
        error.ends_with(&format!(
            "\n  (cut here: the output is {} bytes)",
            many_lines.len()
        )),
        "{error}"
    );
    assert!(error.len() < many_lines.len() / 50, "{}", error.len());

    let long_value = "x".repeat(3000);
    let broken =
        format!(r#"{{"products":{{"zookeeper":{{"operatorVersion":"{long_value}"}} oops}}}}"#);
    let column = broken.find(" oops").expect("the break is there") + 2;
    let described = described_as(&broken, &["zookeeper"], &[]).await;
    let error = format!("{:#}", described.expect_err("the output cannot be read"));
    assert!(
        error.contains(&format!("at line 1 column {column}\n")),
        "{column}: {error}"
    );
    assert!(column > 3000, "{column}");
    assert!(
        error.ends_with(&format!(
            "\n    {}\n  (cut here: the output is {} bytes)",
            &broken[..2048],
            broken.len()
        )),
        "{error}"
    );
}

/// A pod of the Helm release stackablectl installs as `<name>-operator`, logging `version`.
fn released_pod(reactor: &MockReactor, name: &str, version: &str) {
    let release = format!("{name}-operator");
    let pod = format!("{release}-deployment-pod");
    reactor.set_resource(
        "v1",
        "Pod",
        &pod,
        yaml(&format!(
            "metadata: {{name: {pod}, labels: {{app.kubernetes.io/instance: {release}}}}}
spec: {{containers: [{{name: {release}, image: {release}}}]}}
status:
  phase: Running
  containerStatuses: [{{name: {release}, image: {release}}}]"
        )),
    );
    reactor.set_log(
        &pod,
        &release,
        &format!("INFO Starting built_info.pkg_version=\"{version}\"\n"),
    );
}

/// The CRDs of SDP 25.11 and older come from the Helm chart without a conversion webhook, so the
/// operator is found by the pods of its Helm release.
#[tokio::test]
async fn an_operator_whose_crds_serve_no_webhook_is_found_by_its_helm_release() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        INSTALLED,
        0,
        &installed_json(&[("zookeeper", "25.11.0")]),
        "",
    );
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "zookeeperclusters.zookeeper.stackable.tech",
        yaml(
            "metadata: {name: zookeeperclusters.zookeeper.stackable.tech}
spec: {group: zookeeper.stackable.tech}",
        ),
    );
    released_pod(&reactor, "zookeeper", "25.11.0");

    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "25.11.0")]),
        Duration::from_secs(2),
    )
    .await;

    assert!(matches!(outcome, Ok(Outcome::Ready { .. })), "{outcome:?}");
}

/// A CRD a removed local build registered still names its Service, which is gone, and leads to no
/// operator, so the release's pods are looked for as they are for the CRDs without a webhook.
#[tokio::test]
async fn a_crd_naming_a_service_that_is_gone_leaves_the_operator_to_its_helm_release() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        INSTALLED,
        0,
        &installed_json(&[("zookeeper", "25.11.0")]),
        "",
    );
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "zookeeperclusters.zookeeper.stackable.tech",
        yaml(
            "metadata: {name: zookeeperclusters.zookeeper.stackable.tech}
spec: {group: zookeeper.stackable.tech}",
        ),
    );
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "zookeeperznodes.zookeeper.stackable.tech",
        yaml(
            "metadata: {name: zookeeperznodes.zookeeper.stackable.tech}
spec:
  group: zookeeper.stackable.tech
  conversion:
    webhook:
      clientConfig:
        service: {namespace: default, name: zookeeper-operator}",
        ),
    );
    released_pod(&reactor, "zookeeper", "25.11.0");

    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "25.11.0")]),
        Duration::from_millis(300),
    )
    .await;

    assert!(matches!(outcome, Ok(Outcome::Ready { .. })), "{outcome:?}");
}

/// An operator of a later release registers its CRDs, webhook included, once it runs, so its pods
/// logging the version do not yet mean its kinds are served.
#[tokio::test]
async fn before_its_crds_are_registered_an_operator_s_pods_do_not_count() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        INSTALLED,
        0,
        &installed_json(&[("zookeeper", "26.11.0")]),
        "",
    );
    released_pod(&reactor, "zookeeper", "26.11.0");

    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "26.11.0")]),
        Duration::from_millis(300),
    )
    .await;

    let error = format!("{:#}", outcome.expect_err("no CRD serves the kinds yet"));
    assert!(
        error.contains("zookeeper-operator: serves no CRD yet, waiting for 26.11.0"),
        "{error}"
    );
}

/// Helm reports the wanted version and the pods run another build, such as one Tilt deployed over
/// the release. Nothing jig does changes that, so the run is refused at once instead of waiting
/// out the deadline.
#[tokio::test]
async fn an_installed_release_running_another_build_is_refused_at_once() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        INSTALLED,
        0,
        &installed_json(&[("zookeeper", "26.11.0")]),
        "",
    );
    running_operator(&reactor, "zookeeper", "stackable-operators", "0.0.0-dev");
    released_pod(&reactor, "zookeeper", "0.0.0-dev");

    let started = Instant::now();
    let (outcome, announced) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "26.11.0")]),
        Duration::from_secs(10),
    )
    .await;

    assert!(started.elapsed() < Duration::from_secs(5));
    let Ok(Outcome::Refused(mismatches)) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(
        mismatches,
        [Mismatch::Build {
            operator: "zookeeper".to_string(),
            wanted: "26.11.0".to_string(),
            running: "0.0.0-dev".to_string(),
        }]
    );
    assert_eq!(
        mismatches[0].to_string(),
        "zookeeper-operator 26.11.0 is installed, but its pods run 0.0.0-dev"
    );
    assert!(mismatch_advice(&mismatches).contains("--skip-operator zookeeper"));
    assert!(announced.is_empty());
}

/// An operator whose log the kubelet rotated: its Pod serves the CRDs and belongs to the Helm
/// release, runs `oci.stackable.tech/sdp/<name>-operator:<tag>`, and its log has no startup line.
fn rotated_operator(reactor: &MockReactor, name: &str, tag: &str) {
    let service = format!("{name}-operator");
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        &format!("things.{name}.stackable.tech"),
        yaml(&format!(
            "metadata: {{name: things.{name}.stackable.tech}}
spec:
  group: {name}.stackable.tech
  conversion:
    webhook:
      clientConfig:
        service: {{namespace: stackable-operators, name: {service}}}"
        )),
    );
    reactor.set_resource(
        "v1",
        "Service",
        &service,
        yaml(&format!(
            "metadata: {{name: {service}}}\nspec: {{selector: {{app: {service}}}}}"
        )),
    );
    let pod = format!("{service}-pod");
    let image = format!("oci.stackable.tech/sdp/{service}:{tag}");
    reactor.set_resource(
        "v1",
        "Pod",
        &pod,
        yaml(&format!(
            "metadata: {{name: {pod}, labels: {{app: {service}, app.kubernetes.io/instance: {service}}}}}
spec: {{containers: [{{name: {service}, image: '{image}'}}]}}
status:
  phase: Running
  containerStatuses: [{{name: {service}, image: '{image}'}}]"
        )),
    );
    reactor.set_log(
        &pod,
        &service,
        "INFO reconciled ZookeeperCluster test/simple-zk\n",
    );
}

/// The kubelet rotates the log of an operator that has run for hours, and its startup line with
/// the version goes. The image tag still says which release runs.
#[tokio::test]
async fn an_operator_whose_log_was_rotated_is_at_the_version_its_image_tag_names() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        INSTALLED,
        0,
        &installed_json(&[("zookeeper", "26.11.0")]),
        "",
    );
    rotated_operator(&reactor, "zookeeper", "26.11.0");

    let (outcome, announced) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "26.11.0")]),
        Duration::from_millis(500),
    )
    .await;

    assert!(matches!(outcome, Ok(Outcome::Ready { .. })), "{outcome:?}");
    assert!(announced.is_empty());
    assert_eq!(reactor.command_log(), [INSTALLED]);
}

/// A build Tilt deployed over a release runs an image tagged by Tilt, so with the log rotated the
/// tag still shows it is not the release.
#[tokio::test]
async fn a_rotated_log_does_not_hide_another_build_over_the_release() {
    let reactor = MockReactor::new();
    reactor.set_command_result(
        INSTALLED,
        0,
        &installed_json(&[("zookeeper", "26.11.0")]),
        "",
    );
    rotated_operator(&reactor, "zookeeper", "tilt-3f9a2c1e8b7d");

    let (outcome, _) = ensure_on(
        &reactor,
        &versions(&[("zookeeper", "26.11.0")]),
        Duration::from_secs(10),
    )
    .await;

    let Ok(Outcome::Refused(mismatches)) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(
        mismatches,
        [Mismatch::Build {
            operator: "zookeeper".to_string(),
            wanted: "26.11.0".to_string(),
            running: "tilt-3f9a2c1e8b7d".to_string(),
        }]
    );
}
