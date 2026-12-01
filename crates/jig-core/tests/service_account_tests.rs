//! `as:` on a step: its requests and commands go out with a ServiceAccount's token, so a refusal
//! by RBAC can be claimed with `rejected:`.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::{Event, RejectionOutcome},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use tokio::sync::mpsc;

const TOKEN: &str = "mock-token-of-intruder-0123456789";

const FORBIDDEN: &str = "configmaps \"settings\" is forbidden: User \
                         \"system:serviceaccount:t:intruder\" cannot patch resource \"configmaps\"";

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

fn case_dir(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("service-account-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the target directory must be writable");
    for (file, content) in files {
        std::fs::write(dir.join(file), content).expect("the case directory must be writable");
    }
    dir
}

async fn run(reactor: Arc<MockReactor>, scenario: &str, dir: &Path) -> (bool, Vec<Event>) {
    let scenario: Scenario = yaml_serde::from_str(scenario).expect("the scenario must parse");
    let config: Config = yaml_serde::from_str("{}").expect("an empty config must parse");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor)
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config),
            dir,
            &opts(),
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

#[tokio::test]
async fn a_command_runs_with_the_service_account_s_token_and_never_prints_it() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("kubectl config view --raw", 0, TOKEN, "");
    let dir = case_dir("command", &[]);

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - run: kubectl config view --raw\n        as: tenant/intruder\n",
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let tenant = format!("{}-tenant", run_namespace(&events));
    let requests = reactor.token_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, format!("{tenant}/intruder"));
    assert!(
        requests[0].1 >= Duration::from_mins(10),
        "the TokenRequest API issues no shorter token: {:?}",
        requests[0].1
    );
    assert_eq!(
        reactor.requests(),
        [format!(
            "run kubectl config view --raw as {tenant}/intruder"
        )]
    );
    let printed = format!("{events:?}");
    assert!(!printed.contains(TOKEN), "{printed}");
    assert!(
        printed.contains("<secret token of tenant/intruder>"),
        "{printed}"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        Event::ActingAs { account, namespace, index: 0, .. }
            if account == "tenant/intruder" && *namespace == tenant
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        Event::StepStarted { label, .. } if label.ends_with(" as tenant/intruder")
    )));
}

/// The use the feature exists for: the identity is refused, and the step passes because of it.
#[tokio::test]
async fn a_patch_rbac_refuses_passes_with_rejected_forbidden() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "settings",
        yaml_serde::from_str("{metadata: {name: settings}}").unwrap(),
    );
    reactor.forbid_as("-tenant/intruder", "ConfigMap", "settings", FORBIDDEN);
    let dir = case_dir("patch", &[]);

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - patch: {apiVersion: v1, kind: ConfigMap, metadata: {name: settings}, data: {a: b}}\n        as: tenant/intruder\n        rejected: forbidden\n",
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let next = run_namespace(&events);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::RejectionAnswered {
            outcome: RejectionOutcome::Rejected,
            ..
        }
    )));
    assert_eq!(
        reactor.requests(),
        [format!(
            "patch ConfigMap/settings in {next} as {next}-tenant/intruder"
        )]
    );
}

/// Admission answers 403 Forbidden and `is forbidden` as RBAC does. RBAC allowed these requests, so
/// `forbidden` claimed nothing about the Role.
#[rstest::rstest]
#[case::pod_security(
    "pods \"settings\" is forbidden: violates PodSecurity \"restricted:latest\": privileged \
     (container \"main\" must not set securityContext.privileged=true)"
)]
#[case::quota(
    "configmaps \"settings\" is forbidden: exceeded quota: q, requested: count/configmaps=1, used: count/configmaps=1, limited: count/configmaps=1"
)]
#[case::scc(
    "pods \"settings\" is forbidden: unable to validate against any security context constraint: []"
)]
#[case::rbac_escalation(
    "roles.rbac.authorization.k8s.io \"settings\" is forbidden: user \
     \"system:serviceaccount:t:intruder\" (groups=[\"system:serviceaccounts\"]) is attempting to \
     grant RBAC permissions not currently held:\n{APIGroups:[\"\"], Resources:[\"secrets\"], \
     Verbs:[\"get\"]}"
)]
#[tokio::test]
async fn an_admission_refusal_is_not_forbidden(#[case] message: &str) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "settings",
        yaml_serde::from_str("{metadata: {name: settings}}").unwrap(),
    );
    reactor.forbid_as("-tenant/intruder", "ConfigMap", "settings", message);
    let dir = case_dir("admission", &[]);

    let (passed, events) = run(
        reactor,
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - patch: {apiVersion: v1, kind: ConfigMap, metadata: {name: settings}, data: {a: b}}\n        as: tenant/intruder\n        rejected: forbidden\n",
        &dir,
    )
    .await;

    assert!(!passed, "{events:#?}");
    let error = task_error(&events);
    assert!(
        error.starts_with(
            "ConfigMap/settings was rejected, but not with \"forbidden\" by the authorizer:\n403 \
             Forbidden: "
        ),
        "{error}"
    );
}

/// What kubectl prints for the same refusals: only the authorizer's line is `forbidden`.
#[rstest::rstest]
#[case::rbac(
    "Error from server (Forbidden): configmaps is forbidden: User \
     \"system:serviceaccount:t:intruder\" cannot list resource \"configmaps\" in API group \"\" in \
     the namespace \"t\"",
    true
)]
#[case::pod_security(
    "Error from server (Forbidden): error when creating \"STDIN\": pods \"p\" is forbidden: \
     violates PodSecurity \"restricted:latest\": privileged",
    false
)]
#[tokio::test]
async fn a_command_is_forbidden_only_with_the_authorizers_line(
    #[case] stderr: &str,
    #[case] passes: bool,
) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("kubectl get cm", 1, "", stderr);
    let dir = case_dir("kubectl-forbidden", &[]);

    let (passed, events) = run(
        reactor,
        "tasks:\n  - id: t\n    steps:\n      - run: kubectl get cm\n        as: intruder\n        rejected: forbidden\n",
        &dir,
    )
    .await;

    assert_eq!(passed, passes, "{events:#?}");
}

