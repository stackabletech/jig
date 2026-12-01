//! `control:` beside a command's `rejected:`: the same command, changed, has to exit 0 first, on
//! every attempt, so a refusal from a dead port or a broken client does not pass.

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
use rstest::rstest;
use tokio::sync::mpsc;

const REFUSED: &str = "likely server has closed socket";
const COMMAND: &str = "./zkcli.sh";
const CONTROL: &str = "export 'MODE=tls'; ./zkcli.sh";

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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("command-control-{name}"));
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

fn task_error(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("a task must have failed")
}

fn controls(events: &[Event]) -> Vec<(String, Option<String>, i32)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ControlRan {
                command,
                account,
                exit_code,
                ..
            } => Some((command.clone(), account.clone(), *exit_code)),
            _ => None,
        })
        .collect()
}

fn shell_scenario(kind: &str) -> String {
    format!(
        "tasks:\n  - id: t\n    steps:\n      - {kind}: {COMMAND}\n        rejected: {REFUSED}\n        \
         control: {{env: {{MODE: tls}}}}\n"
    )
}

fn parse_error(step: &str) -> String {
    let yaml = format!("namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n{step}");
    yaml_serde::from_str::<Scenario>(&yaml)
        .expect_err("the scenario must not parse")
        .to_string()
}

#[rstest]
#[case::run("run")]
#[case::check("check")]
#[tokio::test]
async fn the_control_runs_first_and_the_refusal_then_passes(#[case] kind: &str) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(CONTROL, 0, "victim-data\n", "");
    reactor.set_command_result(COMMAND, 1, "", REFUSED);

    let (passed, events) = run(
        reactor.clone(),
        &shell_scenario(kind),
        &case_dir("passes", &[]),
    )
    .await;

    assert!(passed, "{events:#?}");
    let order: Vec<String> = reactor
        .command_log()
        .into_iter()
        .filter(|command| command.contains(COMMAND))
        .collect();
    assert_eq!(order, [CONTROL, COMMAND]);
    assert_eq!(controls(&events), [(CONTROL.to_string(), None, 0)]);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::RejectionAnswered {
            outcome: RejectionOutcome::Rejected,
            ..
        }
    )));
}

/// What a dead port does: the changed command fails as well, so the refusal is never believed.
#[tokio::test]
async fn a_run_whose_control_fails_fails_naming_the_control_and_never_runs_the_command() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(CONTROL, 1, "", "Connection refused");
    reactor.set_command_result(COMMAND, 1, "", REFUSED);

    let (passed, events) = run(
        reactor.clone(),
        &shell_scenario("run"),
        &case_dir("run-fails", &[]),
    )
    .await;

    assert!(!passed);
    assert_eq!(reactor.command_attempts(COMMAND), 0);
    assert_eq!(
        task_error(&events),
        format!(
            "control '{CONTROL}' exited with code 1: Connection refused, and it has to succeed \
             before the refusal means anything"
        )
    );
    assert_eq!(controls(&events), [(CONTROL.to_string(), None, 1)]);
}

/// A server still starting fails the control too, which a `check:` waits out, sending only the last
/// attempt's control.
#[tokio::test]
async fn a_check_retries_an_attempt_whose_control_fails() {
    let reactor = Arc::new(MockReactor::new());
    reactor.fail_command_times(CONTROL, 2);
    reactor.set_command_result(CONTROL, 0, "", "");
    reactor.set_command_result(COMMAND, 1, "", REFUSED);

    let (passed, events) = run(
        reactor.clone(),
        &shell_scenario("check"),
        &case_dir("check-retries", &[]),
    )
    .await;

    assert!(passed, "{events:#?}");
    assert_eq!(reactor.command_attempts(CONTROL), 3);
    assert_eq!(reactor.command_attempts(COMMAND), 1);
    assert_eq!(controls(&events), [(CONTROL.to_string(), None, 0)]);
    let retried = events.iter().find_map(|event| match event {
        Event::AssertionRetrying { detail, .. } => Some(detail.clone()),
        _ => None,
    });
    assert_eq!(
        retried.as_deref(),
        Some(
            "control 'export 'MODE=tls'; ./zkcli.sh' exited with code 1: mock: export 'MODE=tls'; \
             ./zkcli.sh not ready yet, and it has to succeed before the refusal means anything"
        )
    );
}

#[tokio::test]
async fn a_check_whose_control_never_succeeds_fails_at_the_deadline_with_no_rejection_outcome() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(CONTROL, 1, "", "Connection refused");
    reactor.set_command_result(COMMAND, 1, "", REFUSED);

    let (passed, events) = run(
        reactor.clone(),
        &shell_scenario("check"),
        &case_dir("check-fails", &[]),
    )
    .await;

    assert!(!passed);
    assert_eq!(reactor.command_attempts(COMMAND), 0);
    assert!(
        task_error(&events).starts_with(&format!(
            "control '{CONTROL}' exited with code 1: Connection refused"
        )),
        "{}",
        task_error(&events)
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::RejectionAnswered { .. })),
        "a refusal that never ran was neither refused nor accepted"
    );
}

