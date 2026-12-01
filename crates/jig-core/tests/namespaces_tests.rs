//! A case's `namespaces:`: created with the run and labelled like its namespace, read as
//! `{{ namespaces.<name> }}`, accepted wherever an object names its namespace, and torn down before
//! the run's own.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

fn opts() -> RunOptions {
    RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(20),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    }
}

/// A case directory holding `files`.
fn case_dir(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("namespaces-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the target directory must be writable");
    for (file, content) in files {
        std::fs::write(dir.join(file), content).expect("the case directory must be writable");
    }
    dir
}

async fn run_with(
    reactor: Arc<MockReactor>,
    scenario: &str,
    dir: &Path,
    opts: RunOptions,
) -> (bool, Vec<Event>) {
    let scenario: Scenario = yaml_serde::from_str(scenario).expect("the scenario must parse");
    let config: Config = yaml_serde::from_str("{}").expect("an empty config must parse");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor)
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config),
            dir,
            &opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the scenario must run");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    (result.passed, events)
}

async fn run(reactor: Arc<MockReactor>, scenario: &str, dir: &Path) -> (bool, Vec<Event>) {
    run_with(reactor, scenario, dir, opts()).await
}

fn run_namespace(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            Event::ScenarioStarted { namespace, .. } => Some(namespace.clone()),
            _ => None,
        })
        .expect("the scenario must have started")
}

fn task_error(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("a task must have failed")
}

/// What curl writes on stdout for an answer, as jig asks it to.
fn answer(status: u16, body: &str) -> String {
    let headers = format!("HTTP/1.1 {status} \r\n\r\n");
    format!(
        "{headers}{body}\n--jig-http-answer--\n{status}\n{}",
        headers.len()
    )
}

const TENANT_CONFIGMAP: &str = r#"
apiVersion: v1
kind: ConfigMap
metadata:
  name: settings
  namespace: "{{ namespaces.tenant }}"
"#;

#[tokio::test]
async fn each_namespace_is_created_after_the_run_s_own_with_its_labels_and_deleted_before_it() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("true", 0, "", "");
    let dir = case_dir("created", &[]);

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant, other]\ntasks:\n  - id: t\n    steps:\n      - run: \"true\"\n",
        &dir,
    )
    .await;

    let namespace = run_namespace(&events);
    let tenant = format!("{namespace}-tenant");
    let other = format!("{namespace}-other");
    assert!(passed, "{events:#?}");
    assert_eq!(
        reactor.created_namespaces(),
        [namespace.clone(), tenant.clone(), other.clone()]
    );
    assert_eq!(
        reactor.deleted_namespaces(),
        [other.clone(), tenant.clone(), namespace.clone()],
        "the case's namespaces go before the run's own"
    );
    let labels = reactor.namespace_labels();
    let run_label = ("jig.stackable.tech/run".to_string(), "testrun".to_string());
    assert_eq!(
        labels.iter().filter(|label| **label == run_label).count(),
        3,
        "every namespace carries the run's label, so `jig cleanup` finds it: {labels:?}"
    );
    let created: Vec<(String, String)> = events
        .iter()
        .filter_map(|event| match event {
            Event::NamespaceCreated { name, namespace } => Some((name.clone(), namespace.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        created,
        [("tenant".to_string(), tenant), ("other".to_string(), other)]
    );
}

#[tokio::test]
async fn a_template_reads_each_namespace_by_its_name() {
    let reactor = Arc::new(MockReactor::new());
    reactor.pass_unknown_commands();
    let dir = case_dir("template", &[]);

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - run: kubectl get cm -n {{ namespaces.tenant }}\n",
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let namespace = run_namespace(&events);
    assert_eq!(
        reactor.command_log(),
        [format!("kubectl get cm -n {namespace}-tenant")]
    );
}

/// The object goes where it says, and teardown deletes it there, before that namespace.
#[tokio::test]
async fn an_object_naming_one_of_the_case_s_namespaces_is_applied_and_deleted_there() {
    let reactor = Arc::new(MockReactor::new());
    let dir = case_dir("apply", &[("tenant.yaml", TENANT_CONFIGMAP)]);

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - manifests: tenant.yaml\n",
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let tenant = format!("{}-tenant", run_namespace(&events));
    assert_eq!(
        reactor.requests(),
        [
            format!("apply ConfigMap/settings in {tenant}"),
            format!("delete ConfigMap/settings in {tenant}"),
        ]
    );
}

#[tokio::test]
async fn an_object_naming_a_namespace_outside_the_case_fails_the_step_naming_the_case_s() {
    let reactor = Arc::new(MockReactor::new());
    let dir = case_dir(
        "foreign",
        &[(
            "foreign.yaml",
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: settings\n  namespace: kube-system\n",
        )],
    );

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - manifests: foreign.yaml\n",
        &dir,
    )
    .await;

    assert!(!passed);
    let namespace = run_namespace(&events);
    let error = task_error(&events);
    assert!(
        error.contains(&format!(
            "ConfigMap/settings declares namespace kube-system, which is not one of the case's \
             namespaces: {namespace}, {namespace}-tenant"
        )),
        "{error}"
    );
    assert!(reactor.requests().is_empty(), "{:?}", reactor.requests());
}

#[tokio::test]
async fn an_assertion_reads_the_namespace_it_declares_when_it_is_the_case_s() {
    let reactor = Arc::new(MockReactor::new());
    let dir = case_dir(
        "assert",
        &[(
            "assert.yaml",
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: settings\n  namespace: \"{{ namespaces.tenant }}\"\n  labels:\n    jig.stackable.tech/assertion: absent\n",
        )],
    );

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - manifests: assert.yaml\n",
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let tenant = format!("{}-tenant", run_namespace(&events));
    assert_eq!(reactor.reads(), [format!("ConfigMap/settings in {tenant}")]);
}

#[tokio::test]
async fn a_patch_and_a_delete_act_in_the_namespace_they_declare() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "settings",
        yaml_serde::from_str("{metadata: {name: settings, uid: one}}").unwrap(),
    );
    let dir = case_dir("patch-delete", &[]);

    let (passed, events) = run(
        reactor.clone(),
        r#"
namespaces: [tenant]
tasks:
  - id: t
    steps:
      - patch: {apiVersion: v1, kind: ConfigMap, metadata: {name: settings, namespace: "{{ namespaces.tenant }}"}, data: {a: b}}
      - delete: {apiVersion: v1, kind: ConfigMap, metadata: {name: settings, namespace: "{{ namespaces.tenant }}"}}
"#,
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let tenant = format!("{}-tenant", run_namespace(&events));
    assert_eq!(
        reactor.requests(),
        [
            format!("patch ConfigMap/settings in {tenant}"),
            format!("delete ConfigMap/settings in {tenant}"),
        ]
    );
}

