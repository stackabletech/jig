use std::{path::Path, time::Duration};

use jig_core::{
    events::Event,
    junit,
    report::{RunReport, RunSummary, StopSummary},
};
use quick_xml::events::{BytesStart, Event as XmlEvent};

/// One `<testcase>`, read back by a parser.
#[derive(Debug, Default)]
struct Testcase {
    suite: String,
    name: String,
    classname: String,
    time: f64,
    /// `failure`, `error` or `skipped`; `None` for a pass.
    verdict: Option<String>,
    message: String,
    text: String,
    system_out: String,
}

#[derive(Debug, Default)]
struct Document {
    /// The `tests`, `failures`, `errors` and `skipped` of `<testsuites>`, then of each suite.
    /// `<testsuites>` has no `skipped`, so its is 0.
    counts: Vec<[usize; 4]>,
    /// The `time` of `<testsuites>`, then of each suite.
    times: Vec<f64>,
    testcases: Vec<Testcase>,
    /// Each `<property>` as its suite, name and value.
    properties: Vec<(String, String, String)>,
}

fn attributes(element: &BytesStart) -> Vec<(String, String)> {
    element
        .attributes()
        .map(|attribute| {
            let attribute = attribute.expect("an attribute must be well-formed");
            (
                String::from_utf8(attribute.key.as_ref().to_vec()).expect("UTF-8"),
                attribute
                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .expect("an attribute value must unescape")
                    .into_owned(),
            )
        })
        .collect()
}

fn attribute(attributes: &[(String, String)], name: &str) -> Option<String> {
    attributes
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

/// A reader such as dorny/test-reporter computes `parseFloat(time)`, and a missing or
/// non-numeric `time` shows as `NaN` for the testcase and everything summed over it.
fn time(attributes: &[(String, String)]) -> f64 {
    attribute(attributes, "time")
        .expect("every element that can carry a time has one")
        .parse()
        .expect("a time is a number")
}

fn count(attributes: &[(String, String)], name: &str) -> usize {
    attribute(attributes, name)
        .expect("every count is present")
        .parse()
        .expect("a count is a number")
}

/// Parses the way a CI system's reader does, failing on anything a conformant XML 1.0 parser
/// rejects: a forbidden character, an unknown entity, a mismatched tag.
fn parse(xml: &str) -> Document {
    for c in xml.chars() {
        assert!(
            matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..),
            "XML 1.0 forbids {c:?}:\n{xml}"
        );
    }

    let mut reader = quick_xml::Reader::from_str(xml);
    reader.config_mut().check_end_names = true;
    let mut document = Document::default();
    let mut suite = String::new();
    let mut open: Vec<String> = Vec::new();

    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("{e}\n{xml}"))
            .expect("the document must be valid XML");
        let (element, empty) = match &event {
            XmlEvent::Start(element) => (Some(element.clone()), false),
            XmlEvent::Empty(element) => (Some(element.clone()), true),
            _ => (None, false),
        };
        if let Some(element) = element {
            let name = String::from_utf8(element.name().as_ref().to_vec()).expect("UTF-8");
            let attributes = attributes(&element);
            match name.as_str() {
                "testsuites" | "testsuite" => {
                    if name == "testsuite" {
                        suite = attribute(&attributes, "name").expect("a suite has a name");
                    }
                    // The Jenkins schema allows `skipped` on `<testsuite>` only.
                    let skipped = (name == "testsuite").then(|| count(&attributes, "skipped"));
                    assert!(
                        name == "testsuite" || attribute(&attributes, "skipped").is_none(),
                        "the Jenkins schema rejects `skipped` on <testsuites>"
                    );
                    document.counts.push([
                        count(&attributes, "tests"),
                        count(&attributes, "failures"),
                        count(&attributes, "errors"),
                        skipped.unwrap_or_default(),
                    ]);
                    document.times.push(time(&attributes));
                }
                "testcase" => document.testcases.push(Testcase {
                    suite: suite.clone(),
                    name: attribute(&attributes, "name").expect("a testcase has a name"),
                    classname: attribute(&attributes, "classname")
                        .expect("a testcase has a classname"),
                    time: time(&attributes),
                    ..Testcase::default()
                }),
                "failure" | "error" | "skipped" => {
                    let testcase = document.testcases.last_mut().expect("inside a testcase");
                    assert!(testcase.verdict.is_none(), "two verdicts in {testcase:?}");
                    testcase.verdict = Some(name.clone());
                    testcase.message = attribute(&attributes, "message").unwrap_or_default();
                }
                "property" => document.properties.push((
                    suite.clone(),
                    attribute(&attributes, "name").expect("a property has a name"),
                    attribute(&attributes, "value").expect("a property has a value"),
                )),
                other => assert!(
                    matches!(other, "system-out" | "properties"),
                    "unexpected element <{other}>"
                ),
            }
            if !empty {
                open.push(name);
            }
            continue;
        }

        let text = match event {
            XmlEvent::Text(text) => text.xml10_content().expect("text must decode").into_owned(),
            XmlEvent::GeneralRef(reference) => match reference
                .resolve_char_ref()
                .expect("a character reference must resolve")
            {
                Some(c) => c.to_string(),
                None => quick_xml::escape::resolve_predefined_entity(
                    &reference.decode().expect("UTF-8"),
                )
                .expect("only the predefined entities exist")
                .to_string(),
            },
            XmlEvent::End(_) => {
                open.pop();
                continue;
            }
            XmlEvent::Eof => break,
            _ => continue,
        };
        match open.last().map(String::as_str) {
            Some("failure" | "error" | "skipped") => {
                document
                    .testcases
                    .last_mut()
                    .expect("inside a testcase")
                    .text
                    .push_str(&text);
            }
            Some("system-out") => {
                document
                    .testcases
                    .last_mut()
                    .expect("inside a testcase")
                    .system_out
                    .push_str(&text);
            }
            _ => assert!(text.trim().is_empty(), "stray text {text:?}"),
        }
    }
    assert!(open.is_empty(), "unclosed {open:?}");
    document
}

