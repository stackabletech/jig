//! The plan has to be the same numbers the run will produce, or it is worse than not printing it.

use std::{collections::HashMap, path::Path};

use jig_core::{
    config::{Config, RunConfig, discover_test_cases},
    plan::plan,
};

fn trino_config() -> Config {
    Config::from_file(Path::new("../../tests/trino/jig.yaml")).expect("the fixture must be valid")
}

fn trino_case(name: &str) -> Vec<jig_core::config::TestCase> {
    discover_test_cases(Path::new("../../tests/trino"))
        .expect("the fixture must be valid")
        .into_iter()
        .filter(|case| case.name == name)
        .collect()
}

/// `tls` declares three dimensions, one of which the case pins to `last`, so the matrix is
/// 3 × 2 = 6 rather than 3 × 3 × 2.
#[test]
fn a_matrix_plan_counts_every_combination() {
    let planned = plan(
        &RunConfig::from(trino_config()),
        &trino_case("tls"),
        &HashMap::new(),
        None,
        true,
    )
    .unwrap();

    assert_eq!(planned.combination_count(), 6);
    assert_eq!(planned.summary(), "1 case, 6 combinations");
}

/// Without `--all` a case contributes the one combination a plain run would pick, so the plan is
/// not answering a different question from what is about to happen.
#[test]
fn a_plain_plan_is_one_combination_per_case() {
    let planned = plan(
        &RunConfig::from(trino_config()),
        &trino_case("tls"),
        &HashMap::new(),
        None,
        false,
    )
    .unwrap();

    assert_eq!(planned.summary(), "1 case, 1 combination");
    assert!(planned.cases[0].combinations[0].is_default);
}

/// The question the startup line exists to answer: did my `--set` narrow anything?
#[test]
fn a_set_narrows_the_plan() {
    let mut overrides = HashMap::new();
    overrides.insert("client_security".to_string(), "tls".to_string());

    let planned = plan(
        &RunConfig::from(trino_config()),
        &trino_case("tls"),
        &overrides,
        None,
        true,
    )
    .unwrap();

    assert_eq!(
        planned.combination_count(),
        2,
        "6 combinations pinned down to the two tls ones"
    );
    for combination in &planned.cases[0].combinations {
        assert!(
            combination.label().contains("client_security=tls,"),
            "every row should be pinned: {}",
            combination.label()
        );
    }
}

/// An image dimension is a mapping internally. It reached the listing as
/// `Mapping {"version": String("481"), "custom_image": Null}` until two copies of one formatter
/// were reduced to one, which is the bug this asserts against.
#[test]
fn an_image_dimension_prints_as_its_version() {
    let planned = plan(
        &RunConfig::from(trino_config()),
        &trino_case("logging"),
        &HashMap::new(),
        None,
        true,
    )
    .unwrap();

    let labels: Vec<String> = planned.cases[0]
        .combinations
        .iter()
        .map(jig_core::plan::Combination::label)
        .collect();

    assert_eq!(
        labels,
        vec![
            "trino_version=477".to_string(),
            "trino_version=481".to_string(),
            "trino_version=483".to_string(),
        ]
    );
}

/// Singular where it should be, because "1 cases, 1 combinations" in the first block a reader sees
/// is the kind of thing that makes them stop trusting the rest of the output.
#[test]
fn the_summary_is_singularised() {
    let planned = plan(
        &RunConfig::from(trino_config()),
        &trino_case("listener"),
        &HashMap::new(),
        None,
        true,
    )
    .unwrap();
    assert_eq!(planned.summary(), "1 case, 1 combination");
}

/// A `default_preset` with `default:` pins a plain run too, so the plan must show the pinned value
/// and not the dimension's own default.
#[test]
fn a_plain_plan_applies_preset_others() {
    let planned = plan(
        &RunConfig::from(trino_config()),
        &trino_case("tls"),
        &HashMap::new(),
        Some("last"),
        false,
    )
    .unwrap();

    let combination = &planned.cases[0].combinations[0];
    assert!(
        combination
            .dimensions
            .contains(&("client_security".to_string(), "tls_auth".to_string())),
        "{:?}",
        combination.dimensions
    );
    assert!(combination.is_default);
}
