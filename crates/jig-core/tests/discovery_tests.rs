use std::path::Path;

use jig_core::config::discover_test_cases;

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
