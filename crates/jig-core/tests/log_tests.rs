//! `log:` on `run:` and `check:`: lines a container's log has to have or must not have, read through
//! the API from the pods a name, a workload or labels select.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
};
use rstest::rstest;
use tokio::sync::mpsc;
use yaml_serde::Value;

fn opts() -> RunOptions {
    RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(1),
        poll_interval: Duration::from_millis(20),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    }
}

fn parse(scenario: &str) -> anyhow::Result<Scenario> {
    Ok(yaml_serde::from_str(scenario)?)
}

async fn run(reactor: Arc<MockReactor>, scenario: &str) -> (bool, Vec<Event>) {
    let scenario = parse(scenario).expect("the scenario must parse");
    let config: Config = yaml_serde::from_str("{}").expect("an empty config must parse");
    let runner = Runner::new(reactor);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = runner
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config),
            Path::new("."),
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

fn step(step: &str) -> String {
    let indented = step
        .lines()
        .map(|line| format!("      {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("tasks:\n  - id: read\n    steps:\n{indented}\n")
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

fn retries(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::AssertionRetrying { detail, .. } => Some(detail.clone()),
            _ => None,
        })
        .collect()
}

fn reads(events: &[Event]) -> Vec<(String, String, usize, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::LogRead {
                pod,
                container,
                lines,
                cut,
                ..
            } => Some((pod.clone(), container.clone(), *lines, *cut)),
            _ => None,
        })
        .collect()
}

/// A pod with these containers, labels and restart count for every container.
fn pod(name: &str, containers: &[&str], labels: &[(&str, &str)], restarts: u64) -> Value {
    let specs: Vec<String> = containers
        .iter()
        .map(|container| format!("{{name: {container}}}"))
        .collect();
    let statuses: Vec<String> = containers
        .iter()
        .map(|container| format!("{{name: {container}, restartCount: {restarts}}}"))
        .collect();
    let labels: Vec<String> = labels
        .iter()
        .map(|(key, value)| format!("{key}: {value}"))
        .collect();
    yaml_serde::from_str(&format!(
        "apiVersion: v1\nkind: Pod\nmetadata: {{name: {name}, uid: uid-{name}, labels: {{{}}}}}\n\
         spec: {{containers: [{}]}}\nstatus: {{containerStatuses: [{}]}}\n",
        labels.join(", "),
        specs.join(", "),
        statuses.join(", ")
    ))
    .expect("the pod must parse")
}

fn with_pod(name: &str, containers: &[&str], labels: &[(&str, &str)]) -> Arc<MockReactor> {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("v1", "Pod", name, pod(name, containers, labels, 0));
    reactor
}

#[tokio::test]
async fn a_line_in_the_log_passes_and_the_read_is_reported() {
    let reactor = with_pod("scheduler-0", &["airflow"], &[]);
    reactor.set_log(
        "scheduler-0",
        "airflow",
        "starting\nDatabase migration done!\nready\n",
    );
    let (passed, events) = run(
        reactor,
        &step(
            "- run:\n    log: scheduler-0\n    contains: [\"migration done\"]\n    lacks: [Traceback]",
        ),
    )
    .await;
    assert!(passed, "{events:#?}");
    assert_eq!(
        reads(&events),
        [("scheduler-0".to_string(), "airflow".to_string(), 3, false)]
    );
}

#[tokio::test]
async fn a_missing_line_fails_a_run_with_the_end_of_the_log() {
    let reactor = with_pod("scheduler-0", &["airflow"], &[]);
    let log = (1..=8).fold(String::new(), |log, n| log + &format!("line {n}\n"));
    reactor.set_log("scheduler-0", "airflow", &log);
    let (passed, events) = run(
        reactor,
        &step("- run:\n    log: scheduler-0\n    contains: [\"migration done\"]"),
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains(
            "log of scheduler-0/airflow has no line containing \"migration done\" (8 lines read). \
             It ends with:\n  4 | line 4\n  5 | line 5\n  6 | line 6\n  7 | line 7\n  8 | line 8"
        ),
        "{error}"
    );
    assert!(!error.contains("line 3"), "{error}");
}

