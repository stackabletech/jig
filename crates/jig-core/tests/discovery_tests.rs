use std::path::Path;

use jig_core::config::{discover_test_cases, find_test_directory};

#[test]
fn discover_test_cases_finds_smoke() {
    let cases = discover_test_cases(Path::new("tests/fixtures/simple/tests")).unwrap();
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].name, "smoke");
}

#[test]
fn discover_nonexistent_dir_returns_error() {
    let result = discover_test_cases(Path::new("tests/fixtures/nonexistent"));
    assert!(result.is_err());
}

/// A directory under the system temp directory holding a `jig.yaml` in each of `with_config`.
fn suite_with_configs(name: &str, with_config: &[&str]) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("jig-search-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("the temp directory is writable");
    for directory in with_config {
        std::fs::create_dir_all(root.join(directory)).expect("the temp directory is writable");
        std::fs::write(root.join(directory).join("jig.yaml"), "consts: {}\n")
            .expect("the temp directory is writable");
    }
    root
}

#[test]
fn the_search_takes_the_first_directory_with_a_jig_yaml() {
    for (with_config, expected) in [
        (&[".", "tests", "tests/jig"][..], "."),
        (&["tests", "tests/jig"], "tests"),
        (&["tests/jig"], "tests/jig"),
    ] {
        let root = suite_with_configs(&expected.replace(['.', '/'], "_"), with_config);
        let found = find_test_directory(&root);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, Some(expected.into()), "{with_config:?}");
    }
}

/// `tests/` is an operator repository's kuttl suite whether or not jig's config is in it.
#[test]
fn the_search_finds_nothing_without_a_jig_yaml() {
    let root = suite_with_configs("none", &[]);
    std::fs::create_dir_all(root.join("tests/jig")).unwrap();
    let found = find_test_directory(&root);
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(found, None);
}
