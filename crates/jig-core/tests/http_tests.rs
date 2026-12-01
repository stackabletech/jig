//! `http:` on `run:` and `check:`: a request sent with curl from a pod, its answer matched as
//! `response:`, or its failure named by `rejected:`, with a `control:` sent first.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::{Event, HttpAnswer, RejectionOutcome},
    executor::{CleanupMode, RunOptions, Runner},
    reactor::{MockReactor, Stdin},
};
use rstest::rstest;
use tokio::sync::mpsc;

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

/// What curl writes on stdout for an answer, as jig asks it to.
fn answer(status: u16, body: &str) -> String {
    let headers = format!("HTTP/1.1 {status} \r\ncontent-type: application/json\r\n\r\n");
    format!(
        "{headers}{body}\n--jig-http-answer--\n{status}\n{}",
        headers.len()
    )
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

fn outcomes(events: &[Event]) -> Vec<(RejectionOutcome, Option<String>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::RejectionAnswered {
                outcome, message, ..
            } => Some((*outcome, message.clone())),
            _ => None,
        })
        .collect()
}

fn answers(events: &[Event]) -> Vec<(bool, HttpAnswer)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::HttpAnswered {
                control, answer, ..
            } => Some((*control, answer.clone())),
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

/// What curl 8 prints for a refused port only with `--verbose`.
const REFUSED_VERBOSE: &str = "*   Trying 10.43.0.10:1...\n* connect to 10.43.0.10 port 1 from \
                               10.42.0.9 port 52442 failed: Connection refused\n* Failed to \
                               connect to svc port 1 after 0 ms: Could not connect to server\n\
                               curl: (7) Failed to connect to svc port 1 after 0 ms: Could not \
                               connect to server";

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

/// Spark's `/api/v1/applications` answers with a list, pretty-printed.
#[tokio::test]
async fn a_body_whose_json_is_a_list_is_matched_as_one() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(
        " curl ",
        &[(0, &answer(200, "[ {\n  \"id\" : \"spark-1\"\n} ]"), "")],
    );
    let (passed, events) = run(
        reactor,
        &step(
            "- run:\n    http: http://svc:18080/api/v1/applications\n    pod: checks-0\n    \
             response:\n      status: 200\n      body: {$jig/json: [{id: spark-1}]}",
        ),
    )
    .await;
    assert!(passed, "{events:#?}");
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
        vec![(
            false,
            HttpAnswer::Status {
                code: 200,
                body: r#"{"user":"alice"}"#.to_string()
            }
        )]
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
    reactor.answer_commands_containing("--verbose", &[(7, "", REFUSED_VERBOSE)]);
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
            "GET http://svc/health: connection refused".to_string(),
            "GET http://svc/health: status is 503, expected 200".to_string(),
        ]
    );
    // Only the attempt that ended the check is reported as an answer.
    assert_eq!(answers(&events).len(), 1);
    assert_eq!(
        curl_lines(&reactor).len(),
        4,
        "three attempts and one connect probe"
    );
}

#[tokio::test]
async fn a_check_that_never_gets_an_answer_fails_naming_the_transport_failure() {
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
            "GET http://svc/health (in p) got no answer: host not found (curl: (6) Could not \
             resolve host: svc)"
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

#[rstest]
#[case::refused(
    7,
    "curl: (7) Failed to connect to svc port 1 after 0 ms: Could not connect to server",
    "connection refused"
)]
#[case::alert(
    56,
    "curl: (56) OpenSSL SSL_read: OpenSSL/3.5.8: error:0A00045C:SSL routines::tlsv13 alert certificate required, errno 0",
    "TLS alert certificate_required"
)]
#[case::alternatives(
    35,
    "curl: (35) TLS connect error: error:0A000410:SSL routines::ssl/tls alert handshake failure",
    "{$jig/regex: 'TLS alert (certificate_required|handshake_failure)'}"
)]
#[tokio::test]
async fn a_rejected_request_passes_on_the_failure_it_names(
    #[case] exit: i32,
    #[case] stderr: &str,
    #[case] rejected: &str,
) {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing("--verbose", &[(7, "", REFUSED_VERBOSE)]);
    reactor.answer_commands_containing(" curl ", &[(exit, "", stderr)]);
    let (passed, events) = run(
        reactor,
        &step(&format!(
            "- run:\n    http: https://svc:1/\n    pod: p\n    ca: /ca.crt\n  rejected: {rejected}"
        )),
    )
    .await;
    assert!(passed, "{events:#?}");
    let outcomes = outcomes(&events);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].0, RejectionOutcome::Rejected);
}

