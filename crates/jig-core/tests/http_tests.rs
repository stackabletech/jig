//! `http:` on `run:` and `check:`: a request sent with curl from a pod, its answer matched as
//! `response:`.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::{Event, HttpAnswer},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::{MockReactor, Stdin},
};
use rstest::rstest;
use tokio::sync::mpsc;

fn opts() -> RunOptions {
    RunOptions {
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

/// What curl writes on stdout for an answer, as jig asks it to.
fn answer(status: u16, body: &str) -> String {
    format!("{body}\n--jig-http-answer--\n{status}\n{{\"content-type\":[\"application/json\"]}}")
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

fn answers(events: &[Event]) -> Vec<HttpAnswer> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::HttpAnswered { answer, .. } => Some(answer.clone()),
            _ => None,
        })
        .collect()
}

fn stdins(reactor: &MockReactor) -> Vec<String> {
    reactor
        .command_stdins()
        .into_iter()
        .filter_map(|stdin| match stdin {
            Stdin::Text(text) => Some(text),
            _ => None,
        })
        .collect()
}

fn curl_lines(reactor: &MockReactor) -> Vec<String> {
    reactor
        .command_log()
        .into_iter()
        .filter(|command| command.contains(" curl -q "))
        .collect()
}

fn step(step: &str) -> String {
    let indented = step
        .lines()
        .map(|line| format!("      {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("tasks:\n  - id: request\n    steps:\n{indented}\n")
}

#[tokio::test]
async fn a_request_is_sent_with_curl_from_the_pod_and_its_answer_matched() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(" curl ", &[(0, &answer(200, r#"{"user":"alice"}"#), "")]);
    let (passed, events) = run(
        reactor.clone(),
        &step(
            "- run:\n    http: http://svc:8080/whoami\n    pod: checks-0\n    container: tools\n    \
             method: post\n    headers: {X-Request-Id: \"7\"}\n    json: {name: alice}\n    \
             response:\n      status: 200\n      headers: {Content-Type: application/json}\n      \
             body: {$jig/json: {user: alice}}",
        ),
    )
    .await;
    assert!(passed, "{events:#?}");

    let lines = curl_lines(&reactor);
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    assert!(line.starts_with("kubectl exec -i -n "), "{line}");
    assert!(
        line.contains(" 'checks-0' --container='tools' -- curl -q --config - "),
        "{line}"
    );
    assert!(
        line.ends_with("--request 'POST' 'http://svc:8080/whoami'"),
        "{line}"
    );

    let config = &stdins(&reactor)[0];
    assert!(config.contains("header = \"x-request-id: 7\""), "{config}");
    assert!(
        config.contains("header = \"content-type: application/json\""),
        "{config}"
    );
    assert!(
        config.contains(r#"data-raw = "{\"name\":\"alice\"}""#),
        "{config}"
    );
    assert!(config.contains("max-time = 10"), "{config}");

    assert_eq!(
        answers(&events),
        vec![HttpAnswer::Status {
            code: 200,
            body: r#"{"user":"alice"}"#.to_string()
        }]
    );
}

#[tokio::test]
async fn an_answer_that_does_not_match_fails_a_run_with_its_diff() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(" curl ", &[(0, &answer(503, "down"), "")]);
    let (passed, events) = run(
        reactor,
        &step("- run:\n    http: http://svc/health\n    pod: p\n    response: {status: 200}"),
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains("Response to GET http://svc/health (in p)  (- actual, + expected)"),
        "{error}"
    );
    assert!(error.contains("-   status: 503"), "{error}");
    assert!(error.contains("+   status: 200"), "{error}");
    assert!(error.contains("body: down"), "{error}");
}

#[tokio::test]
async fn a_check_retries_until_the_answer_matches() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(
        " curl ",
        &[
            (7, "", "curl: (7) Failed to connect to svc port 80 after 0 ms: Could not connect to server"),
            (0, &answer(503, "ok"), ""),
            (0, &answer(200, "ok"), ""),
        ],
    );
    let (passed, events) = run(
        reactor.clone(),
        &step("- check:\n    http: http://svc/health\n    pod: p\n    response: {status: 200, body: ok}"),
    )
    .await;
    assert!(passed, "{events:#?}");
    assert_eq!(
        retries(&events),
        vec![
            "GET http://svc/health: no answer: curl: (7) Failed to connect to svc port 80 after 0 \
             ms: Could not connect to server"
                .to_string(),
            "GET http://svc/health: status is 503, expected 200".to_string(),
        ]
    );
    // Only the attempt that ended the check is reported as an answer.
    assert_eq!(answers(&events).len(), 1);
    assert_eq!(curl_lines(&reactor).len(), 3);
}

#[tokio::test]
async fn a_check_that_never_gets_an_answer_fails_with_what_curl_said() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(
        " curl ",
        &[(6, "", "curl: (6) Could not resolve host: svc")],
    );
    let (passed, events) = run(
        reactor,
        &step("- check:\n    http: http://svc/health\n    pod: p\n    response: {status: 200}"),
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains(
            "GET http://svc/health (in p) got no answer: curl: (6) Could not resolve host: svc"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn a_pod_curl_cannot_run_in_fails_a_run_with_what_kubectl_said() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(
        " curl ",
        &[(1, "", "Error from server (NotFound): pods \"p\" not found")],
    );
    let (passed, events) = run(
        reactor,
        &step("- run:\n    http: http://svc/\n    pod: p\n    response: {status: 200}"),
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains("curl did not run: Error from server (NotFound): pods \"p\" not found"),
        "{error}"
    );
}

#[tokio::test]
async fn an_http_url_drops_the_tls_keys_so_one_step_serves_both() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(" curl ", &[(0, &answer(200, ""), "")]);
    let (passed, _) = run(
        reactor.clone(),
        &step(
            "- run:\n    http: http://svc/\n    pod: p\n    ca: /ca.crt\n    cert: /c\n    key: /k\n    \
             response: {status: 200}",
        ),
    )
    .await;
    assert!(passed);
    let line = &curl_lines(&reactor)[0];
    assert!(
        !line.contains("--cacert") && !line.contains("--cert"),
        "{line}"
    );
}

#[rstest]
#[case::two_bodies(
    "json: {a: 1}\n    body: x\n    response: {status: 200}",
    "takes one of 'json', 'form' and 'body', not json and body"
)]
#[case::no_response("ca: /ca\n", "needs 'response:'")]
#[case::rejected(
    "ca: /ca\n    response: {status: 401}\n  rejected: connection refused",
    "'rejected' does not go on an 'http' request"
)]
#[case::ca_and_insecure(
    "ca: /ca\n    insecure: true\n    response: {status: 200}",
    "a request takes one"
)]
#[case::cert_without_key("cert: /c\n    response: {status: 200}", "'cert' needs 'key'")]
#[case::https_unverified("response: {status: 200}", "needs 'ca:'")]
#[case::no_status("ca: /ca\n    response: {body: x}", "'response' needs 'status'")]
#[case::bad_matcher(
    "ca: /ca\n    response: {status: 200, body: {$jig/regex: '('}}",
    "'response':"
)]
#[case::basic_and_bearer(
    "ca: /ca\n    basic: {user: a, password: b}\n    bearer: c\n    response: {status: 200}",
    "'basic' or 'bearer', not both"
)]
#[case::bind(
    "ca: /ca\n    response: {status: 200}\n  bind: {x: stdout}",
    "an 'http' request has none"
)]
#[case::unknown_key(
    "ca: /ca\n    params: {a: 1}\n    response: {status: 200}",
    "not 'params'"
)]
fn a_malformed_request_fails_parsing(#[case] rest: &str, #[case] expected: &str) {
    let scenario = step(&format!(
        "- run:\n    http: https://svc/\n    pod: p\n    {rest}"
    ));
    let error = format!(
        "{:#}",
        parse(&scenario).expect_err("the scenario must not parse")
    );
    assert!(error.contains(expected), "{error}");
}

