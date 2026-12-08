//! `--report-markdown`: the run as GitHub-flavoured Markdown, for pasting into a pull request or an
//! issue with `gh pr comment --body-file`.
//!
//! Built from the same [`RunReport`]s as `--report-json` and `--report-junit`. Every name, value and
//! error goes into a code span or a fenced block, because a dimension value or an error message is
//! anything the cluster or the config said, and in prose GitHub would render its HTML, link its
//! `@name` and `#123`, and let a `|` split a table row.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    time::Duration,
};

use crate::report::{
    CombinationOutcome, CombinationReport, Detail, RunReport, StopSummary, TaskOutcome,
};

/// Lines of one error or diff shown under a failure. The rest is in the failure report.
const ERROR_LINES: usize = 15;
/// Characters of one error line, so a line holding a whole object cannot fill the comment.
const LINE_CHARS: usize = 200;
/// Bytes of the whole comment, apart from the lines saying what was left out. GitHub rejects a
/// comment over 65 536 characters, and the rest is room for what a workflow adds around the report.
const BUDGET: usize = 60_000;
const TABLE_HEAD: &str = "\n| Test | Result | Duration |\n|---|---|---|\n";

const EXPECTED_HEAD: &str = "\nExpected failures, from a known defect the case names:\n\n";

/// What the run knows about itself beyond its combinations.
pub struct RunContext {
    /// Wall clock of the whole run. `None` for a run that stopped before its first case.
    pub elapsed: Option<Duration>,
    /// Combinations run at once. Shown only above 1.
    pub parallel: usize,
    /// [`crate::facts::ClusterFacts::summary`]. `None` when the cluster never answered.
    pub facts: Option<String>,
    /// The operators the run depends on. `None` when they could not be read.
    pub operators: Option<crate::operators::RunOperators>,
    /// `--shard` as `i/n`, when the run is one part of a sharded run.
    pub shard: Option<String>,
    /// `--release`, when the run installed `jig.yaml`'s `operators:` at an SDP release's versions.
    pub release: Option<String>,
}

/// The comment for a whole run: a count, one table row per combination with failures first, a
/// collapsed section per failure, and the setup.
pub fn render(
    reports: &[RunReport],
    stopped: Option<&StopSummary>,
    context: &RunContext,
) -> String {
    let rows: Vec<(&RunReport, &CombinationReport)> = {
        let (failed, rest): (Vec<_>, Vec<_>) = reports
            .iter()
            .flat_map(|report| report.combinations.values().map(move |c| (report, c)))
            .partition(|(_, c)| c.outcome.is_failure());
        failed.into_iter().chain(rest).collect()
    };
    let several_cases = reports.len() > 1;

    let setup = format!("\n{}\n", setup(reports, context));
    let mut out = String::new();
    // Without a combination the count says nothing, and the stop reason is the news.
    if !(rows.is_empty() && stopped.is_some()) {
        out.push_str(&headline(reports, &rows, context.elapsed));
        out.push('\n');
    }
    if let Some(stop) = stopped {
        if !out.is_empty() {
            out.push('\n');
        }
        let _ = writeln!(
            out,
            "The run stopped: {}",
            code_span(first_line(&stop.reason))
        );
        if !stop.cases_not_started.is_empty() {
            let cases: Vec<String> = stop
                .cases_not_started
                .iter()
                .map(|c| code_span(c))
                .collect();
            let _ = writeln!(out, "Not started: {}.", cases.join(", "));
        }
    }

    let table: Vec<String> = rows
        .iter()
        .map(|(report, combination)| {
            format!(
                "| {} | {} | {} |\n",
                cell(&name(report, combination, several_cases)),
                result(&combination.outcome),
                combination.elapsed.map_or_else(|| "–".to_string(), seconds)
            )
        })
        .collect();
    let failures: Vec<String> = rows
        .iter()
        .filter(|(_, c)| c.outcome.is_failure())
        .map(|(report, combination)| failure(report, combination, several_cases))
        .collect();
    let (failed_rows, other_rows) = table.split_at(failures.len());
    let expected: Vec<String> = rows
        .iter()
        .filter_map(|(report, combination)| {
            let defect = combination.known_defect.as_ref()?;
            (combination.outcome == CombinationOutcome::ExpectedFailure).then(|| {
                format!(
                    "- {}: {}, {}\n",
                    code_span(&name(report, combination, several_cases)),
                    code_span(&defect.reference),
                    code_span(&defect.reason)
                )
            })
        })
        .collect();

    // The headline, the stop reason and the setup are always kept. Failed rows, then failure
    // sections, then the other rows take what is left of [`BUDGET`], so a large table cannot push
    // out the failures. `rows` puts every failure first, which `split_at` relies on.
    let mut left = BUDGET.saturating_sub(out.len() + setup.len());
    if !rows.is_empty() {
        left = left.saturating_sub(TABLE_HEAD.len());
    }
    let failed_rows = fitting(failed_rows, &mut left);
    let sections = fitting(&failures, &mut left);
    if !expected.is_empty() {
        left = left.saturating_sub(EXPECTED_HEAD.len());
    }
    let expected_shown = fitting(&expected, &mut left);
    let other_rows = fitting(other_rows, &mut left);

    if !rows.is_empty() {
        out.push_str(TABLE_HEAD);
        out.extend(failed_rows.iter().chain(other_rows).map(String::as_str));
        out.push_str(&not_shown(
            rows.len() - failed_rows.len() - other_rows.len(),
            "combination",
        ));
    }
    out.extend(sections.iter().map(String::as_str));
    out.push_str(&not_shown(failures.len() - sections.len(), "failure"));
    if !expected.is_empty() {
        out.push_str(EXPECTED_HEAD);
        out.extend(expected_shown.iter().map(String::as_str));
        out.push_str(&not_shown(
            expected.len() - expected_shown.len(),
            "expected failure",
        ));
    }

    out.push_str(&setup);
    out
}

