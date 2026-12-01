use std::{path::Path, time::Duration};

use jig_core::{
    events::Event,
    junit,
    markdown::{self, RunContext},
    report::{self, RunReport, RunSummary},
    style::Style,
};

fn dims() -> Vec<(String, String)> {
    vec![("zookeeper_version".to_string(), "3.9.5".to_string())]
}

/// One combination run three times: attempts 1 and 3 pass, attempt 2 fails.
fn repeated(repeat: usize) -> RunReport {
    let mut report = RunReport::new("logging", Path::new("tests"), false);
    for index in 0..repeat {
        report.plan(index, dims());
        report.set_attempt(index, index + 1, repeat);
        report.observe(
            index,
            &Event::ScenarioStarted {
                name: "logging".to_string(),
                namespace: format!("jig-logging-{index}"),
            },
        );
        report.finish(index, index != 1, Duration::from_secs(10));
    }
    report
}

#[test]
fn each_combination_gets_a_line_saying_how_many_of_its_attempts_failed() {
    let reports = [repeated(3)];

    let repeats = report::render_repeats(&reports, Style::plain());
    assert!(
        repeats.contains("1 of 3 failed  zookeeper_version=3.9.5\n"),
        "{repeats}"
    );
    let counts = report::render_counts(&reports, None);
    assert!(
        counts.contains("2 passed, 1 failed, 0 skipped of 3 attempts"),
        "{counts}"
    );
    let rows = report::render_combinations(&reports, false, Style::plain());
    assert!(
        rows.contains("zookeeper_version=3.9.5, attempt 2/3"),
        "{rows}"
    );
}

#[test]
fn the_json_report_has_each_attempt_and_the_count_per_combination() {
    let summary = RunSummary::from_reports("run", &[repeated(3)], true, None, None);
    let json = serde_json::to_value(&summary).unwrap();

    let attempts: Vec<_> = json["cases"][0]["combinations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["attempt"].as_u64().unwrap())
        .collect();
    assert_eq!(attempts, [1, 2, 3]);
    let repeats = &json["cases"][0]["repeats"];
    assert_eq!(repeats.as_array().unwrap().len(), 1, "{repeats}");
    assert_eq!(repeats[0]["dimensions"]["zookeeper_version"], "3.9.5");
    assert_eq!(repeats[0]["attempts"], 3);
    assert_eq!(repeats[0]["passed"], 2);
    assert_eq!(repeats[0]["failed"], 1);
    assert_eq!(repeats[0]["skipped"], 0);
    // A reproduce command runs one attempt.
    let reproduce = json["cases"][0]["combinations"][1]["reproduce"]
        .as_str()
        .unwrap();
    assert!(!reproduce.contains("--repeat"), "{reproduce}");
}

/// `set_attempt` with a repeat of 1 changes nothing, so a run without `--repeat` reports as before.
#[test]
fn a_run_without_repeat_has_no_attempt_anywhere() {
    let reports = [repeated(1)];
    let json =
        serde_json::to_value(RunSummary::from_reports("run", &reports, true, None, None)).unwrap();

    assert!(json["cases"][0]["combinations"][0].get("attempt").is_none());
    assert!(json["cases"][0].get("repeats").is_none());
    assert_eq!(report::render_repeats(&reports, Style::plain()), "");
    assert!(report::render_counts(&reports, None).contains("of 1 combination"));
}

/// CI systems key a test's history on its name, and every attempt is the same test.
#[test]
fn every_attempt_is_a_junit_testcase_with_the_combinations_name() {
    let xml = junit::render("run", &[repeated(3)], true, None, None, None);

    assert_eq!(
        xml.matches("<testcase name=\"zookeeper_version=3.9.5\"")
            .count(),
        3,
        "{xml}"
    );
    assert!(
        !xml.contains("name=\"zookeeper_version=3.9.5, attempt"),
        "{xml}"
    );
    assert!(xml.contains("attempt  2 of 3"), "{xml}");
}

#[test]
fn the_markdown_names_each_attempt_and_counts_the_failures() {
    let context = RunContext {
        elapsed: None,
        parallel: 2,
        shard: None,
        release: None,
        facts: None,
        operators: None,
    };
    let md = markdown::render(&[repeated(3)], None, &context);

    assert!(md.contains("zookeeper_version=3.9.5, attempt 2/3"), "{md}");
    assert!(
        md.contains("- `zookeeper_version=3.9.5`: 1 of 3 attempts failed"),
        "{md}"
    );
}

#[test]
fn a_repeated_case_without_dimensions_is_named_after_the_case() {
    let mut report = RunReport::new("flaky", Path::new("tests"), false);
    for index in 0..2 {
        report.plan(index, Vec::new());
        report.set_attempt(index, index + 1, 2);
        report.finish(index, index == 0, Duration::from_secs(1));
    }

    let repeats = report::render_repeats(&[report], Style::plain());
    assert_eq!(repeats, "\n  1 of 2 failed  flaky\n");
}

/// Among many combinations, the flaky ones are the lines to find.
#[test]
fn combinations_with_a_failed_attempt_come_first_and_the_counts_line_up() {
    let mut report = RunReport::new("logging", Path::new("tests"), false);
    let versions = ["3.9.3", "3.9.4", "3.9.5"];
    let repeat = 10;
    for attempt in 0..repeat {
        for (position, version) in versions.iter().enumerate() {
            let index = attempt * versions.len() + position;
            report.plan(
                index,
                vec![("zookeeper_version".to_string(), version.to_string())],
            );
            report.set_attempt(index, attempt + 1, repeat);
            // 3.9.4 fails once, 3.9.5 every time.
            let passed = match *version {
                "3.9.4" => attempt != 3,
                "3.9.5" => false,
                _ => true,
            };
            report.finish(index, passed, Duration::from_secs(1));
        }
    }

    let repeats = report::render_repeats(&[report], Style::plain());
    assert_eq!(
        repeats,
        "\n  1 of 10 failed   zookeeper_version=3.9.4\
         \n  10 of 10 failed  zookeeper_version=3.9.5\
         \n  0 of 10 failed   zookeeper_version=3.9.3\n"
    );
}

/// A case `--fail-fast` or an interrupt never started is skipped attempt by attempt, and "0 of 0
/// failed" would read as a pass.
#[test]
fn a_combination_none_of_whose_attempts_ran_has_no_repeat_line() {
    let mut skipped = RunReport::new("later", Path::new("tests"), false);
    for index in 0..3 {
        skipped.plan(index, dims());
        skipped.set_attempt(index, index + 1, 3);
        skipped.skip(index, "fail-fast".to_string());
    }
    let reports = [repeated(3), skipped];

    let repeats = report::render_repeats(&reports, Style::plain());
    assert_eq!(
        repeats,
        "\n  1 of 3 failed  logging zookeeper_version=3.9.5\n"
    );
    let context = RunContext {
        elapsed: None,
        parallel: 1,
        shard: None,
        release: None,
        facts: None,
        operators: None,
    };
    let md = markdown::render(&reports, None, &context);
    assert!(!md.contains("of 0 attempts"), "{md}");
    assert!(md.contains("1 of 3 attempts failed"), "{md}");
}