#[tokio::test]
async fn a_check_reads_until_the_line_is_written() {
    let reactor = with_pod("scheduler-0", &["airflow"], &[]);
    reactor.set_log("scheduler-0", "airflow", "starting\n");
    reactor.set_log_after(
        "scheduler-0",
        "airflow",
        Duration::from_millis(150),
        "starting\nmigration done\n",
    );
    let (passed, events) = run(
        reactor,
        &step("- check:\n    log: scheduler-0\n    contains: [\"migration done\"]"),
    )
    .await;
    assert!(passed, "{events:#?}");
    // Deduplicated, and without the excerpt, which would change with every line written.
    assert_eq!(
        retries(&events),
        ["log of scheduler-0/airflow has no line containing \"migration done\""]
    );
    assert_eq!(
        reads(&events).len(),
        1,
        "only the attempt that ended the step"
    );
}

#[tokio::test]
async fn a_forbidden_line_fails_a_check_at_once_with_the_line_before_it() {
    let reactor = with_pod("nifi-0", &["nifi"], &[]);
    let log: String = (1..=10)
        .map(|n| match n {
            4 | 6 | 7 | 9 => format!("ERROR FlowSynchronizationException {n}\n"),
            _ => format!("info {n}\n"),
        })
        .collect();
    reactor.set_log("nifi-0", "nifi", &log);
    let started = std::time::Instant::now();
    let (passed, events) = run(
        reactor,
        &step(
            "- check:\n    log: nifi-0\n    lacks: [{$jig/regex: '.*FlowSynchronizationException.*'}]\n  timeout: 30s",
        ),
    )
    .await;
    assert!(!passed);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "it must not poll to the deadline"
    );
    let error = task_error(&events);
    assert!(
        error.contains(
            "log of nifi-0/nifi has a line matching '.*FlowSynchronizationException.*', line 4:\n  \
             3 | info 3\n  4 | ERROR FlowSynchronizationException 4\n  5 | info 5\n  6 | ERROR \
             FlowSynchronizationException 6\n  7 | ERROR FlowSynchronizationException 7\n  and 1 \
             more"
        ),
        "{error}"
    );
}

/// An escape sequence the container never ends, such as an OSC without BEL, must not swallow the
/// lines after it, the forbidden one included.
#[rstest::rstest]
#[case::osc_to_the_next_line("x \x1b]0;title\nERROR boom\n")]
#[case::csi_to_the_next_line("x \x1b[12\nERROR boom\n")]
#[case::osc_in_the_line("x \x1b]0;title ERROR boom\n")]
#[tokio::test]
async fn an_unended_escape_sequence_hides_no_line_from_lacks(#[case] log: &str) {
    let reactor = with_pod("nifi-0", &["nifi"], &[]);
    reactor.set_log("nifi-0", "nifi", log);
    let (passed, events) = run(
        reactor,
        &step("- run:\n    log: nifi-0\n    lacks: [ERROR]"),
    )
    .await;
    assert!(!passed, "{events:#?}");
    assert!(
        task_error(&events).contains("log of nifi-0/nifi has a line containing \"ERROR\""),
        "{events:#?}"
    );
}

#[tokio::test]
async fn every_pod_a_label_selects_has_to_have_the_line() {
    let reactor = Arc::new(MockReactor::new());
    for name in ["druid-broker-0", "druid-router-0"] {
        reactor.set_resource(
            "v1",
            "Pod",
            name,
            pod(
                name,
                &["druid"],
                &[("app.kubernetes.io/instance", "derby-druid")],
                0,
            ),
        );
    }
    reactor.set_resource(
        "v1",
        "Pod",
        "other-0",
        pod(
            "other-0",
            &["druid"],
            &[("app.kubernetes.io/instance", "other")],
            0,
        ),
    );
    reactor.set_log("druid-broker-0", "druid", "User not found: nosuchuser\n");
    reactor.set_log("druid-router-0", "druid", "started\n");
    let (passed, events) = run(
        reactor,
        &step(
            "- run:\n    log: {labels: {app.kubernetes.io/instance: derby-druid}}\n    container: \
             druid\n    contains: [\"User not found: nosuchuser\"]",
        ),
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains("log of druid-router-0/druid has no line containing"),
        "{error}"
    );
    assert!(!error.contains("druid-broker-0"), "{error}");
    let read: Vec<String> = reads(&events).into_iter().map(|read| read.0).collect();
    assert_eq!(read, ["druid-broker-0", "druid-router-0"]);
}