fn dims(value: &str) -> Vec<(String, String)> {
    vec![("zookeeper_version".to_string(), value.to_string())]
}

fn task(report: &mut RunReport, index: usize, id: &str, error: Option<&str>) {
    report.observe(
        index,
        &Event::TaskStarted {
            task_id: id.to_string(),
        },
    );
    report.observe(
        index,
        &match error {
            Some(error) => Event::TaskFailed {
                task_id: id.to_string(),
                error: error.to_string(),
            },
            None => Event::TaskCompleted {
                task_id: id.to_string(),
            },
        },
    );
}

fn started(report: &mut RunReport, index: usize, namespace: &str) {
    report.observe(
        index,
        &Event::ScenarioStarted {
            name: "znode".to_string(),
            namespace: namespace.to_string(),
        },
    );
}

/// One combination in each outcome the JSON report knows.
fn mixed_report() -> RunReport {
    let mut report = RunReport::new("znode", Path::new("tests/zookeeper"), false)
        .with_test_directory_given(true);
    for (index, version) in ["3.9.4", "3.9.5", "3.9.6", "3.9.7", "3.9.8"]
        .into_iter()
        .enumerate()
    {
        report.plan(index, dims(version));
    }

    started(&mut report, 0, "jig-znode-0");
    task(&mut report, 0, "install", None);
    report.observe(0, &Event::CleanupStarted);
    report.observe(
        0,
        &Event::CleanupCompleted {
            elapsed: Duration::from_secs(3),
        },
    );
    report.finish(0, true, Duration::from_millis(41_250));

    started(&mut report, 1, "jig-znode-1");
    task(&mut report, 1, "install", None);
    task(
        &mut report,
        1,
        "check-znode",
        Some("assertion timed out after 5m\nStatefulSet/zk-server-default: readyReplicas 0 != 1"),
    );
    report.observe(
        1,
        &Event::TaskSkipped {
            task_id: "cleanup-check".to_string(),
            reason: "dependency 'check-znode' failed".to_string(),
        },
    );
    report.finish(1, false, Duration::from_mins(5));

    report.error(2, "namespace jig-znode-2 already exists");

    report.skip(3, "fail-fast".to_string());

    // `plan` leaves an untouched combination `running`.
    report
}

