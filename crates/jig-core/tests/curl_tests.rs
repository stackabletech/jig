//! Reading what curl wrote: an answer from its stdout, and from its stderr a `kubectl exec` that
//! never ran it.

use jig_core::{
    http::{Exchange, curl},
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

#[test]
fn a_kubectl_exec_that_never_ran_curl_is_no_answer_at_all() {
    for row in captured("not_run") {
        let case = row["case"].as_str().unwrap_or_default();
        let error = curl::read(&output(&row)).expect_err(case);
        assert!(error.starts_with("curl did not run: "), "{case}: {error}");
    }
}

#[test]
fn an_answer_is_read_from_the_body_and_the_trailer() {
    let stdout = "{\"ok\":true}\n--jig-http-answer--\n401\n{\"www-authenticate\":[\"Basic\"],\n\"set-cookie\":[\"a=1\",\"b=2\"]\n}";
    let exchange = curl::read(&CommandOutput {
        exit_code: 0,
        stdout: stdout.to_string(),
        stderr: String::new(),
    })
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
    let Ok(Exchange::Answered(answer)) = curl::read(&CommandOutput {
        exit_code: 0,
        stdout: stdout.to_string(),
        stderr: String::new(),
    }) else {
        panic!("not read as an answer");
    };
    assert_eq!(answer.body, "a\n--jig-http-answer--\nb");
}
