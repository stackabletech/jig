//! `--report-junit`: the run as JUnit XML, for CI systems that show test results as rows.
//!
//! A case is a `<testsuite>` and a combination a `<testcase>`, the unit `--report-json` reports
//! and `jig run --set` reproduces. A failure's text is the combination's section of the failure
//! report, without colour.

use std::fmt::Write;

use crate::{
    report::{
        CombinationOutcome, CombinationReport, RunReport, StopSummary, TaskOutcome, left_behind,
    },
    style::Style,
};

/// The document for a whole run.
///
/// `namespace_kept` is whether the cleanup mode keeps a failed combination's namespace, as for
/// [`RunReport::render`]. Each case `stopped` names as never reached becomes one skipped testcase,
/// and a stop with no `reports` adds an errored testcase `startup` carrying its reason.
/// `run_id` is a property of every suite, since `<testsuites>` has no place for one.
pub fn render(
    run_id: &str,
    reports: &[RunReport],
    namespace_kept: bool,
    stopped: Option<&StopSummary>,
    shard: Option<&str>,
    release: Option<&str>,
) -> String {
    let mut suites = Vec::new();
    for report in reports {
        let testcases = report
            .combinations
            .values()
            .map(|c| testcase(report, c, namespace_kept, stopped))
            .collect();
        suites.push(Suite {
            name: report.case.clone(),
            testcases,
        });
    }
    // A run stopped before its first case has no combination to carry the reason, and a document
    // of skipped testcases alone reads as nothing wrong.
    if let Some(stop) = stopped
        && reports.is_empty()
    {
        suites.push(Suite {
            name: "jig".to_string(),
            testcases: vec![Testcase {
                name: "startup".to_string(),
                classname: "jig".to_string(),
                time: 0.0,
                verdict: Verdict::Error {
                    message: stop_message(stopped),
                    body: stop.reason.clone(),
                },
                system_out: None,
            }],
        });
    }
    for case in stopped.iter().flat_map(|s| &s.cases_not_started) {
        suites.push(Suite {
            name: case.clone(),
            testcases: vec![Testcase {
                name: case.clone(),
                classname: case.clone(),
                time: 0.0,
                verdict: Verdict::Skipped {
                    message: stop_message(stopped),
                    body: String::new(),
                },
                system_out: None,
            }],
        });
    }

    let all: Vec<&Testcase> = suites.iter().flat_map(|s| &s.testcases).collect();
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    // No `skipped` here: the Jenkins schema allows it on `<testsuite>` only.
    let _ = writeln!(out, "<testsuites name=\"jig\"{}>", counts(&all));
    for suite in &suites {
        let testcases: Vec<&Testcase> = suite.testcases.iter().collect();
        let skipped = testcases
            .iter()
            .filter(|testcase| matches!(testcase.verdict, Verdict::Skipped { .. }))
            .count();
        let _ = writeln!(
            out,
            "  <testsuite name=\"{}\"{} skipped=\"{skipped}\">",
            attribute(&suite.name),
            counts(&testcases)
        );
        let _ = writeln!(
            out,
            "    <properties>\n      <property name=\"{}run\" value=\"{}\"/>",
            crate::stamp::PREFIX,
            attribute(run_id)
        );
        if let Some(shard) = shard {
            let _ = writeln!(
                out,
                "      <property name=\"{}shard\" value=\"{}\"/>",
                crate::stamp::PREFIX,
                attribute(shard)
            );
        }
        if let Some(release) = release {
            let _ = writeln!(
                out,
                "      <property name=\"{}release\" value=\"{}\"/>",
                crate::stamp::PREFIX,
                attribute(release)
            );
        }
        out.push_str("    </properties>\n");
        for testcase in &suite.testcases {
            write_testcase(&mut out, testcase);
        }
        out.push_str("  </testsuite>\n");
    }
    out.push_str("</testsuites>\n");
    out
}

struct Suite {
    name: String,
    testcases: Vec<Testcase>,
}

struct Testcase {
    name: String,
    classname: String,
    /// Seconds, 0 for a combination that never finished. Readers parse it as a number, so it is
    /// never left out.
    time: f64,
    verdict: Verdict,
    system_out: Option<String>,
}

enum Verdict {
    Passed,
    Failure { message: String, body: String },
    Error { message: String, body: String },
    Skipped { message: String, body: String },
}