#[test]
fn every_combination_is_one_testcase_with_the_verdict_the_json_report_gives_it() {
    let report = mixed_report();
    let summary = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        std::slice::from_ref(&report),
        true,
        None,
        None,
    ))
    .unwrap();
    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
        None,
    ));

    let combinations = summary["cases"][0]["combinations"].as_array().unwrap();
    assert_eq!(document.testcases.len(), combinations.len());
    for (testcase, combination) in document.testcases.iter().zip(combinations) {
        let expected = match combination["outcome"].as_str().unwrap() {
            "passed" => None,
            "failed" => Some("failure"),
            "skipped" => Some("skipped"),
            "errored" | "running" => Some("error"),
            other => panic!("unmapped outcome {other}"),
        };
        assert_eq!(
            testcase.verdict.as_deref(),
            expected,
            "{testcase:?} against {combination}"
        );
        assert_eq!(testcase.suite, "znode");
        assert_eq!(testcase.classname, "znode");
    }

    let names: Vec<&str> = document.testcases.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "zookeeper_version=3.9.4",
            "zookeeper_version=3.9.5",
            "zookeeper_version=3.9.6",
            "zookeeper_version=3.9.7",
            "zookeeper_version=3.9.8"
        ]
    );
    assert_eq!(
        document.counts,
        [[5, 1, 2, 0], [5, 1, 2, 1]],
        "testsuites, then the one suite"
    );
}

#[test]
fn a_failure_carries_the_failure_report_without_colour() {
    let report = mixed_report();
    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
        None,
    ));
    let failed = &document.testcases[1];

    assert_eq!(failed.message, "check-znode: assertion timed out after 5m");
    assert!((failed.time - 300.0).abs() < 1e-9, "{}", failed.time);
    for expected in [
        "━━━ [2/5] FAILED ━━━ zookeeper_version=3.9.5 ━━━",
        "✔ install",
        "✖ check-znode   ← failed here",
        "○ cleanup-check   skipped: dependency 'check-znode' failed",
        "StatefulSet/zk-server-default: readyReplicas 0 != 1",
        "namespace  jig-znode-1  (kept — kubectl delete ns jig-znode-1)",
        "reproduce  jig run --case znode --test-directory tests/zookeeper --set \
         zookeeper_version=3.9.5",
    ] {
        assert!(
            failed.text.contains(expected),
            "no {expected:?} in:\n{}",
            failed.text
        );
    }
    assert!(!failed.text.contains('\u{1b}'), "{:?}", failed.text);
}

#[test]
fn an_errored_combination_carries_its_error() {
    let document = parse(&junit::render(
        "4a4abc57",
        &[mixed_report()],
        true,
        None,
        None,
        None,
    ));
    let errored = &document.testcases[2];

    assert_eq!(errored.message, "namespace jig-znode-2 already exists");
    assert!(errored.text.contains("ERRORED"), "{}", errored.text);
    assert!(
        errored.time.abs() < 1e-9,
        "an errored combination has no duration"
    );
}

#[test]
fn a_combination_without_a_verdict_is_an_error_not_a_pass() {
    let document = parse(&junit::render(
        "4a4abc57",
        &[mixed_report()],
        true,
        None,
        None,
        None,
    ));
    let running = &document.testcases[4];

    assert_eq!(running.verdict.as_deref(), Some("error"));
    assert_eq!(running.message, "no outcome recorded");
}

#[test]
fn a_passed_combination_has_its_time_and_no_verdict() {
    let document = parse(&junit::render(
        "4a4abc57",
        &[mixed_report()],
        true,
        None,
        None,
        None,
    ));
    let passed = &document.testcases[0];

    assert!((passed.time - 41.25).abs() < 1e-9, "{}", passed.time);
    assert_eq!(passed.system_out, "", "its namespace was torn down");
}

