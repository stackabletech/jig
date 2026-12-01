//! `jig docs`, which agents in operator repositories read instead of the repository's docs/.

use std::process::{Command, Output};

fn jig_docs(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jig"))
        .arg("docs")
        .args(args)
        .output()
        .expect("jig must be runnable")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn without_a_topic_it_prints_the_index() {
    let output = jig_docs(&[]);
    assert!(output.status.success());
    let index = stdout(&output);
    assert!(index.contains("reference (docs/reference.md)"), "{index}");
    assert!(index.contains("operations (docs/operations.md)"), "{index}");
    assert!(index.lines().count() < 200, "the index is a page: {index}");
}

#[test]
fn a_blank_topic_prints_the_index() {
    let output = jig_docs(&[" "]);
    assert!(output.status.success());
    assert_eq!(stdout(&output), stdout(&jig_docs(&[])));
}

#[test]
fn a_page_name_prints_the_page_as_built_in() {
    let output = jig_docs(&["Operations"]);
    assert!(output.status.success());
    let page = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/operations.md"
    ))
    .expect("docs/operations.md must be readable");
    assert_eq!(stdout(&output).trim_end(), page.trim_end());
}

#[test]
fn words_print_the_matching_section_under_its_location() {
    let output = jig_docs(&["upgrade", "test"]);
    assert!(output.status.success());
    let text = stdout(&output);
    assert!(
        text.starts_with("[reference > Writing an upgrade test]\n\n## Writing an upgrade test\n"),
        "{text}"
    );
}

#[test]
fn words_no_heading_contains_are_refused_with_the_closest_headings() {
    let output = jig_docs(&["upgrading", "tests"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stdout(&output).is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("reference > Writing an upgrade test"),
        "{stderr}"
    );
}
