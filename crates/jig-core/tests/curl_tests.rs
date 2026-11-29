//! The mapping from what curl printed to jig's names for a request that got no answer, pinned
//! against curl's own output, captured in `tests/fixtures/curl`.

use jig_core::{
    http::{Exchange, Request, Stage, curl},
    reactor::CommandOutput,
};
use yaml_serde::Value;

const CAPTURED: &str = include_str!("fixtures/curl/testing-tools-0.3.0.yaml");
const CAPTURED_7_76: &str = include_str!("fixtures/curl/hbase-3.0.0-curl-7.76.1.yaml");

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

/// curl 8 says why it could not connect only with `--verbose`, so a refused port and a host
/// nothing answers for differ only in the probe's reason.
#[test]
fn a_connect_failure_is_named_by_its_probe() {
    let rows = captured("connect_probes");
    assert!(rows.len() >= 2, "the fixture lost its rows");
    for row in rows {
        let case = row["case"].as_str().unwrap_or_default();
        let url = row["url"].as_str().unwrap_or_default();
        let first = CommandOutput {
            exit_code: 7,
            stdout: String::new(),
            stderr: "curl: (7) Failed to connect: Could not connect to server".to_string(),
        };
        let exchange = curl::read(&first, false).expect("curl ran");
        let probe = curl::connect_probe(&request(url), &exchange, "ns").expect(case);
        assert!(probe.contains(" --verbose "), "{case}: {probe}");
        // The request's own line globs nothing, so a `[` or `{` in the URL must not send several.
        assert!(probe.contains(" --globoff "), "{case}: {probe}");
        assert!(!probe.contains("--config"), "{case}: {probe}");
        let Exchange::NoAnswer { raw, .. } = exchange else {
            panic!("{case}: read as an answer");
        };
        let Exchange::NoAnswer { failure, .. } = curl::after_connect_probe(raw, &output(&row))
        else {
            panic!("{case}: read as an answer");
        };
        assert_eq!(
            failure.map(|failure| failure.name()).as_deref(),
            row["expected"].as_str(),
            "{case}"
        );
    }
}

/// curl writes the status it read before a failure, so a server that answered and then stalled
/// is no `timed out`.
#[test]
fn an_answer_that_stalls_has_no_name() {
    let stalled = CommandOutput {
        exit_code: 28,
        stdout: "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhello\n--jig-http-answer--\n200\n40"
            .to_string(),
        stderr: "curl: (28) Operation timed out after 10002 milliseconds with 5 out of 100 bytes \
                 received\n"
            .to_string(),
    };
    let Exchange::NoAnswer { failure, raw } = curl::read(&stalled, false).expect("curl ran") else {
        panic!("read as an answer");
    };
    assert_eq!(failure, None);
    assert!(
        raw.ends_with("after the server had started answering with HTTP 200"),
        "{raw}"
    );
}

/// curl 7 says why on its own line, so it needs no probe.
#[test]
fn a_connect_failure_curl_7_explains_needs_no_probe() {
    let refused = CommandOutput {
        exit_code: 7,
        stdout: String::new(),
        stderr: "curl: (7) Failed to connect to localhost port 1: Connection refused".to_string(),
    };
    let exchange = curl::read(&refused, false).expect("curl ran");
    assert!(curl::connect_probe(&request("http://localhost:1/"), &exchange, "ns").is_none());
    let Exchange::NoAnswer { failure, .. } = exchange else {
        panic!("read as an answer");
    };
    assert_eq!(
        failure.map(|failure| failure.name()).as_deref(),
        Some("connection refused")
    );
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

/// An answer's status, headers and body, read from what each curl printed. 7.76 has no
/// `%{header_json}`, which jig once relied on and then read as an answer without headers.
#[test]
fn each_captured_answer_is_read_with_its_headers() {
    for (fixture, text) in [
        ("testing-tools-0.3.0", CAPTURED),
        ("hbase-3.0.0-curl-7.76.1", CAPTURED_7_76),
    ] {
        let file: Value = yaml_serde::from_str(text).expect("the fixture must parse");
        let rows = file["answers"].as_sequence().expect("answers is a list");
        assert_eq!(rows.len(), 3, "{fixture} lost its rows");
        for row in rows {
            let case = format!("{fixture}: {}", row["case"].as_str().unwrap_or_default());
            let output = CommandOutput {
                exit_code: 0,
                stdout: row["stdout"].as_str().expect("stdout is text").to_string(),
                stderr: row["stderr"].as_str().expect("stderr is text").to_string(),
            };
            let Ok(Exchange::Answered(answer)) = curl::read(&output, false) else {
                panic!("{case}: not read as an answer");
            };
            assert_eq!(
                u64::from(answer.status),
                row["status"].as_u64().expect("status is a number"),
                "{case}"
            );
            assert_eq!(
                answer.body,
                row["body"].as_str().expect("body is text"),
                "{case}"
            );
            assert_eq!(answer.headers["www-authenticate"], "Negotiate", "{case}");
            assert_eq!(answer.headers["set-cookie"], "a=1, b=2", "{case}");
            assert_eq!(answer.headers["content-length"], "11", "{case}");
        }
    }
}

#[test]
fn a_header_size_that_does_not_fit_what_curl_printed_is_no_answer() {
    let stdout = "HTTP/1.1 200 OK\r\n\r\nbody\n--jig-http-answer--\n200\n500";
    let error = curl::read(
        &CommandOutput {
            exit_code: 0,
            stdout: stdout.to_string(),
            stderr: String::new(),
        },
        false,
    )
    .expect_err("the size does not fit");
    assert!(error.contains("500 bytes"), "{error}");
}

#[test]
fn a_body_holding_the_trailer_marker_is_cut_at_the_last_one() {
    let stdout = "HTTP/1.1 200 OK\r\n\r\na\n--jig-http-answer--\nb\n--jig-http-answer--\n200\n19";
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
