use std::{path::Path, time::Duration};

use jig_core::{
    config::{CommandLineValues, ImageFlag},
    events::Event,
    markdown::{self, RunContext},
    operators::{Operator, RunOperators},
    report::{RunReport, StopSummary},
};
use pulldown_cmark::{Event as MdEvent, Options, Parser, Tag, TagEnd};

/// The comment as GitHub reads it.
#[derive(Debug, Default)]
struct Document {
    /// Each table row after the header, as the rendered text of each cell.
    rows: Vec<Vec<String>>,
    /// The text of every paragraph outside the table and the code blocks, code spans included.
    paragraphs: Vec<String>,
    /// Every fenced block, with its info string.
    code_blocks: Vec<(String, String)>,
    /// Every raw HTML block and inline HTML.
    html: String,
    /// Text a reader sees outside code, where GitHub would render `@name` and `#123` as links.
    prose: String,
}

fn parse(markdown: &str) -> Document {
    let mut document = Document::default();
    let mut row: Option<Vec<String>> = None;
    let mut in_head = false;
    let mut paragraph: Option<String> = None;
    let mut block: Option<(String, String)> = None;
    for event in Parser::new_ext(markdown, Options::ENABLE_TABLES) {
        match event {
            MdEvent::Start(Tag::TableHead) => in_head = true,
            MdEvent::End(TagEnd::TableHead) => in_head = false,
            MdEvent::Start(Tag::TableRow) => row = Some(Vec::new()),
            MdEvent::End(TagEnd::TableRow) => document.rows.extend(row.take()),
            MdEvent::Start(Tag::TableCell) if !in_head => {
                row.as_mut()
                    .expect("a cell is in a row")
                    .push(String::new());
            }
            MdEvent::Start(Tag::Paragraph) => paragraph = Some(String::new()),
            MdEvent::End(TagEnd::Paragraph) => document.paragraphs.extend(paragraph.take()),
            MdEvent::Start(Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(info))) => {
                block = Some((info.to_string(), String::new()));
            }
            MdEvent::End(TagEnd::CodeBlock) => document.code_blocks.extend(block.take()),
            MdEvent::Html(html) | MdEvent::InlineHtml(html) => document.html.push_str(&html),
            MdEvent::Text(text) => {
                if let Some((_, code)) = &mut block {
                    code.push_str(&text);
                    continue;
                }
                document.prose.push_str(&text);
                push(&mut row, &mut paragraph, in_head, &text);
            }
            MdEvent::Code(code) => push(&mut row, &mut paragraph, in_head, &code),
            MdEvent::SoftBreak => push(&mut row, &mut paragraph, in_head, "\n"),
            _ => {}
        }
    }
    document
}

fn push(row: &mut Option<Vec<String>>, paragraph: &mut Option<String>, in_head: bool, text: &str) {
    if let Some(cell) = row
        .as_mut()
        .and_then(|row| row.last_mut())
        .filter(|_| !in_head)
    {
        cell.push_str(text);
    } else if let Some(paragraph) = paragraph {
        paragraph.push_str(text);
    }
}