fn testcase(
    report: &RunReport,
    c: &CombinationReport,
    namespace_kept: bool,
    stopped: Option<&StopSummary>,
) -> Testcase {
    let body = || {
        report
            .render_combination(c, Style::plain(), namespace_kept, true, true, None)
            .trim_matches('\n')
            .to_string()
    };
    let verdict = match &c.outcome {
        CombinationOutcome::Passed => Verdict::Passed,
        CombinationOutcome::Failed => Verdict::Failure {
            message: c
                .failed_task()
                .and_then(|task| match &task.outcome {
                    TaskOutcome::Failed(error) => {
                        Some(format!("{}: {}", task.id, first_line(error)))
                    }
                    _ => None,
                })
                .or_else(|| {
                    c.failed_by_teardown()
                        .map(|error| format!("teardown: {}", first_line(error)))
                })
                .unwrap_or_else(|| "failed".to_string()),
            body: body(),
        },
        CombinationOutcome::Errored(error) => Verdict::Error {
            message: first_line(error).to_string(),
            body: body(),
        },
        // The combinations a stop abandoned carry only `run stopped`, which says nothing without
        // the reason the run stopped for.
        CombinationOutcome::Skipped(reason) => Verdict::Skipped {
            message: if reason == "run stopped" {
                stop_message(stopped)
            } else {
                reason.clone()
            },
            // An interrupt abandons a combination partway, and the task it cancelled says what it
            // was waiting for.
            body: RunReport::render_timeline(c, Style::plain())
                .trim_end()
                .to_string(),
        },
        // Skipped, since JUnit has no expected failure, and a reporter counts a skipped testcase
        // neither as passed nor as failed. The body says how it failed, to compare with the
        // defect.
        CombinationOutcome::ExpectedFailure => Verdict::Skipped {
            message: format!(
                "expected failure: known defect {}",
                c.known_defect
                    .as_ref()
                    .map_or("", |defect| defect.reference.as_str())
            ),
            body: body(),
        },
        CombinationOutcome::UnexpectedPass => Verdict::Failure {
            message: c.known_defect.as_ref().map_or_else(
                || "passed unexpectedly".to_string(),
                |defect| crate::output::unexpected_pass_message(&defect.reference),
            ),
            body: body(),
        },
        // A test reporter counts a testcase with no child as passed, which is the one reading a
        // combination without a verdict must never get.
        CombinationOutcome::Running => Verdict::Error {
            message: "no outcome recorded".to_string(),
            body: String::new(),
        },
    };

    // A passed combination has no failure text to carry its custom images or its namespace, and a
    // CI reader has no terminal to read them from.
    let mut lines: Vec<String> = c
        .custom_images
        .iter()
        .map(|(dimension, image)| format!("image  {dimension}  {image}"))
        .collect();
    // Not in the name, for the same reason as the custom image: every attempt is the same test,
    // so they appear as testcases sharing one name, each with its own outcome and time.
    if let Some(attempt) = c.attempt {
        lines.push(format!("attempt  {} of {}", attempt.number, attempt.of));
    }
    if c.passed_and_left()
        && let Some(namespace) = &c.namespace
    {
        lines.push(format!(
            "namespace  {namespace}  {}",
            left_behind(&c.every_namespace(namespace), c.terminating())
        ));
    }
    let system_out = (!lines.is_empty()).then(|| lines.join("\n"));

    // Without the `(custom image)` marker `label()` adds, because CI systems key a test's history
    // on its name, and a run on a custom image is the same test.
    let label = crate::plan::dimensions_label(&c.dimensions);
    Testcase {
        name: if label.is_empty() {
            report.case.clone()
        } else {
            label
        },
        classname: report.case.clone(),
        time: c.elapsed.map_or(0.0, |elapsed| elapsed.as_secs_f64()),
        verdict,
        system_out,
    }
}

fn stop_message(stopped: Option<&StopSummary>) -> String {
    match stopped {
        Some(stop) => format!("run stopped: {}", first_line(&stop.reason)),
        None => "run stopped".to_string(),
    }
}

/// The first line, without the colon that introduces what the following lines say.
fn first_line(text: &str) -> &str {
    let line = text.lines().next().unwrap_or_default();
    line.strip_suffix(':').unwrap_or(line)
}

/// `tests`, `failures`, `errors` and `time`, the testcases' summed. Combinations of a case can run
/// in parallel, so the sum can exceed the wall clock.
fn counts(testcases: &[&Testcase]) -> String {
    let count = |matches: fn(&Verdict) -> bool| {
        testcases
            .iter()
            .filter(|testcase| matches(&testcase.verdict))
            .count()
    };
    format!(
        " tests=\"{}\" failures=\"{}\" errors=\"{}\" time=\"{:.3}\"",
        testcases.len(),
        count(|v| matches!(v, Verdict::Failure { .. })),
        count(|v| matches!(v, Verdict::Error { .. })),
        testcases.iter().map(|testcase| testcase.time).sum::<f64>(),
    )
}

fn write_testcase(out: &mut String, testcase: &Testcase) {
    let _ = write!(
        out,
        "    <testcase name=\"{}\" classname=\"{}\" time=\"{:.3}\"",
        attribute(&testcase.name),
        attribute(&testcase.classname),
        testcase.time
    );
    if matches!(testcase.verdict, Verdict::Passed) && testcase.system_out.is_none() {
        out.push_str("/>\n");
        return;
    }
    out.push_str(">\n");

    match &testcase.verdict {
        Verdict::Passed => {}
        Verdict::Failure { message, body } => element(out, "failure", message, body),
        Verdict::Error { message, body } => element(out, "error", message, body),
        Verdict::Skipped { message, body } => element(out, "skipped", message, body),
    }
    if let Some(system_out) = &testcase.system_out {
        let _ = writeln!(out, "      <system-out>{}</system-out>", text(system_out));
    }
    out.push_str("    </testcase>\n");
}

fn element(out: &mut String, name: &str, message: &str, body: &str) {
    let message = attribute(message);
    if body.is_empty() {
        let _ = writeln!(out, "      <{name} message=\"{message}\"/>");
    } else {
        let _ = writeln!(
            out,
            "      <{name} message=\"{message}\">{}</{name}>",
            text(body)
        );
    }
}

/// Character data. `\r` is escaped because a parser turns a literal one into `\n`.
fn text(value: &str) -> String {
    escape(value, false)
}

/// An attribute value. Whitespace other than a space is escaped because a parser turns a literal
/// one into a space.
fn attribute(value: &str) -> String {
    escape(value, true)
}

/// Escapes markup, and replaces each character XML 1.0 forbids with U+FFFD. A forbidden character
/// is forbidden as a character reference too, so escaping cannot carry it.
fn escape(value: &str, attribute: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            '\n' if attribute => out.push_str("&#10;"),
            '\t' if attribute => out.push_str("&#9;"),
            '\t' | '\n' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'.. => {
                out.push(c);
            }
            _ => out.push('\u{FFFD}'),
        }
    }
    out
}
