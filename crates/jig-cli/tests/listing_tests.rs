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

const DEFAULT_PRESET: &str = "tests/fixtures/default-preset";

fn jig_in(directory: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(args)
        .args(["--test-directory", directory])
        .env("KUBECONFIG", "tests/fixtures/unreachable-kubeconfig.yaml")
        .output()
        .expect("jig must be runnable")
}

/// "(default)" and the example both name what a plain `jig run` picks, and that run applies
/// `default_preset`.
#[test]
fn the_default_combination_is_the_one_default_preset_picks() {
    let output = jig_in(DEFAULT_PRESET, &["list", "cases", "--expanded"]);
    let out = String::from_utf8_lossy(&output.stdout);

    assert!(out.contains("product_version=2.0.0  (default)"), "{out}");
    assert!(!out.contains("product_version=1.0.0  (default)"), "{out}");
    assert!(
        out.lines()
            .nth(1)
            .unwrap_or_default()
            .ends_with("--set product_version=2.0.0"),
        "{out}"
    );
}

/// `default_preset` runs only `a`, so a plain run picks no combination of `b`, and `--case b` is
/// refused there as it is by `jig run`.
#[test]
fn a_case_the_default_preset_leaves_out_has_no_default() {
    let output = jig_in(DEFAULT_PRESET, &["list", "cases", "--expanded"]);
    let out = String::from_utf8_lossy(&output.stdout);
    let b: Vec<&str> = out
        .lines()
        .skip_while(|line| !line.starts_with("b ("))
        .skip(1)
        .take_while(|line| line.starts_with("  "))
        .collect();

    assert_eq!(b.len(), 2, "{out}");
    assert!(b.iter().all(|line| !line.contains("(default)")), "{out}");

    for command in [
        &["list", "cases", "--expanded", "--case", "b"][..],
        &["run", "--case", "b"][..],
    ] {
        let output = jig_in(DEFAULT_PRESET, command);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{command:?}: {stderr}");
        assert!(
            stderr.contains("cannot use --case with a preset that has cases:"),
            "{command:?}: {stderr}"
        );
    }
}

/// `jig run` refuses this, so a listing of it would describe a run that cannot happen.
#[test]
fn a_case_and_a_preset_with_cases_are_refused_together() {
    let output = jig_in(
        DEFAULT_PRESET,
        &[
            "list",
            "cases",
            "--expanded",
            "--preset",
            "only_a",
            "--case",
            "b",
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("cannot use --case with a preset that has cases:"),
        "{stderr}"
    );
}

/// No `--case` was given, so the refusal names the preset rather than a case called `?`.
#[test]
fn a_preset_whose_cases_match_nothing_says_so() {
    for args in [
        &["list", "cases", "--expanded", "--preset", "matches_nothing"][..],
        &["run", "--preset", "matches_nothing"][..],
    ] {
        let output = jig_in(DEFAULT_PRESET, args);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(
            stderr.contains("preset 'matches_nothing' selects no case"),
            "{args:?}: {stderr}"
        );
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

/// A mistyped case is the commonest refusal, and the fix is one of a handful of names.
#[test]
fn an_unknown_case_is_refused_alike_by_every_subcommand_with_the_cases_listed() {
    for args in [&["run"][..], &["render"], &["list", "cases"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_jig"))
            .args(args)
            .args(["--case", "narow", "--test-directory", FIXTURE])
            .env("KUBECONFIG", "/nonexistent")
            .output()
            .expect("jig must be runnable");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert_eq!(
            stderr.trim_end(),
            format!("No case 'narow' in {FIXTURE}. Its cases: narrow, wide"),
            "{args:?}"
        );
    }
}

fn refusal(args: &[&str], test_directory: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(args)
        .args(["--test-directory", test_directory])
        .env("KUBECONFIG", "/nonexistent")
        .output()
        .expect("jig must be runnable");
    let stderr = String::from_utf8_lossy(&output.stderr)
        .trim_end()
        .to_string();
    assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
    stderr
}

/// The jig repository's own `tests/` holds a test directory per operator, so `jig run` there
/// without `--test-directory` is the first thing someone trying jig does.
#[test]
fn a_directory_of_test_directories_names_them() {
    for args in [&["run"][..], &["lint"], &["list", "cases"]] {
        let stderr = refusal(args, "tests/fixtures");
        assert!(
            stderr.starts_with("tests/fixtures has no jig.yaml, so it is not a test directory."),
            "{args:?}: {stderr}"
        );
        assert!(stderr.contains(" tests/fixtures/listing,"), "{stderr}");
        assert!(
            stderr.ends_with("Pass one with --test-directory"),
            "{stderr}"
        );
    }
}

#[test]
fn a_case_given_as_the_test_directory_is_named_as_one() {
    for args in [&["run"][..], &["lint"]] {
        assert_eq!(
            refusal(args, "tests/fixtures/listing/narrow"),
            "tests/fixtures/listing/narrow is a case. Run it with --test-directory \
             tests/fixtures/listing --case narrow",
            "{args:?}"
        );
    }
}

/// `Path::with_extension` would read `zk.v2` as the stem `zk` with the extension `v2`.
#[test]
fn a_case_with_a_dot_in_its_name_is_named_as_one() {
    let root = std::env::temp_dir().join(format!("jig-dotted-case-{}", std::process::id()));
    let case = root.join("zk.v2");
    std::fs::create_dir_all(&case).unwrap();
    std::fs::write(case.join("zk.v2.yaml"), "tasks: {}\n").unwrap();

    let stderr = refusal(&["lint"], case.to_str().unwrap());
    std::fs::remove_dir_all(&root).unwrap();
    assert!(
        stderr.ends_with(&format!(
            "is a case. Run it with --test-directory {} --case zk.v2",
            root.display()
        )),
        "{stderr}"
    );
}