fn context() -> RunContext {
    RunContext {
        elapsed: Some(Duration::from_millis(190_300)),
        parallel: 1,
        shard: None,
        release: None,
        facts: Some("openshift=false (detected)".to_string()),
        operators: None,
    }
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

fn passed(report: &mut RunReport, index: usize, seconds: u64) {
    task(report, index, "install", None);
    report.finish(index, true, Duration::from_secs(seconds));
}

/// One combination in each outcome.
fn mixed_report() -> RunReport {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    for (index, version) in ["3.9.4", "3.9.5", "3.9.6", "3.9.7", "3.9.8"]
        .into_iter()
        .enumerate()
    {
        report.plan(index, dims(version));
    }
    passed(&mut report, 0, 41);
    task(&mut report, 1, "install", None);
    task(
        &mut report,
        1,
        "check-znode",
        Some("assertion timed out after 5m\nStatefulSet/zk-server-default: readyReplicas 0 != 1"),
    );
    report.finish(1, false, Duration::from_mins(5));
    report.error(2, "namespace jig-znode-2 already exists");
    report.skip(3, "fail-fast".to_string());
    // `plan` leaves an untouched combination `running`.
    report
}

#[test]
fn a_passing_run_is_a_headline_a_table_and_the_setup() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    for (index, version) in ["3.9.4", "3.9.5"].into_iter().enumerate() {
        report.plan(index, dims(version));
        passed(&mut report, index, 90 + index as u64);
    }

    let markdown = markdown::render(&[report], None, &context());
    let document = parse(&markdown);

    assert_eq!(document.paragraphs[0], "znode: 2/2 passed in 190.3 s.");
    assert_eq!(
        document.rows,
        [
            ["zookeeper_version=3.9.4", "✅ passed", "90.0 s"],
            ["zookeeper_version=3.9.5", "✅ passed", "91.0 s"],
        ]
    );
    assert!(document.html.is_empty(), "{markdown}");
    assert!(document.code_blocks.is_empty(), "{markdown}");
    assert_eq!(
        document.paragraphs.last().unwrap(),
        &format!(
            "Setup: jig {}, cluster facts openshift=false (detected).",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn failures_come_first_and_each_has_its_error_and_reproduce_command() {
    let markdown = markdown::render(&[mixed_report()], None, &context());
    let document = parse(&markdown);

    // A combination without a verdict counts as failed, as in the end-of-run counts.
    assert_eq!(
        document.paragraphs[0],
        "znode: 1/5 passed in 190.3 s, 3 failed, 1 skipped."
    );
    assert_eq!(
        document.rows,
        [
            ["zookeeper_version=3.9.5", "❌ failed", "300.0 s"],
            ["zookeeper_version=3.9.6", "❌ errored", "–"],
            ["zookeeper_version=3.9.4", "✅ passed", "41.0 s"],
            ["zookeeper_version=3.9.7", "⏭️ skipped, fail-fast", "–"],
            ["zookeeper_version=3.9.8", "❔ no outcome recorded", "–"],
        ]
    );
    assert_eq!(document.html.matches("<details>").count(), 2, "{markdown}");
    assert!(
        document
            .paragraphs
            .contains(&"check-znode failed:".to_string())
    );
    assert!(
        document
            .paragraphs
            .contains(&"Errored before a task failed:".to_string())
    );
    assert_eq!(
        document.code_blocks,
        [
            (
                String::new(),
                "assertion timed out after 5m\nStatefulSet/zk-server-default: readyReplicas 0 != \
                 1\n"
                .to_string()
            ),
            (
                "sh".to_string(),
                "jig run --case znode --set zookeeper_version=3.9.5\n".to_string()
            ),
            (
                String::new(),
                "namespace jig-znode-2 already exists\n".to_string()
            ),
            (
                "sh".to_string(),
                "jig run --case znode --set zookeeper_version=3.9.6\n".to_string()
            ),
        ]
    );
}

#[test]
fn every_failed_task_of_a_combination_is_shown() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    task(&mut report, 0, "check-a", Some("a is wrong"));
    task(&mut report, 0, "check-b", Some("b is wrong"));
    report.finish(0, false, Duration::from_secs(3));

    let document = parse(&markdown::render(&[report], None, &context()));

    assert!(document.paragraphs.contains(&"check-a failed:".to_string()));
    assert!(document.paragraphs.contains(&"check-b failed:".to_string()));
}

/// The interrupt that stopped the rest of a failed combination is in its section.
#[test]
fn a_task_the_interrupt_cancelled_is_named_in_the_failure() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    task(&mut report, 0, "check-a", Some("a is wrong"));
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "slow".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskCancelled {
            task_id: "slow".to_string(),
            reason: "interrupted while running 'sleep 300'".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(3));

    let document = parse(&markdown::render(&[report], None, &context()));

    assert!(
        document
            .paragraphs
            .contains(&"slow cancelled: interrupted while running 'sleep 300'".to_string()),
        "{document:#?}"
    );
}

#[test]
fn a_long_error_is_cut_to_its_first_lines() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    let mut error: Vec<String> = (1..=40).map(|n| format!("line {n}")).collect();
    error[1] = "x".repeat(500);
    task(&mut report, 0, "check", Some(&error.join("\n")));
    report.finish(0, false, Duration::from_secs(3));

    let document = parse(&markdown::render(&[report], None, &context()));

    let shown: Vec<&str> = document.code_blocks[0].1.lines().collect();
    assert_eq!(shown.len(), 15);
    assert_eq!(shown[0], "line 1");
    assert_eq!(shown[1], format!("{}…", "x".repeat(200)));
    assert_eq!(shown[14], "line 15");
    assert!(
        document
            .paragraphs
            .contains(&"25 more lines not shown.".to_string())
    );
}