/// The report names one directory per combination, so the others are inside it.
#[tokio::test]
async fn the_state_dump_holds_each_namespace_inside_the_run_s() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("false", 1, "", "");
    let dir = case_dir("dump", &[]);
    let dump_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("namespaces-dump-out");
    let _ = std::fs::remove_dir_all(&dump_dir);
    let mut opts = opts();
    opts.dump = Some(jig_core::dump::StateDump::new(dump_dir.clone()));

    let (passed, events) = run_with(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - run: \"false\"\n",
        &dir,
        opts,
    )
    .await;

    assert!(!passed);
    let namespace = run_namespace(&events);
    let dumps: Vec<String> = reactor
        .teardown_log()
        .into_iter()
        .filter(|line| line.starts_with("dump_namespace"))
        .collect();
    assert_eq!(
        dumps,
        [
            format!("dump_namespace {}", dump_dir.join(&namespace).display()),
            format!(
                "dump_namespace {}",
                dump_dir
                    .join(&namespace)
                    .join("namespaces")
                    .join("tenant")
                    .display()
            ),
        ]
    );
}

#[test]
fn a_namespace_name_that_cannot_end_a_namespace_or_be_read_by_a_template_is_refused() {
    for name in ["Tenant", "my-ns", "1st", "toolong12", ""] {
        let yaml = format!("namespaces: ['{name}']\ntasks: []\n");
        let error = yaml_serde::from_str::<Scenario>(&yaml)
            .expect_err("the name must be refused")
            .to_string();
        assert!(
            error.contains("needs 1 to 8 lowercase letters and digits, starting with a letter"),
            "{name}: {error}"
        );
    }
}

#[test]
fn a_namespace_declared_twice_is_refused() {
    let error = yaml_serde::from_str::<Scenario>("namespaces: [a, a]\ntasks: []\n")
        .expect_err("a repeated name must be refused")
        .to_string();
    assert!(error.contains("namespace 'a' is declared twice"), "{error}");
}