#[test]
fn a_passed_combination_whose_namespace_is_still_there_names_it() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    started(&mut report, 0, "jig-znode-0");
    report.finish(0, true, Duration::from_secs(1));

    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
        None,
    ));

    assert_eq!(
        document.testcases[0].system_out,
        "namespace  jig-znode-0  (kept — kubectl delete ns jig-znode-0)"
    );
}

#[test]
fn a_case_without_dimensions_is_named_after_the_case() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    report.plan(0, Vec::new());
    report.finish(0, true, Duration::from_secs(1));

    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
        None,
    ));

    assert_eq!(document.testcases[0].name, "smoke");
}

#[test]
fn a_stopped_run_says_why_on_what_it_skipped_and_lists_the_cases_it_never_reached() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    report.plan(1, dims("3.9.6"));
    started(&mut report, 0, "jig-znode-0");
    task(
        &mut report,
        0,
        "install-minio",
        Some("helm release 'minio' could not connect: dial tcp 127.0.0.1:9: connection refused"),
    );
    report.finish(0, false, Duration::from_secs(2));
    report.skip(1, "run stopped".to_string());
    let stopped = StopSummary {
        reason: "helm release 'minio' could not connect: dial tcp 127.0.0.1:9".to_string(),
        cases_not_started: vec!["delete-rolegroup".to_string()],
    };

    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        Some(&stopped),
        None,
        None,
    ));

    let skipped = &document.testcases[1];
    assert_eq!(skipped.verdict.as_deref(), Some("skipped"));
    assert_eq!(
        skipped.message,
        "run stopped: helm release 'minio' could not connect: dial tcp 127.0.0.1:9"
    );
    let never_reached = &document.testcases[2];
    assert_eq!(never_reached.suite, "delete-rolegroup");
    assert_eq!(never_reached.name, "delete-rolegroup");
    assert_eq!(never_reached.verdict.as_deref(), Some("skipped"));
    assert_eq!(never_reached.message, skipped.message);
    assert_eq!(document.counts[0], [3, 1, 0, 0]);
    assert_eq!(document.counts[1], [2, 1, 0, 1]);
    assert_eq!(document.counts[2], [1, 0, 0, 1]);
}

/// A CI view that shows only skipped rows reads as nothing wrong, so the reason is an error.
#[test]
fn a_run_stopped_before_its_first_case_is_one_error_and_its_cases_skipped() {
    let stopped = StopSummary {
        reason: "the Kubernetes API server at k3d-jig does not answer: tcp connect error"
            .to_string(),
        cases_not_started: vec!["znode".to_string(), "delete-rolegroup".to_string()],
    };

    let document = parse(&junit::render(
        "4a4abc57",
        &[],
        true,
        Some(&stopped),
        None,
        None,
    ));

    let error = &document.testcases[0];
    assert_eq!(
        (error.suite.as_str(), error.name.as_str()),
        ("jig", "startup")
    );
    assert_eq!(error.verdict.as_deref(), Some("error"));
    assert_eq!(
        error.message,
        "run stopped: the Kubernetes API server at k3d-jig does not answer: tcp connect error"
    );
    assert_eq!(error.text, stopped.reason);
    let skipped: Vec<_> = document.testcases[1..]
        .iter()
        .map(|t| (t.name.as_str(), t.verdict.as_deref()))
        .collect();
    assert_eq!(
        skipped,
        [
            ("znode", Some("skipped")),
            ("delete-rolegroup", Some("skipped"))
        ]
    );
    assert_eq!(document.counts[0], [3, 0, 1, 0]);
}

/// The run id is the label value that selects everything the run created, and a suite is the
/// only element the Jenkins schema gives properties.
#[test]
fn every_suite_carries_the_run_id() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    report.skip(0, "run stopped".to_string());
    let stopped = StopSummary {
        reason: "cluster unreachable".to_string(),
        cases_not_started: vec!["delete-rolegroup".to_string()],
    };

    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        Some(&stopped),
        None,
        None,
    ));

    let property = |suite: &str| {
        (
            suite.to_string(),
            "jig.stackable.tech/run".to_string(),
            "4a4abc57".to_string(),
        )
    };
    assert_eq!(
        document.properties,
        vec![property("znode"), property("delete-rolegroup")]
    );
}