#[tokio::test]
async fn an_object_applied_as_the_account_is_deleted_by_jig_at_teardown() {
    let reactor = Arc::new(MockReactor::new());
    let dir = case_dir(
        "apply",
        &[(
            "own.yaml",
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: own\n  namespace: \"{{ namespaces.tenant }}\"\n",
        )],
    );

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - manifests: own.yaml\n        as: tenant/intruder\n",
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let tenant = format!("{}-tenant", run_namespace(&events));
    assert_eq!(
        reactor.requests(),
        [
            format!("apply ConfigMap/own in {tenant} as {tenant}/intruder"),
            format!("delete ConfigMap/own in {tenant}"),
        ]
    );
}

#[tokio::test]
async fn a_delete_goes_out_as_the_account() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "settings",
        yaml_serde::from_str("{metadata: {name: settings, uid: one}}").unwrap(),
    );
    let dir = case_dir("delete", &[]);

    let (passed, events) = run(
        reactor.clone(),
        "tasks:\n  - id: t\n    steps:\n      - delete: {apiVersion: v1, kind: ConfigMap, metadata: {name: settings}}\n        as: intruder\n",
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let namespace = run_namespace(&events);
    assert_eq!(
        reactor.requests(),
        [format!(
            "delete ConfigMap/settings in {namespace} as {namespace}/intruder"
        )]
    );
}

#[tokio::test]
async fn a_token_that_cannot_be_had_fails_the_step_naming_the_account() {
    let reactor = Arc::new(MockReactor::new());
    reactor.fail_token_request("/nobody");
    let dir = case_dir("no-token", &[]);

    let (passed, events) = run(
        reactor.clone(),
        "tasks:\n  - id: t\n    steps:\n      - run: kubectl get cm\n        as: nobody\n        rejected: forbidden\n",
        &dir,
    )
    .await;

    assert!(!passed, "a missing account is no refusal: {events:#?}");
    let next = run_namespace(&events);
    let error = task_error(&events);
    assert!(
        error.contains(&format!(
            "failed to request a token for ServiceAccount {next}/nobody"
        )),
        "{error}"
    );
    assert!(
        reactor.command_log().is_empty(),
        "{:?}",
        reactor.command_log()
    );
}

/// An expired token is answered 401, so a step outliving its token fails without saying why.
#[tokio::test]
async fn a_token_shorter_than_the_step_fails_before_the_step_runs() {
    let reactor = Arc::new(MockReactor::new());
    reactor.cap_tokens(Duration::from_secs(1));
    let dir = case_dir("short-token", &[]);

    let (passed, events) = run(
        reactor.clone(),
        "tasks:\n  - id: t\n    steps:\n      - run: kubectl get cm\n        as: intruder\n        rejected: forbidden\n",
        &dir,
    )
    .await;

    assert!(!passed, "{events:#?}");
    let error = task_error(&events);
    assert!(
        error.contains("issued a token for intruder valid for 1s, shorter than the"),
        "{error}"
    );
    assert!(
        reactor.command_log().is_empty(),
        "{:?}",
        reactor.command_log()
    );
}

/// A forbidden read would let an `absent` assertion pass.
#[tokio::test]
async fn a_file_with_an_assertion_is_not_applied_as_an_account() {
    let reactor = Arc::new(MockReactor::new());
    let dir = case_dir(
        "assertion",
        &[(
            "secret.yaml",
            "apiVersion: v1\nkind: Secret\nmetadata:\n  name: admin\n  labels:\n    jig.stackable.tech/assertion: absent\n",
        )],
    );

    let (passed, events) = run(
        reactor.clone(),
        "tasks:\n  - id: t\n    steps:\n      - manifests: secret.yaml\n        as: intruder\n",
        &dir,
    )
    .await;

    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains(
            "'as' does not go on a file with an assertion, and secret.yaml asserts Secret/admin"
        ),
        "{error}"
    );
    assert!(reactor.token_requests().is_empty());
}

#[test]
fn as_is_refused_where_jig_cannot_act_as_the_account() {
    let refused = |step: &str, expected: &str| {
        let yaml = format!("tasks:\n  - id: t\n    steps:\n      - {step}\n");
        let error = yaml_serde::from_str::<Scenario>(&yaml)
            .expect_err("the step must be refused")
            .to_string();
        assert!(error.contains(expected), "{step}: {error}");
    };
    refused(
        "run: {program: check.py, pod: p}\n        as: intruder",
        "'as' does not go on a 'program'",
    );
    refused(
        "check: {http: 'http://x', pod: p, response: {status: 200}}\n        as: intruder",
        "'as' does not go on an 'http' request",
    );
    refused(
        "check: {log: p, contains: [x]}\n        as: intruder",
        "'as' does not go on a 'log' step",
    );
    refused(
        "helm: {release: r, chart: ./c}\n        as: intruder",
        "'as' goes on a 'manifests', 'patch', 'delete', 'run' or 'check' step",
    );
    refused("run: x\n        as: a/b/c", "'as' takes '<name>'");
    refused("run: x\n        as: /b", "'as' takes '<name>'");
    refused(
        "run: x\n        as: tenant/intruder",
        "'as' names the namespace 'tenant', which 'namespaces' does not declare",
    );
}