/// The program's pod, container and arguments change; the program and its copy stay its own.
#[tokio::test]
async fn a_program_s_control_runs_in_its_own_pod_with_its_own_args_and_env() {
    let reactor = Arc::new(MockReactor::new());
    reactor.pass_unknown_commands();
    reactor.set_command_result_for_suffix("'/tmp/jig-zkcli.sh' 'plain'", 1, "", REFUSED);
    let dir = case_dir("program", &[("zkcli.sh", "#!/bin/sh\n")]);

    let (passed, events) = run(
        reactor.clone(),
        &format!(
            "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - run: {{program: zkcli.sh, \
             pod: tenant/client, args: [plain]}}\n        rejected: {REFUSED}\n        control: \
             {{pod: zk-0, container: zookeeper, args: [tls], env: {{KEYSTORE: /stackable/tls}}}}\n"
        ),
        &dir,
    )
    .await;

    assert!(passed, "{events:#?}");
    let control = reactor
        .command_log()
        .into_iter()
        .find(|command| command.ends_with("'tls'"))
        .expect("the control must have run");
    assert!(
        control.contains(" 'zk-0' --container='zookeeper' -- sh -c "),
        "{control}"
    );
    assert!(
        control.ends_with(" env 'KEYSTORE=/stackable/tls' '/tmp/jig-zkcli.sh' 'tls'"),
        "{control}"
    );
    assert_eq!(
        controls(&events)[0].0,
        "'KEYSTORE=/stackable/tls' zkcli.sh 'tls' (in zk-0)"
    );
}

/// A refusal by policy as one account, and its control as another the policy lets through.
#[tokio::test]
async fn a_shell_control_runs_as_its_own_service_account() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(
        "kubectl get secret victim",
        1,
        "",
        "denied by the policy engine",
    );
    let dir = case_dir("as", &[]);

    let (passed, events) = run(
        reactor.clone(),
        "namespaces: [tenant]\ntasks:\n  - id: t\n    steps:\n      - run: kubectl get secret victim\n        as: tenant/mallory\n        rejected: denied by the policy engine\n        control: {as: owner}\n",
        &dir,
    )
    .await;

    assert!(
        !passed,
        "the mock answers both alike, so the control is refused too"
    );
    let next = events
        .iter()
        .find_map(|event| match event {
            Event::ScenarioStarted { namespace, .. } => Some(namespace.clone()),
            _ => None,
        })
        .expect("the scenario must have started");
    assert_eq!(
        reactor.requests(),
        [format!("run kubectl get secret victim as {next}/owner")]
    );
    assert_eq!(
        controls(&events),
        [(
            "kubectl get secret victim".to_string(),
            Some("owner".to_string()),
            1
        )]
    );
}

/// `as: null` drops the step's identity, so the control runs with jig's.
#[tokio::test]
async fn a_control_with_as_null_runs_as_jig() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("kubectl get secret victim", 0, "", "");
    let dir = case_dir("as-null", &[]);

    let (_, events) = run(
        reactor.clone(),
        "tasks:\n  - id: t\n    steps:\n      - run: kubectl get secret victim\n        as: mallory\n        rejected: forbidden\n        control: {as: null}\n",
        &dir,
    )
    .await;

    let next = events
        .iter()
        .find_map(|event| match event {
            Event::ScenarioStarted { namespace, .. } => Some(namespace.clone()),
            _ => None,
        })
        .expect("the scenario must have started");
    assert_eq!(
        reactor.requests(),
        [format!("run kubectl get secret victim as {next}/mallory")],
        "only the command runs as mallory"
    );
    assert_eq!(
        reactor.command_attempts("kubectl get secret victim"),
        2,
        "the control ran first, as jig"
    );
    assert_eq!(controls(&events)[0].1.as_deref(), Some("jig"));
}

#[rstest]
#[case::without_rejected(
    "      - run: ./x.sh\n        control: {env: {A: b}}\n",
    "'control' beside a command goes with 'rejected'"
)]
#[case::empty(
    "      - run: ./x.sh\n        rejected: refused by policy\n        control: {}\n",
    "'control' takes a mapping of what the control changes"
)]
#[case::program_key_on_shell(
    "      - run: ./x.sh\n        rejected: refused by policy\n        control: {args: [a]}\n",
    "'control' beside a shell command changes as, env, not 'args'"
)]
#[case::as_on_program(
    "      - run: {program: x.sh, pod: p}\n        rejected: refused by policy\n        control: {as: mallory}\n",
    "'control' beside a 'program' changes pod, container, args, env, not 'as'"
)]
#[case::as_null_without_as(
    "      - run: ./x.sh\n        rejected: refused by policy\n        control: {as: null}\n",
    "'control' sets 'as: null', which runs it as jig, and the step has no 'as' to drop"
)]
#[case::same_as(
    "      - run: ./x.sh\n        as: mallory\n        rejected: refused by policy\n        control: {as: mallory}\n",
    "'control' sets 'as: mallory', which is the step's own 'as'"
)]
#[case::bad_env_name(
    "      - run: ./x.sh\n        rejected: refused by policy\n        control: {env: {A-B: c}}\n",
    "'control' 'env' takes variable names such as CLIENT_CERT"
)]
#[case::on_a_log(
    "      - run: {log: p, contains: [x]}\n        control: {env: {A: b}}\n",
    "'control' does not go on a 'log' step"
)]
#[case::undeclared_namespace(
    "      - run: ./x.sh\n        rejected: refused by policy\n        control: {as: other/owner}\n",
    "'as' names the namespace 'other', which 'namespaces' does not declare"
)]
#[case::control_pod_elsewhere(
    "      - run: {program: x.sh, pod: p}\n        rejected: refused by policy\n        control: {pod: other/p}\n",
    "'pod: other/p' names the namespace 'other'"
)]
fn a_control_jig_cannot_run_as_the_same_command_is_refused(
    #[case] step: &str,
    #[case] expected: &str,
) {
    let error = parse_error(step);
    assert!(error.contains(expected), "{error}");
}