#[test]
fn an_interrupted_combination_is_skipped_as_interrupted() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    report.skip(0, "interrupted".to_string());

    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
        None,
    ));

    assert_eq!(document.testcases[0].verdict.as_deref(), Some("skipped"));
    assert_eq!(document.testcases[0].message, "interrupted");
}

/// What a product writes to its output is outside jig's control, and a CI system that cannot parse
/// the file shows no results at all.
#[test]
fn markup_and_characters_xml_forbids_do_not_break_the_document() {
    let mut report = RunReport::new("a&b", Path::new("tests"), false);
    report.plan(
        0,
        vec![(
            "quote\"d".to_string(),
            "<v>\u{1}\u{FFFE}\t\r\nnext".to_string(),
        )],
    );
    started(&mut report, 0, "jig-a-0");
    task(
        &mut report,
        0,
        "check",
        Some("expected <a/> & ]]> got \u{1b}[31mred\u{1b}[0m\r\n\u{0}\u{FFFF} done"),
    );
    report.finish(0, false, Duration::from_secs(1));

    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
        None,
    ));

    let testcase = &document.testcases[0];
    assert_eq!(testcase.suite, "a&b");
    assert_eq!(
        testcase.name, "quote\"d=<v>\u{FFFD}\u{FFFD}\t\r\nnext",
        "whitespace in an attribute survives normalisation only as a character reference"
    );
    assert_eq!(testcase.message, "check: expected <a/> & ]]> got red");
    assert!(
        testcase.text.contains("expected <a/> & ]]> got red"),
        "{:?}",
        testcase.text
    );
    assert!(
        testcase.text.contains("\u{FFFD} done"),
        "{:?}",
        testcase.text
    );
}

#[test]
fn an_interrupted_combination_says_what_its_cancelled_task_was_waiting_for() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    started(&mut report, 0, "jig-znode-0");
    task(&mut report, 0, "install", None);
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "check".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskCancelled {
            task_id: "check".to_string(),
            reason: "interrupted while waiting for ConfigMap/demo-config".to_string(),
        },
    );
    report.skip(0, "interrupted".to_string());

    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
        None,
    ));

    assert_eq!(
        document.testcases[0].text,
        "  ✔ install\n  ○ check   cancelled: interrupted while waiting for ConfigMap/demo-config"
    );
}

#[test]
fn a_suite_and_the_run_carry_the_summed_time_of_their_testcases() {
    let document = parse(&junit::render(
        "4a4abc57",
        &[mixed_report()],
        true,
        None,
        None,
        None,
    ));

    let sum: f64 = document.testcases.iter().map(|t| t.time).sum();
    assert!((sum - 341.25).abs() < 1e-9, "{sum}");
    for time in &document.times {
        assert!((time - sum).abs() < 1e-9, "{time} against {sum}");
    }
}

#[test]
fn a_message_drops_the_colon_that_introduces_the_lines_after_it() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    task(
        &mut report,
        0,
        "check",
        Some("Assertion failed: ConfigMap/demo-config:\n  data.variant is a"),
    );
    report.finish(0, false, Duration::from_secs(1));

    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
        None,
    ));

    assert_eq!(
        document.testcases[0].message,
        "check: Assertion failed: ConfigMap/demo-config"
    );
}

/// `--release` is a property of every suite, so a result says which SDP release it ran against.
#[test]
fn every_suite_names_the_release_the_operators_were_installed_at() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    report.skip(0, "run stopped".to_string());

    let document = parse(&junit::render(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
        Some("26.11"),
    ));

    assert!(
        document.properties.contains(&(
            "znode".to_string(),
            "jig.stackable.tech/release".to_string(),
            "26.11".to_string()
        )),
        "{:?}",
        document.properties
    );
}