#[rstest]
#[case::credentials_in_url("http://alice:pw@svc/", "carries credentials")]
#[case::other_scheme("ftp://svc/", "takes an http:// or https:// URL")]
fn a_url_jig_cannot_send_fails_parsing(#[case] url: &str, #[case] expected: &str) {
    let scenario = step(&format!(
        "- run:\n    http: {url}\n    pod: p\n    response: {{status: 200}}"
    ));
    let error = format!(
        "{:#}",
        parse(&scenario).expect_err("the scenario must not parse")
    );
    assert!(error.contains(expected), "{error}");
}

#[test]
fn a_header_name_is_lower_cased_and_a_templated_url_waits_for_its_render() {
    let scenario = parse(&step(
        "- check:\n    http: \"{{ vars.url }}/x\"\n    pod: p\n    headers: {X-Thing: a}\n    \
         response: {status: \"{{ consts.status }}\", headers: {X-Out: b}}",
    ))
    .expect("a templated URL and status are checked once rendered");
    let jig_core::config::Step::Check(check) = &scenario.tasks[0].steps[0] else {
        panic!("not a check");
    };
    let jig_core::config::Command::Http(http) = &check.command else {
        panic!("not an http request");
    };
    let request =
        jig_core::http::Request::parse(&http.request, jig_core::http::Stage::Written).unwrap();
    assert_eq!(
        request.headers,
        vec![("x-thing".to_string(), "a".to_string())]
    );
    let response = request.response.expect("a response");
    assert!(response["headers"].get("x-out").is_some(), "{response:?}");
}

#[tokio::test]
async fn remains_keeps_sending_the_request_and_fails_when_the_answer_changes() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(
        " curl ",
        &[
            (0, &answer(200, ""), ""),
            (0, &answer(200, ""), ""),
            (0, &answer(500, ""), ""),
        ],
    );
    let (passed, events) = run(
        reactor,
        "tasks:\n  - id: hold\n    timeout: 5s\n    steps:\n      - check:\n          http: \
         http://svc/\n          pod: p\n          response: {status: 200}\n        remains: 1s\n",
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(error.contains("then stopped matching"), "{error}");
    assert!(error.contains("-   status: 500"), "{error}");
}