#[test]
fn several_cases_name_the_case_in_each_row_and_not_in_the_headline() {
    let mut znode = RunReport::new("znode", Path::new("tests"), false);
    znode.plan(0, dims("3.9.5"));
    passed(&mut znode, 0, 10);
    let mut smoke = RunReport::new("smoke", Path::new("tests"), false);
    smoke.plan(0, Vec::new());
    passed(&mut smoke, 0, 20);

    let document = parse(&markdown::render(&[znode, smoke], None, &context()));

    assert_eq!(document.paragraphs[0], "2/2 passed in 190.3 s.");
    assert_eq!(
        document.rows,
        [
            ["znode (zookeeper_version=3.9.5)", "✅ passed", "10.0 s"],
            ["smoke", "✅ passed", "20.0 s"],
        ]
    );
}

#[test]
fn a_stopped_run_says_why_and_names_the_cases_it_never_reached() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    report.plan(1, dims("3.9.6"));
    task(&mut report, 0, "install-minio", Some("connection refused"));
    report.finish(0, false, Duration::from_secs(2));
    report.skip(1, "run stopped".to_string());
    let stopped = StopSummary {
        reason: "helm release 'minio' could not connect:\ndial tcp 127.0.0.1:9".to_string(),
        cases_not_started: vec!["delete-rolegroup".to_string()],
    };

    let document = parse(&markdown::render(&[report], Some(&stopped), &context()));

    assert_eq!(
        document.paragraphs[1],
        "The run stopped: helm release 'minio' could not connect\nNot started: delete-rolegroup."
    );
    assert_eq!(document.rows[1][1], "⏭️ skipped, run stopped");
}

#[test]
fn a_run_stopped_before_its_first_case_has_no_table() {
    let stopped = StopSummary {
        reason: "the Kubernetes API server at k3d-jig does not answer".to_string(),
        cases_not_started: vec!["znode".to_string(), "smoke".to_string()],
    };
    let context = RunContext {
        elapsed: None,
        parallel: 1,
        shard: None,
        release: None,
        facts: None,
        operators: None,
    };

    let document = parse(&markdown::render(&[], Some(&stopped), &context));

    assert_eq!(
        document.paragraphs[0],
        "The run stopped: the Kubernetes API server at k3d-jig does not answer\nNot started: \
         znode, smoke."
    );
    assert!(document.rows.is_empty());
}