fn headline(
    reports: &[RunReport],
    rows: &[(&RunReport, &CombinationReport)],
    elapsed: Option<Duration>,
) -> String {
    let (mut passed, mut failed, mut skipped, mut expected) = (0, 0, 0, 0);
    for (_, combination) in rows {
        match combination.outcome {
            CombinationOutcome::Passed => passed += 1,
            CombinationOutcome::Skipped(_) => skipped += 1,
            CombinationOutcome::ExpectedFailure => expected += 1,
            CombinationOutcome::Failed
            | CombinationOutcome::Errored(_)
            | CombinationOutcome::Running
            | CombinationOutcome::UnexpectedPass => failed += 1,
        }
    }
    let mut line = match reports {
        [report] => format!("{}: ", code_span(&report.case)),
        _ => String::new(),
    };
    let _ = write!(line, "**{passed}/{} passed**", rows.len());
    if let Some(elapsed) = elapsed {
        let _ = write!(line, " in {}", seconds(elapsed));
    }
    let expected_what = if expected == 1 {
        "expected failure"
    } else {
        "expected failures"
    };
    for (count, what) in [
        (failed, "failed"),
        (expected, expected_what),
        (skipped, "skipped"),
    ] {
        if count > 0 {
            let _ = write!(line, ", {count} {what}");
        }
    }
    line.push('.');
    // Under `--repeat` the count above is of attempts, and a flake shows as a combination some of
    // whose attempts failed, which the table only says row by row. Those come first, as they do
    // in the terminal.
    let (failed, passed): (Vec<_>, Vec<_>) = reports
        .iter()
        .flat_map(|report| report.repeat_counts().into_iter().map(move |c| (report, c)))
        .filter(|(_, count)| count.passed + count.failed > 0)
        .partition(|(_, count)| count.failed > 0);
    for (report, count) in failed.iter().chain(&passed) {
        let ran = count.passed + count.failed;
        let label = crate::plan::dimensions_label(
            &count.dimensions.clone().into_iter().collect::<Vec<_>>(),
        );
        let name = match (reports.len() > 1, label.is_empty()) {
            (true, false) => format!("{} ({label})", report.case),
            (_, true) => report.case.clone(),
            (false, false) => label,
        };
        let _ = write!(
            line,
            "\n- {}: {} of {ran} attempts failed",
            code_span(&name),
            count.failed
        );
        if count.skipped > 0 {
            let _ = write!(line, ", {} skipped", count.skipped);
        }
    }
    line
}

