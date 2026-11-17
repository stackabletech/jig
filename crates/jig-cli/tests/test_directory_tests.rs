//! Where a subcommand looks for its cases when `--test-directory` is not given.

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

const LISTING: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/listing");
const TWO_CASES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/two-cases");

fn jig_in(directory: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jig"))
        .current_dir(directory)
        .args(args)
        .env("KUBECONFIG", "/nonexistent")
        .output()
        .expect("jig must be runnable")
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "exit {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

/// An empty directory under the system temp directory, for a layout no fixture has.
fn empty_directory(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("jig-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("the temp directory is writable");
    root
}

#[test]
fn the_current_directory_is_searched_first() {
    let out = stdout(&jig_in(Path::new(LISTING), &["list", "cases"]));
    assert!(out.contains("narrow"), "{out}");
    assert!(out.contains("To run one:  jig run --case narrow"), "{out}");
}

/// An operator repository keeping jig's suite apart from kuttl's `tests/`.
#[test]
fn tests_jig_is_found_when_neither_the_current_directory_nor_tests_has_a_jig_yaml() {
    let root = empty_directory("tests-jig");
    let suite = root.join("tests/jig");
    std::fs::create_dir_all(suite.join("smoke")).unwrap();
    std::fs::write(suite.join("jig.yaml"), "consts: {}\n").unwrap();
    std::fs::write(
        suite.join("smoke/smoke.yaml"),
        "tasks:\n  - id: check\n    steps:\n      - run: \"true\"\n",
    )
    .unwrap();

    let out = stdout(&jig_in(&root, &["list", "cases"]));
    std::fs::remove_dir_all(&root).unwrap();
    assert!(out.contains("To run one:  jig run --case smoke"), "{out}");
}

#[test]
fn a_given_test_directory_wins_over_the_search() {
    let out = stdout(&jig_in(
        Path::new(LISTING),
        &["list", "cases", "--test-directory", TWO_CASES],
    ));
    assert!(
        out.contains(&format!(
            "jig run --test-directory {TWO_CASES} --case first"
        )),
        "{out}"
    );
}

#[test]
fn every_subcommand_refuses_when_the_search_finds_nothing() {
    let root = empty_directory("no-jig-yaml");
    for args in [
        &["run"][..],
        &["lint"],
        &["list", "cases"],
        &["list", "dimensions"],
        &["render", "--case", "smoke"],
    ] {
        let output = jig_in(&root, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert_eq!(
            stderr.trim_end(),
            "No jig.yaml in ., tests or tests/jig. Pass the directory holding it with \
             --test-directory",
            "{args:?}"
        );
    }
    std::fs::remove_dir_all(&root).unwrap();
}

/// The jig repository's own `tests/` holds a test directory per operator, so `jig run` in its root
/// is the first thing someone trying jig does.
#[test]
fn a_tests_directory_of_test_directories_names_them() {
    let root = empty_directory("tests-of-suites");
    std::fs::create_dir_all(root.join("tests/zookeeper")).unwrap();
    std::fs::write(root.join("tests/zookeeper/jig.yaml"), "consts: {}\n").unwrap();

    let output = jig_in(&root, &["lint"]);
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim_end(),
        "No jig.yaml in ., tests or tests/jig. These have one: tests/zookeeper. Pass one with \
         --test-directory"
    );
}
