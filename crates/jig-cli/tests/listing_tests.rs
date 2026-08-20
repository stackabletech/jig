//! What `jig list` says, because its whole job is getting someone from "what is in here" to a
//! command they can run. A listing that is correct but unusable has failed.

use std::process::Command;

const FIXTURE: &str = "tests/fixtures/listing";

fn list(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .arg("list")
        .args(args)
        .args(["--test-directory", FIXTURE])
        .output()
        .expect("jig must be runnable");
    assert!(
        output.status.success(),
        "exit {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn dimensions_are_listed_with_their_values_and_default() {
    let out = list(&["dimensions"]);
    assert!(out.contains("product_version"), "{out}");
    assert!(out.contains("1.0.0  (default)"), "{out}");
    assert!(out.contains("2.0.0"), "{out}");
    assert!(out.trim_end().ends_with("3 dimensions"), "{out}");
}

/// An `image` dimension's custom image is the difference between "2.0.0" and "2.0.0 from a dev
/// build", which is exactly what someone picking a combination wants to know.
#[test]
fn an_image_dimension_shows_its_custom_image() {
    assert!(
        list(&["dimensions"]).contains("custom image: oci.example.test/product:2.0.0-dev"),
        "the custom image belongs beside the version"
    );
}

#[test]
fn each_dimension_says_which_cases_use_it() {
    let out = list(&["dimensions"]);
    assert!(out.contains("used by  narrow, wide"), "{out}");
    assert!(out.contains("used by  wide"), "{out}");
}

/// The only way to notice a dimension that has gone stale in the config.
#[test]
fn a_dimension_no_case_uses_says_so() {
    let out = list(&["dimensions"]);
    let line = out
        .lines()
        .skip_while(|l| !l.starts_with("unused_everywhere"))
        .nth(3)
        .unwrap_or_default();
    assert_eq!(line.trim(), "used by  no case", "{out}");
}

/// The point of the feature: a listed combination and the command that runs it, without the reader
/// having to work out the transformation.
#[test]
fn the_expanded_listing_opens_with_a_command_you_can_run() {
    let out = list(&["cases", "--expanded"]);
    let mut lines = out.lines();
    assert!(
        lines.next().unwrap_or_default().contains("--set"),
        "the first line explains the transformation: {out}"
    );

    let command = lines.next().unwrap_or_default().trim();
    assert!(command.starts_with("jig run "), "{command}");
    assert!(command.contains("--test-directory "), "{command}");
    assert!(command.contains("--case "), "{command}");
    // A real combination, not a placeholder: a `<name>` would not survive being pasted.
    assert!(
        command.contains("--set product_version="),
        "the example is a real combination: {command}"
    );
    assert!(!command.contains('<'), "no placeholders: {command}");
}

/// The example is the *default* combination, which is the anchor a reader already has — and the only
/// place the default values are spelled out as flags rather than as a marker in a list.
#[test]
fn the_example_is_the_default_combination() {
    let out = list(&["cases", "--expanded"]);
    let command = out.lines().nth(1).unwrap_or_default().trim();

    // The line the listing marked as the default, as `name=value` pairs.
    let marked = out
        .lines()
        .find(|l| l.trim_end().ends_with("(default)"))
        .unwrap_or_else(|| panic!("no default marked in {out}"));

    let marked = marked.replace("(default)", "").trim().to_string();
    assert!(
        command.contains(&format!("--set {marked}")),
        "the example should be the default combination, verbatim: {marked} missing from {command}"
    );
}

/// Each combination is printed as the pairs `--set` takes. If that ever stops being true the hint
/// above becomes a lie, so it is worth pinning.
#[test]
fn a_combination_is_printed_as_the_pairs_set_takes() {
    let out = list(&["cases", "--expanded"]);
    let combination = out
        .lines()
        .find(|l| l.starts_with("  product_version="))
        .unwrap_or_else(|| panic!("no combination line in {out}"));

    let value = combination.replace("(default)", "").trim().to_string();
    // One value --set takes whole: comma-separated pairs, no spaces to quote around.
    assert!(
        !value.contains(' '),
        "a combination must paste as one argument: '{value}'"
    );
    for pair in value.split(',') {
        assert!(pair.contains('='), "'{pair}' is not a name=value pair");
    }
}

#[test]
fn the_plain_listing_also_says_how_to_run_one() {
    let out = list(&["cases"]);
    assert!(out.contains("narrow"), "{out}");
    assert!(out.contains("To run one:"), "{out}");
    assert!(
        out.contains("--expanded"),
        "it points at the fuller view: {out}"
    );
}