/// The case only when several ran, the combination only when it has dimensions.
fn name(report: &RunReport, combination: &CombinationReport, several_cases: bool) -> String {
    let label = combination.label();
    match (several_cases, label.is_empty()) {
        (true, false) => format!("{} ({label})", report.case),
        (_, true) => report.case.clone(),
        (false, false) => label,
    }
}

fn result(outcome: &CombinationOutcome) -> String {
    match outcome {
        CombinationOutcome::Passed => "✅ passed".to_string(),
        CombinationOutcome::Failed => "❌ failed".to_string(),
        CombinationOutcome::Errored(_) => "❌ errored".to_string(),
        CombinationOutcome::Skipped(reason) => format!("⏭️ skipped, {}", cell(reason)),
        CombinationOutcome::Running => "❔ no outcome recorded".to_string(),
        CombinationOutcome::ExpectedFailure => "⚠️ expected failure".to_string(),
        CombinationOutcome::UnexpectedPass => "❌ passed unexpectedly".to_string(),
    }
}

/// A `<details>` block with every failed task's error, or the combination's own when it errored,
/// and the command that runs it again.
fn failure(report: &RunReport, combination: &CombinationReport, several_cases: bool) -> String {
    let mut out = format!(
        "\n<details>\n<summary>❌ <code>{}</code></summary>\n",
        html(&name(report, combination, several_cases))
    );
    if let CombinationOutcome::Errored(error) = &combination.outcome {
        let _ = write!(
            out,
            "\nErrored before a task failed:\n\n{}",
            error_block(error)
        );
    }
    if let (CombinationOutcome::UnexpectedPass, Some(defect)) =
        (&combination.outcome, &combination.known_defect)
    {
        let _ = writeln!(
            out,
            "\nEvery task passed, so the defect {} may be fixed: remove `known_defect`.",
            code_span(&defect.reference)
        );
    }
    if let Some(error) = combination.failed_by_teardown() {
        let _ = write!(
            out,
            "\nEvery task passed, and teardown failed:\n\n{}",
            error_block(error)
        );
    }
    for task in combination.failed_tasks() {
        if let TaskOutcome::Failed(error) = &task.outcome {
            let _ = write!(
                out,
                "\n{} failed:\n\n{}",
                code_span(&task.id),
                error_block(error)
            );
        }
        // The last diff is the state the task gave up on.
        if let Some((_, diff)) = task
            .log
            .entries()
            .into_iter()
            .rfind(|(kind, _)| *kind == Detail::Diff)
        {
            let _ = write!(out, "\nLast diff:\n\n{}", error_block(&diff));
        }
    }
    // A combination that failed before an interrupt is failed, and only these say the signal came.
    for task in &combination.tasks {
        if let TaskOutcome::Cancelled(reason) = &task.outcome {
            let _ = writeln!(
                out,
                "\n{} cancelled: {}",
                code_span(&task.id),
                code_span(first_line(reason))
            );
        }
    }
    let _ = write!(
        out,
        "\nReproduce:\n\n{}\n</details>\n",
        fenced("sh", &report.reproduce_command(combination))
    );
    out
}

/// The first [`ERROR_LINES`] lines of an error, each cut at [`LINE_CHARS`], and a count of what
/// was left out.
fn error_block(error: &str) -> String {
    let lines: Vec<&str> = error.lines().collect();
    let shown: Vec<String> = lines
        .iter()
        .take(ERROR_LINES)
        .map(|line| match line.char_indices().nth(LINE_CHARS) {
            Some((cut, _)) => format!("{}…", &line[..cut]),
            None => (*line).to_string(),
        })
        .collect();
    let mut out = fenced("", &shown.join("\n"));
    if lines.len() > ERROR_LINES {
        let _ = writeln!(out, "\n{} more lines not shown.", lines.len() - ERROR_LINES);
    }
    out
}