#[tokio::test]
async fn a_selector_with_no_pod_fails_at_the_deadline_naming_it() {
    let reactor = Arc::new(MockReactor::new());
    let (passed, events) = run(
        reactor,
        &step("- check:\n    log: {labels: {spark-role: driver}}\n    contains: [done]"),
    )
    .await;
    assert!(!passed);
    assert!(
        task_error(&events).contains("pods with labels spark-role=driver selects no pod"),
        "{}",
        task_error(&events)
    );
}

#[tokio::test]
async fn a_job_reads_the_pods_its_selector_selects() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "batch/v1",
        "Job",
        "spark-pi",
        yaml_serde::from_str(
            "apiVersion: batch/v1\nkind: Job\nmetadata: {name: spark-pi}\nspec: {selector: \
             {matchLabels: {batch.kubernetes.io/controller-uid: abc}}}\n",
        )
        .expect("the job must parse"),
    );
    reactor.set_resource(
        "v1",
        "Pod",
        "spark-pi-x",
        pod(
            "spark-pi-x",
            &["spark-submit"],
            &[("batch.kubernetes.io/controller-uid", "abc")],
            0,
        ),
    );
    reactor.set_log("spark-pi-x", "spark-submit", "Spark Command: /bin/java\n");
    let (passed, events) = run(
        reactor,
        &step("- run:\n    log: job/spark-pi\n    contains: [\"Spark Command:\"]"),
    )
    .await;
    assert!(passed, "{events:#?}");
}

#[tokio::test]
async fn a_pod_of_several_containers_needs_one_named() {
    let reactor = with_pod("superset-0", &["superset", "vector"], &[]);
    let (passed, events) = run(
        reactor,
        &step("- check:\n    log: superset-0\n    contains: [x]\n  timeout: 30s"),
    )
    .await;
    assert!(!passed);
    assert!(
        task_error(&events).contains(
            "pod superset-0 has the containers superset, vector, so 'log' needs 'container:'"
        ),
        "{}",
        task_error(&events)
    );
}

#[tokio::test]
async fn a_restart_while_a_check_reads_fails_a_lacks_claim() {
    let reactor = with_pod("opa-0", &["opa"], &[]);
    reactor.set_log("opa-0", "opa", "started\n");
    reactor.change_resource_after(
        "v1",
        "Pod",
        "opa-0",
        Duration::from_millis(100),
        pod("opa-0", &["opa"], &[], 1),
    );
    // `contains:` keeps it polling past the restart.
    let (passed, events) = run(
        reactor,
        &step("- check:\n    log: opa-0\n    contains: [never]\n    lacks: [decision_id]"),
    )
    .await;
    assert!(!passed);
    assert!(
        task_error(&events).contains(
            "opa-0/opa restarted while the step read it, so the lines it wrote before are out of \
             reach"
        ),
        "{}",
        task_error(&events)
    );
}

/// A Deployment's pod replaced under a new name within one poll interval is never read again, and
/// what it wrote after the first read could be the forbidden line.
#[tokio::test]
async fn a_pod_that_left_the_selection_fails_a_lacks_hold() {
    let web = [("app", "web")];
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("v1", "Pod", "web-a", pod("web-a", &["web"], &web, 0));
    reactor.change_resource_after(
        "v1",
        "Pod",
        "web-a",
        Duration::from_millis(100),
        pod("web-a", &["web"], &[("app", "gone")], 0),
    );
    reactor.set_resource_after(
        "v1",
        "Pod",
        "web-b",
        Duration::from_millis(100),
        pod("web-b", &["web"], &web, 0),
    );
    reactor.set_log("web-a", "web", "started\n");
    reactor.set_log("web-b", "web", "started\n");
    let (passed, events) = run(
        reactor,
        &step(
            "- check:\n    log: {labels: {app: web}}\n    lacks: [panic]\n  remains: 1s\n  \
             timeout: 10s",
        ),
    )
    .await;
    assert!(!passed, "{events:#?}");
    let error = task_error(&events);
    assert!(
        error.contains("pod web-a left the selection after the step read it"),
        "{error}"
    );
}

