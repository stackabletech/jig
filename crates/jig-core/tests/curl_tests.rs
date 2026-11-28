//! The mapping from what curl printed to jig's names for a request that got no answer, pinned
//! against curl's own output, captured in `tests/fixtures/curl`.

use jig_core::{
    http::{Exchange, Request, Stage, curl},
    reactor::CommandOutput,
};
use yaml_serde::Value;

const CAPTURED: &str = include_str!("fixtures/curl/testing-tools-0.3.0.yaml");

fn captured(section: &str) -> Vec<Value> {
    let file: Value = yaml_serde::from_str(CAPTURED).expect("the fixture must parse");
    file[section]
        .as_sequence()
        .expect("each section is a list")
        .clone()
}

fn output(row: &Value) -> CommandOutput {
    CommandOutput {
        exit_code: i32::try_from(row["exit"].as_i64().expect("exit is a number"))
            .expect("exit fits"),
        stdout: String::new(),
        stderr: row["stderr"].as_str().expect("stderr is text").to_string(),
    }
}

fn request(url: &str) -> Request {
    let insecure = if url.starts_with("https") {
        "\ninsecure: true"
    } else {
        ""
    };
    let value: Value = yaml_serde::from_str(&format!(
        "http: {url}\npod: checks-0\nresponse: {{status: 200}}{insecure}"
    ))
    .expect("the request must parse");
    Request::parse(&value, Stage::Sent).expect("the request must be valid")
}

#[test]
fn each_captured_failure_gets_its_name() {
    let rows = captured("failures");
    assert!(rows.len() >= 15, "the fixture lost its rows");
    for row in rows {
        let case = row["case"].as_str().unwrap_or_default();
        let https = row["url"].as_str().unwrap_or_default().starts_with("https");
        let exchange = curl::read(&output(&row), https)
            .unwrap_or_else(|e| panic!("{case}: curl ran, but jig read {e}"));
        let Exchange::NoAnswer { failure, raw } = exchange else {
            panic!("{case}: read as an answer");
        };
        assert_eq!(
            failure.map(|failure| failure.name()).as_deref(),
            row["expected"].as_str(),
            "{case}"
        );
        assert!(raw.starts_with("curl: ("), "{case}: kept {raw:?}");
        assert!(
            !raw.contains('\n'),
            "{case}: the raw text is curl's one line"
        );
    }
}

#[test]
fn an_http_request_answered_with_other_than_http_sends_the_tls_probe() {
    for row in captured("failures") {
        let url = row["url"].as_str().unwrap_or_default();
        let case = row["case"].as_str().unwrap_or_default();
        let exchange = curl::read(&output(&row), url.starts_with("https")).expect("curl ran");
        let probe = curl::tls_probe(&request(url), &exchange, "ns");
        let expected = case.starts_with("http to ");
        assert_eq!(probe.is_some(), expected, "{case}: {probe:?}");
        if let Some(probe) = probe {
            assert!(probe.contains("'https://localhost:"), "{probe}");
            assert!(probe.contains("--insecure"), "{probe}");
        }
    }
}

#[test]
fn the_tls_probe_tells_a_tls_port_from_a_plain_one() {
    for row in captured("probes") {
        let case = row["case"].as_str().unwrap_or_default();
        assert_eq!(
            curl::speaks_tls(&output(&row)),
            row["tls"].as_bool().expect("tls is a bool"),
            "{case}"
        );
    }
}

#[test]
fn a_kubectl_exec_that_never_ran_curl_is_no_answer_at_all() {
    for row in captured("not_run") {
        let case = row["case"].as_str().unwrap_or_default();
        let error = curl::read(&output(&row), false).expect_err(case);
        assert!(error.starts_with("curl did not run: "), "{case}: {error}");
    }
}

#[test]
fn an_answer_is_read_from_the_body_and_the_trailer() {
    let stdout = "{\"ok\":true}\n--jig-http-answer--\n401\n{\"www-authenticate\":[\"Basic\"],\n\"set-cookie\":[\"a=1\",\"b=2\"]\n}";
    let exchange = curl::read(
        &CommandOutput {
            exit_code: 0,
            stdout: stdout.to_string(),
            stderr: String::new(),
        },
        false,
    )
    .expect("curl ran");
    let Exchange::Answered(answer) = exchange else {
        panic!("not read as an answer");
    };
    assert_eq!(answer.status, 401);
    assert_eq!(answer.body, "{\"ok\":true}");
    assert_eq!(answer.headers["www-authenticate"], "Basic");
    assert_eq!(answer.headers["set-cookie"], "a=1, b=2");
}

#[test]
fn a_body_holding_the_trailer_marker_is_cut_at_the_last_one() {
    let stdout = "a\n--jig-http-answer--\nb\n--jig-http-answer--\n200\n{}";
    let Ok(Exchange::Answered(answer)) = curl::read(
        &CommandOutput {
            exit_code: 0,
            stdout: stdout.to_string(),
            stderr: String::new(),
        },
        false,
    ) else {
        panic!("not read as an answer");
    };
    assert_eq!(answer.body, "a\n--jig-http-answer--\nb");
}