/// One line of what the run was given: the jig version, the cluster facts, the operators, `--parallel`, `--shard`, `--release`, and the
/// `--set`, `--image` and `--add` values of every case.
fn setup(reports: &[RunReport], context: &RunContext) -> String {
    let mut parts = vec![format!("jig {}", env!("CARGO_PKG_VERSION"))];
    if let Some(facts) = &context.facts {
        parts.push(format!("cluster facts {}", code_span(facts)));
    }
    for line in context
        .operators
        .iter()
        .flat_map(crate::operators::RunOperators::startup_lines)
    {
        parts.push(format!("operator {}", code_span(&line)));
    }
    if context.parallel > 1 {
        parts.push(code_span(&format!("--parallel {}", context.parallel)));
    }
    if let Some(shard) = &context.shard {
        parts.push(code_span(&format!("--shard {shard}")));
    }
    if let Some(release) = &context.release {
        parts.push(code_span(&format!("--release {release}")));
    }
    let mut consts = BTreeMap::new();
    let mut images = BTreeMap::new();
    let mut added = BTreeSet::new();
    for report in reports {
        consts.extend(report.command_line.consts.iter());
        images.extend(report.command_line.images.iter());
        for (name, values) in &report.command_line.added {
            for value in values {
                added.insert((name, value));
            }
        }
    }
    for (name, value) in consts {
        parts.push(code_span(&format!("--set {name}={value}")));
    }
    for (name, flag) in images {
        for argument in flag.arguments(name) {
            parts.push(code_span(&format!("--image {argument}")));
        }
    }
    for (name, value) in added {
        parts.push(code_span(&format!("--add {name}={value}")));
    }
    format!("Setup: {}.", parts.join(", "))
}

/// The leading parts that fit in `left`, which is reduced by their length.
/// Once a stage is cut, nothing after it is shown, so a shorter later item cannot take the place
/// of a more important one that did not fit.
fn fitting<'a>(parts: &'a [String], left: &mut usize) -> &'a [String] {
    let mut shown = 0;
    for part in parts {
        if part.len() > *left {
            *left = 0;
            break;
        }
        *left -= part.len();
        shown += 1;
    }
    &parts[..shown]
}

/// The line saying that `count` of `what` were cut to fit [`BUDGET`], or nothing when none were.
fn not_shown(count: usize, what: &str) -> String {
    match count {
        0 => String::new(),
        1 => format!("\n1 more {what} not shown. See the job log or `--report-json`.\n"),
        _ => format!("\n{count} more {what}s not shown. See the job log or `--report-json`.\n"),
    }
}

fn seconds(elapsed: Duration) -> String {
    format!("{:.1} s", elapsed.as_secs_f64())
}

fn first_line(text: &str) -> &str {
    let line = text.lines().next().unwrap_or_default();
    line.strip_suffix(':').unwrap_or(line)
}

/// A code span for a table cell. GitHub splits a row at a `|` even inside a code span, unless it is
/// escaped.
fn cell(text: &str) -> String {
    code_span(text).replace('|', "\\|")
}

/// `text` on one line as a code span, delimited by one backtick more than the longest run in it.
/// Inside a code span GitHub renders no HTML and links no `@name` or `#123`.
fn code_span(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let ticks = "`".repeat(longest_backtick_run(&text) + 1);
    // A space on each side keeps a leading or trailing backtick from joining the delimiter, and
    // the reader strips exactly one from each side.
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{ticks}{pad}{text}{pad}{ticks}")
}

/// A fenced code block one backtick longer than the longest run in `text`, and at least three.
fn fenced(info: &str, text: &str) -> String {
    let fence = "`".repeat((longest_backtick_run(text) + 1).max(3));
    format!("{fence}{info}\n{text}\n{fence}\n")
}

fn longest_backtick_run(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

/// Text inside an HTML element.
fn html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}