/// The attacker's pod sits in a namespace of its own, and the program is copied and run there.
#[tokio::test]
async fn a_program_runs_in_a_pod_of_another_of_the_case_s_namespaces() {
    let reactor = Arc::new(MockReactor::new());
    reactor.pass_unknown_commands();
    let dir = case_dir("program-pod", &[("probe.sh", "#!/bin/sh\n")]);

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - run: {program: probe.sh, pod: tenant/client, args: [x]}\n",
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let tenant = format!("{}-tenant", run_namespace(&events));
    let commands = reactor.command_log();
    let copy = commands
        .iter()
        .find(|command| command.starts_with("kubectl cp"))
        .expect("the program must have been copied");
    assert!(
        copy.starts_with(&format!("kubectl cp -n {tenant} ")),
        "{copy}"
    );
    assert!(copy.contains("'client:/tmp/jig-probe.sh'"), "{copy}");
    let exec = commands
        .iter()
        .find(|command| command.contains("/tmp/jig-probe.sh' 'x'"))
        .expect("the program must have run");
    assert!(
        exec.starts_with(&format!("kubectl exec -i -n {tenant} 'client' -- sh -c ")),
        "{exec}"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        Event::RunStarted { command, .. } if command == "probe.sh 'x' (in tenant/client)"
    )));
}

#[tokio::test]
async fn an_http_request_is_sent_from_a_pod_of_another_of_the_case_s_namespaces() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing("curl -q --config -", &[(0, &answer(200, "ok"), "")]);
    let dir = case_dir("http-pod", &[]);

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - run: {http: 'http://svc/', pod: tenant/client, response: {status: 200}}\n",
        &dir,
    )
    .await;

    let tenant = format!("{}-tenant", run_namespace(&events));
    let sent = reactor
        .command_log()
        .into_iter()
        .find(|command| command.contains("curl -q --config -"))
        .expect("the request must have been sent");
    assert!(
        sent.starts_with(&format!("kubectl exec -i -n '{tenant}' 'client' --")),
        "{sent}"
    );
    assert!(passed, "{events:#?}");
}

/// `daemonset/<name>` names no namespace the case declares, so it stays a workload in the run's.
#[tokio::test]
async fn an_http_request_s_workload_stays_in_the_run_s_namespace() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing("curl -q --config -", &[(0, &answer(200, "ok"), "")]);
    let dir = case_dir("http-workload", &[]);

    let (_, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - run: {http: 'http://svc/', pod: daemonset/opa, response: {status: 200}}\n",
        &dir,
    )
    .await;

    let next = run_namespace(&events);
    let sent = reactor
        .command_log()
        .into_iter()
        .find(|command| command.contains("curl -q --config -"))
        .expect("the request must have been sent");
    assert!(
        sent.starts_with(&format!("kubectl exec -i -n '{next}' 'daemonset/opa' --")),
        "{sent}"
    );
}

#[rstest::rstest]
#[case::program_elsewhere(
    "{program: probe.sh, pod: kube-system/coredns}",
    "'pod: kube-system/coredns' names the namespace 'kube-system', which 'namespaces' does not \
     declare. A step reaches pods in the case's own namespaces only"
)]
#[case::http_workload_elsewhere(
    "{http: 'http://svc/', pod: kube-system/daemonset/x, response: {status: 200}}",
    "'pod: kube-system/daemonset/x' names the namespace 'kube-system'"
)]
// Not a kind `kubectl exec` takes, so a misspelt or undeclared namespace rather than a workload.
#[case::http_pod_elsewhere(
    "{http: 'http://svc/', pod: kube-system/coredns, response: {status: 200}}",
    "'pod: kube-system/coredns' names the namespace 'kube-system'"
)]
#[case::templated_namespace(
    "{program: probe.sh, pod: '{{ namespaces.tenant }}/client'}",
    "has a template before the '/', and the namespace there is not rendered"
)]
#[case::program_without_a_pod(
    "{program: probe.sh, pod: tenant/}",
    "takes '<namespace>/<pod>' with the pod's name after the '/'"
)]
fn a_pod_in_a_namespace_the_case_does_not_declare_is_refused(
    #[case] command: &str,
    #[case] expected: &str,
) {
    let yaml =
        format!("namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - run: {command}\n");
    let error = yaml_serde::from_str::<Scenario>(&yaml)
        .expect_err("the pod must be refused")
        .to_string();
    assert!(error.contains(expected), "{error}");
}