#[test]
fn the_setup_names_what_the_command_line_changed() {
    let command_line = CommandLineValues {
        added: [("zookeeper_version".to_string(), vec!["3.9.9".to_string()])].into(),
        images: [(
            "zookeeper_version".to_string(),
            ImageFlag::Every(
                "oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev".to_string(),
            ),
        )]
        .into(),
        consts: [("keycloak_version".to_string(), "26.4.0".to_string())].into(),
        release: None,
    };
    let mut report =
        RunReport::new("znode", Path::new("tests"), false).with_command_line(&command_line);
    report.plan(0, dims("3.9.5"));
    passed(&mut report, 0, 10);
    let context = RunContext {
        parallel: 2,
        shard: None,
        release: None,
        ..context()
    };

    let document = parse(&markdown::render(&[report], None, &context));

    assert_eq!(
        document.paragraphs.last().unwrap(),
        &format!(
            "Setup: jig {}, cluster facts openshift=false (detected), --parallel 2, --set \
             keycloak_version=26.4.0, --image \
             zookeeper_version=oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev, --add \
             zookeeper_version=3.9.9.",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn the_setup_names_the_operators_the_run_used() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    passed(&mut report, 0, 10);
    let context = RunContext {
        operators: Some(RunOperators {
            operators: vec![Operator {
                service: "stackable-operators/zookeeper-operator".to_string(),
                crds: vec!["zookeeperclusters.zookeeper.stackable.tech".to_string()],
                containers: Vec::new(),
                service_gone: false,
            }],
            without_webhook: Vec::new(),
        }),
        ..context()
    };

    let document = parse(&markdown::render(&[report], None, &context));

    assert_eq!(
        document.paragraphs.last().unwrap(),
        &format!(
            "Setup: jig {}, cluster facts openshift=false (detected), operator zookeeper-operator  \
             not running in the cluster: no pod behind Service \
             stackable-operators/zookeeper-operator.",
            env!("CARGO_PKG_VERSION")
        )
    );
}

/// A dimension value and an error are whatever the config and the cluster said. None of it may
/// split a row, open HTML, close the `<details>`, end a code block early or mention anyone.
#[test]
fn hostile_names_and_errors_stay_text() {
    let hostile = "a|b`c``d\n<img src=x onerror=alert(1)>@someone #12 </details> **bold**";
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, vec![("mode".to_string(), hostile.to_string())]);
    report.plan(1, vec![("mode".to_string(), "`".to_string())]);
    task(
        &mut report,
        0,
        "check",
        Some(&format!(
            "first ```\n```\n</details>\n<script>x</script>\n{hostile}"
        )),
    );
    report.finish(0, false, Duration::from_secs(1));
    passed(&mut report, 1, 1);

    let markdown = markdown::render(&[report], None, &context());
    let document = parse(&markdown);

    let flattened = hostile.replace('\n', " ");
    assert_eq!(
        document.rows,
        [
            [
                format!("mode={flattened}"),
                "❌ failed".to_string(),
                "1.0 s".to_string()
            ],
            [
                "mode=`".to_string(),
                "✅ passed".to_string(),
                "1.0 s".to_string()
            ],
        ],
        "{markdown}"
    );
    let tags: Vec<&str> = regex::Regex::new(r"</?([a-zA-Z]+)")
        .unwrap()
        .captures_iter(&document.html)
        .map(|c| c.get(1).unwrap().as_str())
        .collect();
    assert_eq!(
        tags,
        ["details", "summary", "code", "code", "summary", "details"],
        "{markdown}"
    );
    assert!(
        document.html.contains(&format!(
            "<code>mode={}</code>",
            flattened
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        )),
        "{}",
        document.html
    );
    assert_eq!(
        document.code_blocks[0].1,
        format!("first ```\n```\n</details>\n<script>x</script>\n{hostile}\n")
    );
    assert!(!document.prose.contains('@'), "{}", document.prose);
    assert!(!document.prose.contains('#'), "{}", document.prose);
}

#[test]
fn a_failed_assertion_shows_its_last_diff() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    task(&mut report, 0, "install", None);
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "check".to_string(),
        },
    );
    for actual in ["0", "1"] {
        report.observe(
            0,
            &Event::AssertionFailed {
                task_id: "check".to_string(),
                kind: "ConfigMap".to_string(),
                name: "demo".to_string(),
                diff: format!("data:\n-   ready: {actual}\n+   ready: 2\n"),
            },
        );
    }
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "check".to_string(),
            error: "ConfigMap/demo: data.ready is 1, expected 2".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(3));

    let document = parse(&markdown::render(&[report], None, &context()));

    assert!(document.paragraphs.contains(&"Last diff:".to_string()));
    assert_eq!(
        document.code_blocks[1],
        (
            String::new(),
            "data:\n-   ready: 1\n+   ready: 2\n".to_string()
        )
    );
}

/// GitHub rejects a comment body over this many characters.
const GITHUB_COMMENT_LIMIT: usize = 65_536;

#[test]
fn failures_that_do_not_fit_in_a_comment_are_counted() {
    let long = |what: &str| -> String {
        (0..50)
            .map(|line| format!("{what} {line}: {}", "x".repeat(250)))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    for index in 0..30 {
        report.plan(index, dims(&format!("3.9.{index}")));
        report.observe(
            index,
            &Event::TaskStarted {
                task_id: "check".to_string(),
            },
        );
        report.observe(
            index,
            &Event::AssertionFailed {
                task_id: "check".to_string(),
                kind: "ConfigMap".to_string(),
                name: "demo".to_string(),
                diff: long("diff"),
            },
        );
        report.observe(
            index,
            &Event::TaskFailed {
                task_id: "check".to_string(),
                error: long("error"),
            },
        );
        report.finish(index, false, Duration::from_secs(3));
    }

    let markdown = markdown::render(&[report], None, &context());
    let document = parse(&markdown);

    assert!(markdown.chars().count() < GITHUB_COMMENT_LIMIT);
    assert_eq!(document.rows.len(), 30);
    let shown = document.html.matches("<details>").count();
    assert!(shown > 0 && shown < 30, "{shown} sections shown");
    assert!(document.paragraphs.contains(&format!(
        "{} more failures not shown. See the job log or --report-json.",
        30 - shown
    )));
    assert!(document.paragraphs.last().unwrap().starts_with("Setup: "));
}

#[test]
fn a_matrix_too_large_for_a_comment_cuts_its_table() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    for index in 0..5_000 {
        report.plan(index, dims(&format!("3.9.{index}")));
        passed(&mut report, index, 1);
    }

    let markdown = markdown::render(&[report], None, &context());
    let document = parse(&markdown);

    assert!(markdown.chars().count() < GITHUB_COMMENT_LIMIT);
    assert_eq!(
        document.paragraphs[0],
        "znode: 5000/5000 passed in 190.3 s."
    );
    let shown = document.rows.len();
    assert!(shown > 0 && shown < 5_000, "{shown} rows shown");
    assert!(document.paragraphs.contains(&format!(
        "{} more combinations not shown. See the job log or --report-json.",
        5_000 - shown
    )));
    assert!(document.paragraphs.last().unwrap().starts_with("Setup: "));
}