/// The lines the earlier instance wrote are out of reach whether it restarted before the step or
/// during it, and a crash that wrote the forbidden line would pass if only the window counted.
#[tokio::test]
async fn a_restart_before_the_first_read_fails_a_lacks_claim() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "Pod",
        "scheduler-0",
        pod("scheduler-0", &["airflow"], &[], 1),
    );
    reactor.set_log("scheduler-0", "airflow", "started without migrating\n");
    let (passed, events) = run(
        reactor,
        &step("- run:\n    log: scheduler-0\n    lacks: [migration done]"),
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains(
            "scheduler-0/airflow had already restarted (restartCount 1) when the step first read \
             it"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn an_empty_log_fails_a_lacks_run() {
    let reactor = with_pod("opa-0", &["opa"], &[]);
    reactor.set_log("opa-0", "opa", "");
    let (passed, events) = run(
        reactor,
        &step("- run:\n    log: opa-0\n    lacks: [decision_id]"),
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains("log of opa-0/opa is empty, so 'lacks:' has nothing to check yet"),
        "{error}"
    );
}

#[tokio::test]
async fn a_lacks_check_waits_for_the_container_to_write_something() {
    let reactor = with_pod("opa-0", &["opa"], &[]);
    reactor.set_log("opa-0", "opa", "");
    reactor.set_log_after("opa-0", "opa", Duration::from_millis(100), "started\n");
    let (passed, events) = run(
        reactor,
        &step("- check:\n    log: opa-0\n    lacks: [decision_id]"),
    )
    .await;
    assert!(passed, "{events:#?}");
    assert_eq!(
        retries(&events),
        ["log of opa-0/opa is empty, so 'lacks:' has nothing to check yet"]
    );
}

#[tokio::test]
async fn a_container_name_that_is_not_in_the_pod_fails_a_lacks_check_at_once() {
    let reactor = with_pod("opa-0", &["opa"], &[]);
    reactor.set_log("opa-0", "opa", "started\n");
    let (passed, events) = run(
        reactor,
        &step("- check:\n    log: opa-0\n    container: oap\n    lacks: [decision_id]"),
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains("pod opa-0 has no container oap, only opa"),
        "{error}"
    );
    assert!(retries(&events).is_empty(), "{events:#?}");
}

#[tokio::test]
async fn a_restart_does_not_matter_to_contains() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource("v1", "Pod", "git-0", pod("git-0", &["git-sync"], &[], 3));
    reactor.set_log("git-0", "git-sync", "SSL certificate problem\n");
    let (passed, events) = run(
        reactor,
        &step("- run:\n    log: git-0\n    contains: [SSL certificate problem]"),
    )
    .await;
    assert!(passed, "{events:#?}");
}

#[tokio::test]
async fn a_log_cut_at_the_cap_fails_a_lacks_claim_and_says_so() {
    let reactor = with_pod("big-0", &["app"], &[]);
    let line = "x".repeat(1023) + "\n";
    let log = line.repeat(16 * 1024 + 1);
    reactor.set_log("big-0", "app", &log);
    let (passed, events) = run(
        reactor,
        &step("- run:\n    log: big-0\n    lacks: [FAILED]"),
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains("log of big-0/app is longer than the 16 MiB jig reads"),
        "{error}"
    );
    assert!(reads(&events)[0].3, "the read must say it was cut");
}

#[tokio::test]
async fn colour_codes_are_stripped_before_matching() {
    let reactor = with_pod("trino-worker-0", &["trino"], &[]);
    reactor.set_log(
        "trino-worker-0",
        "trino",
        "\x1b[32mINFO\x1b[0m Shutdown requested\n",
    );
    let (passed, events) = run(
        reactor,
        &step("- run:\n    log: trino-worker-0\n    contains: [INFO Shutdown requested]"),
    )
    .await;
    assert!(passed, "{events:#?}");
}

#[tokio::test]
async fn a_secret_binding_is_redacted_from_an_excerpt() {
    const SECRET: &str = "s3cr3t-token-value";
    let reactor = with_pod("app-0", &["app"], &[]);
    reactor.set_command_result("./login.sh", 0, &format!("{SECRET}\n"), "");
    reactor.set_log("app-0", "app", &format!("token {SECRET}\nERROR denied\n"));
    let (passed, events) = run(
        reactor,
        "tasks:\n  - id: read\n    steps:\n      - run: ./login.sh\n        bind: {token: {from: \
         stdout, secret: true}}\n      - run:\n          log: app-0\n          lacks: [ERROR]\n",
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(error.contains("<secret token>"), "{error}");
    assert!(!format!("{events:?}").contains(SECRET), "{events:#?}");
}

#[tokio::test]
async fn remains_keeps_reading_and_fails_on_a_line_written_in_the_window() {
    let reactor = with_pod("opa-0", &["opa"], &[]);
    reactor.set_log("opa-0", "opa", "started\n");
    reactor.set_log_after(
        "opa-0",
        "opa",
        Duration::from_millis(150),
        "started\n{\"decision_id\": 1}\n",
    );
    let (passed, events) = run(
        reactor,
        "tasks:\n  - id: read\n    timeout: 10s\n    steps:\n      - check:\n          log: opa-0\n          \
         lacks: [decision_id]\n        remains: 2s\n",
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains("log of opa-0/opa has a line containing \"decision_id\", line 2"),
        "{error}"
    );
}

#[rstest]
#[case::rejected(
    "- run:\n    log: a\n    contains: [x]\n  rejected: y",
    "'rejected' does not go on a 'log' step"
)]
#[case::bind(
    "- run:\n    log: a\n    contains: [x]\n  bind: {n: stdout}",
    "a 'log' step has none"
)]
#[case::neither("- run:\n    log: a", "needs 'contains:'")]
#[case::empty_list(
    "- run:\n    log: a\n    contains: []",
    "'contains' takes a list of lines"
)]
#[case::newline("- run:\n    log: a\n    lacks: [\"a\\nb\"]", "with a newline in it")]
#[case::empty_entry(
    "- run:\n    log: a\n    contains: [\"\"]",
    "an empty one is in every line"
)]
#[case::broken_pattern(
    "- run:\n    log: a\n    lacks: [{$jig/regex: '(x'}]",
    "does not compile"
)]
#[case::with_program(
    "- run:\n    log: a\n    program: x.sh\n    contains: [x]",
    "does not go together with 'http' or 'program'"
)]
#[case::with_args(
    "- run:\n    log: a\n    args: [x]\n    contains: [x]",
    "a 'log' step takes log, container, contains, lacks"
)]
#[case::empty_labels(
    "- run:\n    log: {labels: {}}\n    contains: [x]",
    "with at least one label"
)]
#[case::number_label(
    "- run:\n    log: {labels: {a: 1}}\n    contains: [x]",
    "every value a string"
)]
#[case::remains_on_run(
    "- run:\n    log: a\n    contains: [x]\n  remains: 5s",
    "'remains' is not valid on a 'run' step"
)]
fn a_log_step_that_cannot_work_is_a_parse_error(#[case] yaml: &str, #[case] expected: &str) {
    let error = format!(
        "{:#}",
        parse(&step(yaml)).expect_err("the scenario must not parse")
    );
    assert!(
        error.contains(expected),
        "expected {expected:?} in: {error}"
    );
}

#[rstest]
#[case::pod("scheduler-0", "pod scheduler-0")]
#[case::job("job/spark-pi", "job/spark-pi")]
#[case::deploy("deploy/garage", "deployment/garage")]
#[case::sts("sts/zk", "statefulset/zk")]
fn a_log_name_selects_a_pod_or_a_workload(#[case] name: &str, #[case] expected: &str) {
    let selector = jig_core::log::Selector::parse(name).expect("the name must parse");
    assert_eq!(selector.describe(), expected);
}

#[test]
fn a_log_name_of_another_kind_is_an_error() {
    let error = jig_core::log::Selector::parse("service/x").expect_err("must not parse");
    assert!(error.contains("names a service"), "{error}");
}