/// curl 8 prints the same line for a host it cannot reach as for a refused port, so only the
/// connect probe's reason tells them apart.
#[tokio::test]
async fn an_unreachable_host_is_no_connection_refused() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(
        "--verbose",
        &[(
            7,
            "",
            "*   Trying 10.42.0.250:80...\n* connect to 10.42.0.250 port 80 from 10.42.0.9 port \
             41234 failed: No route to host\ncurl: (7) Failed to connect to 10.42.0.250 port 80 \
             after 3090 ms: Could not connect to server",
        )],
    );
    reactor.answer_commands_containing(
        " curl ",
        &[(
            7,
            "",
            "curl: (7) Failed to connect to 10.42.0.250 port 80 after 3090 ms: Could not connect \
             to server",
        )],
    );
    let (passed, events) = run(
        reactor.clone(),
        &step(
            "- run:\n    http: http://10.42.0.250:80/\n    pod: p\n  rejected: connection refused",
        ),
    )
    .await;
    assert!(!passed, "{events:#?}");
    let probe = curl_lines(&reactor)
        .into_iter()
        .find(|line| line.contains("--verbose"))
        .expect("the connect probe is sent");
    assert!(
        probe.ends_with("--output /dev/null 'http://10.42.0.250:80/'"),
        "{probe}"
    );
    let error = task_error(&events);
    assert!(
        error.contains(
            "got no answer, but not with \"connection refused\": a failure jig has no name for \
             (curl: (7) Failed to connect to 10.42.0.250 port 80 after 3090 ms: Could not connect \
             to server (No route to host))"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn a_rejected_check_that_gets_an_answer_fails_at_once() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(" curl ", &[(0, &answer(200, ""), "")]);
    let (passed, events) = run(
        reactor.clone(),
        &step("- check:\n    http: http://svc/\n    pod: p\n  rejected: connection refused"),
    )
    .await;
    assert!(!passed);
    assert_eq!(curl_lines(&reactor).len(), 1, "an answer is never retried");
    assert_eq!(
        outcomes(&events),
        vec![(RejectionOutcome::Accepted, Some("HTTP 200".to_string()))]
    );
    let error = task_error(&events);
    assert!(
        error.contains(
            "GET http://svc/ (in p) got HTTP 200, so the request got through, where a rejection \
             with \"connection refused\" was expected"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn a_rejected_check_failing_otherwise_retries_then_says_how_it_failed() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(
        " curl ",
        &[(
            28,
            "",
            "curl: (28) Connection timed out after 10002 milliseconds",
        )],
    );
    let (passed, events) = run(
        reactor.clone(),
        &step(
            "- check:\n    http: https://svc/\n    pod: p\n    ca: /ca.crt\n  rejected: certificate \
             not trusted",
        ),
    )
    .await;
    assert!(!passed);
    assert!(
        curl_lines(&reactor).len() > 1,
        "a failure without the name is retried"
    );
    assert_eq!(
        retries(&events),
        vec!["failed without \"certificate not trusted\": timed out".to_string()]
    );
    let outcomes = outcomes(&events);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].0, RejectionOutcome::RejectedOtherwise);
    let error = task_error(&events);
    assert!(
        error.contains(
            "got no answer, but not with \"certificate not trusted\": timed out (curl: (28) \
             Connection timed out after 10002 milliseconds)"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn an_http_request_to_a_tls_port_is_named_tls_only_by_a_second_request() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing("--insecure", &[(0, "", "")]);
    reactor.answer_commands_containing(" curl ", &[(52, "", "curl: (52) Empty reply from server")]);
    let (passed, events) = run(
        reactor.clone(),
        &step("- run:\n    http: http://svc:8443/x\n    pod: p\n  rejected: TLS only"),
    )
    .await;
    assert!(passed, "{events:#?}");
    let lines = curl_lines(&reactor);
    assert_eq!(lines.len(), 2);
    assert!(
        lines[1].ends_with("--output /dev/null 'https://svc:8443/'"),
        "{}",
        lines[1]
    );
}

#[tokio::test]
async fn an_empty_reply_from_a_plain_port_has_no_name() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing(
        "--insecure",
        &[(
            35,
            "",
            "curl: (35) TLS connect error: error:0A00010B:SSL routines::wrong version number",
        )],
    );
    reactor.answer_commands_containing(" curl ", &[(52, "", "curl: (52) Empty reply from server")]);
    let (passed, events) = run(
        reactor,
        &step("- run:\n    http: http://svc:8080/\n    pod: p\n  rejected: TLS only"),
    )
    .await;
    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains(
            "but not with \"TLS only\": a failure jig has no name for (curl: (52) Empty reply \
             from server)"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn the_control_is_sent_first_with_its_keys_changed() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing("--cert", &[(0, &answer(200, "true"), "")]);
    reactor.answer_commands_containing(
        " curl ",
        &[(56, "", "curl: (56) OpenSSL SSL_read: error:0A00045C:SSL routines::tlsv13 alert certificate required, errno 0")],
    );
    let (passed, events) = run(
        reactor.clone(),
        &step(
            "- run:\n    http: https://svc/status/health\n    pod: p\n    ca: /tls/ca.crt\n  \
             rejected: TLS alert certificate_required\n  control:\n    cert: /tls/tls.crt\n    \
             key: /tls/tls.key\n    response: {status: 200, body: \"true\"}",
        ),
    )
    .await;
    assert!(passed, "{events:#?}");
    let lines = curl_lines(&reactor);
    assert_eq!(lines.len(), 2);
    assert!(
        lines[0].contains("--cacert '/tls/ca.crt' --cert '/tls/tls.crt' --key '/tls/tls.key'"),
        "the control goes first, with the request's ca: {}",
        lines[0]
    );
    assert!(!lines[1].contains("--cert"), "{}", lines[1]);
    let answers = answers(&events);
    assert_eq!(answers.len(), 2);
    assert!(answers[0].0 && !answers[1].0);
}

#[tokio::test]
async fn a_control_without_its_answer_fails_the_step_naming_the_control() {
    let reactor = Arc::new(MockReactor::new());
    reactor.answer_commands_containing("--verbose", &[(7, "", REFUSED_VERBOSE)]);
    reactor.answer_commands_containing(
        " curl ",
        &[(
            7,
            "",
            "curl: (7) Failed to connect to svc port 1 after 0 ms: Could not connect to server",
        )],
    );
    let (passed, events) = run(
        reactor.clone(),
        &step(
            "- check:\n    http: http://svc:1/\n    pod: p\n  rejected: connection refused\n  \
             control:\n    method: HEAD\n    response: {status: 200}",
        ),
    )
    .await;
    assert!(!passed);
    assert!(
        curl_lines(&reactor)
            .iter()
            .filter(|line| !line.contains("--verbose"))
            .all(|line| line.contains("--head")),
        "the request is never sent while its control fails"
    );
    assert_eq!(
        retries(&events),
        vec!["control HEAD http://svc:1/: connection refused".to_string()]
    );
    let error = task_error(&events);
    assert!(
        error.contains(
            "the control, which has to get its answer before the request means anything, did \
             not: HEAD http://svc:1/ (in p) got no answer: connection refused"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn a_password_from_a_secret_reaches_curl_on_stdin_only() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "Secret",
        "creds",
        // `s3cr3t-pa55word`
        yaml_serde::from_str("data: {password: czNjcjN0LXBhNTV3b3Jk}").expect("valid YAML"),
    );
    reactor.answer_commands_containing(
        " curl ",
        &[(0, &answer(500, "bad password s3cr3t-pa55word"), "")],
    );
    let (passed, events) = run(
        reactor.clone(),
        &step(
            "- run:\n    http: http://svc/private\n    pod: p\n    basic: {user: alice, password: \
             {secret: creds, key: password}}\n    response: {status: 200}",
        ),
    )
    .await;
    assert!(!passed);
    let config = &stdins(&reactor)[0];
    assert!(
        config.contains("user = \"alice:s3cr3t-pa55word\""),
        "{config}"
    );
    for line in curl_lines(&reactor) {
        assert!(!line.contains("s3cr3t"), "{line}");
    }
    let printed = format!("{events:?}");
    assert!(!printed.contains("s3cr3t-pa55word"), "{printed}");
    assert!(
        printed.contains("bad password <secret creds/password>"),
        "{printed}"
    );
}

#[tokio::test]
async fn a_secret_without_the_key_is_retried_by_a_check_and_named() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_resource(
        "v1",
        "Secret",
        "creds",
        yaml_serde::from_str("data: {user: YWxpY2U=}").expect("valid YAML"),
    );
    let (passed, events) = run(
        reactor.clone(),
        &step(
            "- check:\n    http: http://svc/\n    pod: p\n    bearer: {secret: creds, key: token}\n    \
             response: {status: 200}",
        ),
    )
    .await;
    assert!(!passed);
    assert!(curl_lines(&reactor).is_empty());
    let error = task_error(&events);
    assert!(
        error.contains("Secret 'creds' has no key 'token'"),
        "{error}"
    );
}

#[tokio::test]
async fn a_secret_binding_is_a_bearer_token_and_never_printed() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./login.sh", 0, "tok-0123456789abcdef\n", "");
    reactor.answer_commands_containing(
        " curl ",
        &[(0, &answer(200, r#"{"token":"tok-0123456789abcdef"}"#), "")],
    );
    let (passed, events) = run(
        reactor.clone(),
        "tasks:\n  - id: login\n    steps:\n      - run: ./login.sh\n        bind: {token: {from: \
         stdout, secret: true}}\n  - id: call\n    needs: [login]\n    steps:\n      - run:\n          \
         http: http://svc/api\n          pod: p\n          bearer: {var: token}\n          \
         response: {status: 200}\n",
    )
    .await;
    assert!(passed, "{events:#?}");
    let config = stdins(&reactor)
        .into_iter()
        .find(|config| config.contains("authorization"))
        .expect("the request's config");
    assert!(
        config.contains("header = \"authorization: Bearer tok-0123456789abcdef\""),
        "{config}"
    );
    let printed = format!("{events:?}");
    assert!(!printed.contains("tok-0123456789abcdef"), "{printed}");
    assert!(printed.contains("<secret token>"), "{printed}");
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::ValueCarried { name, from_task, value: None, .. }
                if name == "token" && from_task == "login"
        )),
        "the task says where its token came from"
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
#[case::response_and_rejected(
    "ca: /ca\n    response: {status: 401}\n  rejected: connection refused",
    "takes no 'response:'"
)]
#[case::rejected_not_a_transport(
    "ca: /ca\n  rejected: HTTP 401",
    "not \"HTTP 401\". An answer, such as a 401, is a 'response:'"
)]
#[case::unknown_alert(
    "ca: /ca\n  rejected: TLS alert certificate_requird",
    "TLS alert <name>"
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
#[case::secret_without_key(
    "ca: /ca\n    bearer: {secret: creds}\n    response: {status: 200}",
    "needs 'key:' too"
)]
#[case::basic_and_bearer(
    "ca: /ca\n    basic: {user: a, password: b}\n    bearer: c\n    response: {status: 200}",
    "'basic' or 'bearer', not both"
)]
#[case::control_changes_the_url(
    "ca: /ca\n    response: {status: 200}\n  control: {http: \"https://other/\", response: {status: 200}}",
    "the URL and the pod stay the request's"
)]
#[case::control_without_response(
    "ca: /ca\n  rejected: connection refused\n  control: {insecure: true}",
    "'control' needs a 'response:'"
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

/// Beside a command, a control is the command changed, and the request's keys mean nothing there.
#[test]
fn a_request_s_control_keys_do_not_go_beside_a_command() {
    let error = format!(
        "{:#}",
        parse(&step(
            "- run: ./x.sh\n  rejected: refused by policy\n  control: {response: {status: 200}}"
        ))
        .expect_err("the scenario must not parse")
    );
    assert!(
        error.contains("'control' beside a shell command changes as, env, not 'response'"),
        "{error}"
    );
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

#[test]
fn a_credential_read_from_a_binding_nothing_makes_fails_parsing() {
    let scenario = "tasks:\n  - id: call\n    steps:\n      - run:\n          http: http://svc/\n          \
                    pod: p\n          bearer: {var: token}\n          response: {status: 200}\n";
    let dir = std::env::temp_dir().join(format!("jig-http-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    let path = dir.join("call.yaml");
    std::fs::write(&path, scenario).expect("the scenario is written");
    let error = format!(
        "{:#}",
        Scenario::from_file(&path).expect_err("must not parse")
    );
    assert!(
        error.contains("'token' is read with {var: token}, and no 'bind:' of this case binds it"),
        "{error}"
    );
}