#[test]
fn failures_are_kept_before_passed_rows_when_the_table_is_too_large() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    for index in 0..3_005 {
        report.plan(index, dims(&format!("3.9.{index}-{}", "x".repeat(100))));
        if index % 600 == 0 {
            task(&mut report, index, "check", Some("assertion timed out"));
            report.finish(index, false, Duration::from_secs(3));
        } else {
            passed(&mut report, index, 1);
        }
    }

    let markdown = markdown::render(&[report], None, &context());
    let document = parse(&markdown);

    assert!(markdown.chars().count() < GITHUB_COMMENT_LIMIT);
    assert_eq!(document.html.matches("<details>").count(), 6);
    let failed_rows = document
        .rows
        .iter()
        .filter(|row| row[1] == "❌ failed")
        .count();
    assert_eq!(failed_rows, 6);
    let shown = document.rows.len();
    assert!(shown > 6 && shown < 3_005, "{shown} rows shown");
    assert!(document.paragraphs.contains(&format!(
        "{} more combinations not shown. See the job log or --report-json.",
        3_005 - shown
    )));
    assert!(
        !document
            .paragraphs
            .iter()
            .any(|p| p.contains("failures not shown"))
    );
    assert!(document.paragraphs.last().unwrap().starts_with("Setup: "));
}

#[test]
fn failed_rows_are_cut_last_when_they_alone_do_not_fit() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    for index in 0..3_000 {
        report.plan(index, dims(&format!("3.9.{index}-{}", "x".repeat(100))));
        task(&mut report, index, "check", Some("assertion timed out"));
        report.finish(index, false, Duration::from_secs(3));
    }
    let markdown = markdown::render(&[report], None, &context());
    let document = parse(&markdown);

    assert!(markdown.chars().count() < GITHUB_COMMENT_LIMIT);
    let shown = document.rows.len();
    assert!(shown > 0 && shown < 3_000, "{shown} rows shown");
    assert!(document.paragraphs.contains(&format!(
        "{} more combinations not shown. See the job log or --report-json.",
        3_000 - shown
    )));
    assert!(
        document.paragraphs.contains(
            &"3000 more failures not shown. See the job log or --report-json.".to_string()
        )
    );
    assert!(document.paragraphs.last().unwrap().starts_with("Setup: "));
}

#[test]
fn no_passed_row_is_shown_while_a_failed_row_is_cut() {
    // What is left after the last failed row that fits depends on the name lengths, so try a range
    // of them to be sure some leave room for a short passed row.
    for padding in 100..140 {
        let mut report = RunReport::new("znode", Path::new("tests"), false);
        for index in 0..1_000 {
            report.plan(index, dims(&format!("3.9.{index}-{}", "x".repeat(padding))));
            task(&mut report, index, "check", Some("assertion timed out"));
            report.finish(index, false, Duration::from_secs(3));
        }
        for index in 1_000..1_100 {
            report.plan(index, dims("p"));
            passed(&mut report, index, 1);
        }
        let markdown = markdown::render(&[report], None, &context());
        let document = parse(&markdown);

        assert!(document.rows.len() < 1_000, "padding {padding}");
        assert!(
            document.rows.iter().all(|row| !row[1].contains("passed")),
            "padding {padding}: a passed row took the place of a failed one"
        );
    }
}

#[test]
fn the_setup_names_the_release_the_operators_were_installed_at() {
    let mut report = RunReport::new("znode", Path::new("tests"), false);
    report.plan(0, dims("3.9.5"));
    passed(&mut report, 0, 10);
    let context = RunContext {
        release: Some("26.11".to_string()),
        ..context()
    };

    let document = parse(&markdown::render(&[report], None, &context));

    assert_eq!(
        document.paragraphs.last().unwrap(),
        &format!(
            "Setup: jig {}, cluster facts openshift=false (detected), --release 26.11.",
            env!("CARGO_PKG_VERSION")
        )
    );
}
