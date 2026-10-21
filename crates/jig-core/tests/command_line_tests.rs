//! `--add` and `--image`: dimension values the command line supplies rather than `jig.yaml`.

use std::{collections::HashMap, path::Path, time::Duration};

use jig_core::{
    config::{
        Config, apply_preset_default, command_line_pins, discover_test_cases, run_combinations,
    },
    plan::plan,
    report::{RunReport, RunSummary},
    stamp::Stamp,
};
use rstest::rstest;

fn config() -> Config {
    let yaml = r#"
dimensions:
  zookeeper_version:
    type: image
    values:
      - "3.9.4"
      - version: "3.9.5"
        custom_image: "oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev"
    default: "3.9.4"
  listener_class:
    values: ["cluster-internal", "external-unstable"]
    default: "cluster-internal"
  use_server_tls:
    type: bool
presets:
  nightly:
    set:
      zookeeper_version: "3.9.4"
"#;
    yaml_serde::from_str(yaml).expect("the fixture must be valid")
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

fn scenario(dimensions: &str) -> jig_core::config::Scenario {
    yaml_serde::from_str(&format!("dimensions: {dimensions}\ntasks: []"))
        .expect("the fixture must be valid")
}

fn with(adds: &[(&str, &str)], images: &[(&str, &str)]) -> Config {
    let mut config = config();
    config
        .add_command_line_values(&pairs(adds), &pairs(images))
        .expect("the flags must be accepted");
    config
}

fn version(value: &yaml_serde::Value) -> &str {
    value
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
}

fn custom_image(value: &yaml_serde::Value) -> Option<&str> {
    value.get("custom_image").and_then(|v| v.as_str())
}

/// The combinations a run would execute with these `--add`, `--image` and `--set` flags.
fn run(
    adds: &[(&str, &str)],
    images: &[(&str, &str)],
    dimensions: &str,
    sets: &[(&str, &str)],
    matrix: bool,
) -> Vec<HashMap<String, yaml_serde::Value>> {
    let mut config = config();
    let overrides = command_line_pins(
        &mut config,
        &pairs(sets),
        &pairs(adds),
        &pairs(images),
        None,
    )
    .expect("the flags must resolve");
    run_combinations(&config, &scenario(dimensions), &overrides, None, matrix)
        .expect("the combinations must resolve")
}

#[test]
fn an_added_value_runs_on_a_plain_run() {
    let runs = run(
        &[("listener_class", "external-stable")],
        &[],
        "[listener_class]",
        &[],
        false,
    );

    assert_eq!(runs[0]["listener_class"], "external-stable");
}

#[test]
fn an_added_value_is_the_only_value_of_its_dimension_in_a_matrix_run() {
    let runs = run(
        &[("listener_class", "external-stable")],
        &[],
        "[listener_class, use_server_tls]",
        &[],
        true,
    );

    assert_eq!(runs.len(), 2, "use_server_tls still expands");
    assert!(
        runs.iter()
            .all(|run| run["listener_class"] == "external-stable")
    );
}

#[test]
fn an_added_value_beats_the_case_selector() {
    let runs = run(
        &[("zookeeper_version", "3.9.7")],
        &[],
        "[{zookeeper_version: last}]",
        &[],
        false,
    );

    assert_eq!(version(&runs[0]["zookeeper_version"]), "3.9.7");
}

#[test]
fn an_added_value_beats_a_preset_pin_on_the_same_dimension() {
    let mut config = config();

    let pins = command_line_pins(
        &mut config,
        &[],
        &pairs(&[("zookeeper_version", "3.9.7")]),
        &[],
        Some("nightly"),
    )
    .unwrap();

    assert_eq!(pins["zookeeper_version"], "3.9.7");
}

#[test]
fn a_set_to_last_agrees_with_the_added_value() {
    let runs = run(
        &[("listener_class", "external-stable")],
        &[],
        "[listener_class]",
        &[("listener_class", "last")],
        false,
    );

    assert_eq!(runs[0]["listener_class"], "external-stable");
}

/// A preset's `default:` fills in only what nothing pinned, and `--add` pins.
#[test]
fn a_preset_default_does_not_reach_an_added_dimension() {
    let mut config = config();
    let pins = command_line_pins(
        &mut config,
        &[],
        &pairs(&[("listener_class", "external-stable")]),
        &[],
        None,
    )
    .unwrap();

    let resolved = apply_preset_default(
        &config.dimensions,
        &scenario("[listener_class]").dimensions,
        &pins,
        Some("cluster-internal"),
    )
    .unwrap();

    assert_eq!(resolved["listener_class"], "external-stable");
}

#[test]
fn a_set_naming_the_added_value_agrees_with_it() {
    let runs = run(
        &[("listener_class", "external-stable")],
        &[],
        "[listener_class]",
        &[("listener_class", "external-stable")],
        false,
    );

    assert_eq!(runs[0]["listener_class"], "external-stable");
}

#[test]
fn a_set_naming_another_value_of_an_added_dimension_is_refused() {
    let mut config = config();

    let error = command_line_pins(
        &mut config,
        &pairs(&[("listener_class", "cluster-internal")]),
        &pairs(&[("listener_class", "external-stable")]),
        &[],
        None,
    )
    .unwrap_err();

    assert!(error.to_string().contains("different values"), "{error:#}");
}

#[test]
fn an_added_image_version_has_no_custom_image() {
    let runs = run(
        &[("zookeeper_version", "3.9.7")],
        &[],
        "[zookeeper_version]",
        &[],
        false,
    );

    assert_eq!(custom_image(&runs[0]["zookeeper_version"]), None);
}

#[test]
fn an_added_image_version_takes_the_image() {
    let image = "oci.example.com/zookeeper:pr-123";
    let runs = run(
        &[("zookeeper_version", "3.9.7")],
        &[("zookeeper_version", image)],
        "[zookeeper_version]",
        &[],
        false,
    );

    assert_eq!(version(&runs[0]["zookeeper_version"]), "3.9.7");
    assert_eq!(custom_image(&runs[0]["zookeeper_version"]), Some(image));
}

#[rstest]
#[case::the_default(&[], "3.9.4")]
#[case::a_set(&[("zookeeper_version", "3.9.5")], "3.9.5")]
fn an_image_replaces_whatever_the_selected_version_declares(
    #[case] sets: &[(&str, &str)],
    #[case] expected_version: &str,
) {
    let image = "oci.example.com/zookeeper:pr-123";
    let runs = run(
        &[],
        &[("zookeeper_version", image)],
        "[zookeeper_version]",
        sets,
        false,
    );

    assert_eq!(version(&runs[0]["zookeeper_version"]), expected_version);
    assert_eq!(custom_image(&runs[0]["zookeeper_version"]), Some(image));
}

#[rstest]
#[case::an_undeclared_dimension(&[("nope", "1")], &[], "not a dimension declared")]
#[case::a_declared_value(&[("listener_class", "cluster-internal")], &[], "--set listener_class=cluster-internal")]
#[case::a_declared_image_version(&[("zookeeper_version", "3.9.5")], &[], "already declared")]
#[case::a_bool_dimension(&[("use_server_tls", "maybe")], &[], "bool dimension")]
#[case::a_selector(&[("listener_class", "last")], &[], "selector")]
#[case::an_empty_value(&[("listener_class", "")], &[], "non-empty")]
#[case::whitespace(&[("listener_class", "a b")], &[], "whitespace")]
#[case::two_values(&[("listener_class", "a,b")], &[], "one value per --add")]
#[case::a_packed_image(&[("zookeeper_version", "3.9.7,oci.example.com/zk:1")], &[], "--image")]
#[case::one_dimension_twice(&[("listener_class", "a"), ("listener_class", "b")], &[], "twice")]
#[case::an_image_on_a_plain_dimension(&[], &[("listener_class", "oci.example.com/x:1")], "not a `type: image` dimension")]
#[case::an_image_on_an_undeclared_dimension(&[], &[("nope", "oci.example.com/x:1")], "--image names 'nope'")]
#[case::an_empty_image(&[], &[("zookeeper_version", "")], "not an image reference")]
#[case::two_images(&[], &[("zookeeper_version", "a:1"), ("zookeeper_version", "b:1")], "twice")]
fn malformed_flags_are_refused_before_the_run(
    #[case] adds: &[(&str, &str)],
    #[case] images: &[(&str, &str)],
    #[case] expected: &str,
) {
    let mut config = config();

    let error = config
        .add_command_line_values(&pairs(adds), &pairs(images))
        .unwrap_err();

    assert!(error.to_string().contains(expected), "{error:#}");
}

fn zookeeper_case(name: &str) -> Vec<jig_core::config::TestCase> {
    discover_test_cases(Path::new("../../tests/zookeeper"))
        .expect("the fixture must be valid")
        .into_iter()
        .filter(|case| case.name == name)
        .collect()
}

fn zookeeper_with_image() -> Config {
    let mut config = Config::from_file(Path::new("../../tests/zookeeper/jig.yaml"))
        .expect("the fixture must be valid");
    config
        .add_command_line_values(
            &[],
            &pairs(&[("zookeeper_version", "oci.example.com/zk:1")]),
        )
        .expect("the image must be accepted");
    config
}

/// One image on two versions is a version the image was not built from.
#[test]
fn an_image_on_a_dimension_the_run_expands_is_refused() {
    let error = plan(
        &zookeeper_with_image(),
        &zookeeper_case("delete-rolegroup"),
        &HashMap::new(),
        None,
        true,
    )
    .unwrap_err();

    assert!(
        error.to_string().contains("Pin one with --set"),
        "{error:#}"
    );
}

#[test]
fn an_image_on_a_dimension_the_case_narrows_is_accepted() {
    let planned = plan(
        &zookeeper_with_image(),
        &zookeeper_case("znode"),
        &HashMap::new(),
        None,
        true,
    )
    .unwrap();

    assert_eq!(planned.combination_count(), 1);
}

/// Each case alone selects one version, but the run selects two.
#[test]
fn an_image_on_cases_selecting_different_versions_is_refused() {
    let mut cases = zookeeper_case("delete-rolegroup");
    cases.extend(zookeeper_case("znode"));

    let error = plan(
        &zookeeper_with_image(),
        &cases,
        &HashMap::new(),
        None,
        false,
    )
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("3.9.5 (delete-rolegroup), 3.9.6 (znode)"),
        "{error:#}"
    );
}

#[test]
fn the_flags_reproduce_only_what_a_combination_uses() {
    let config = with(
        &[("listener_class", "external-stable")],
        &[("zookeeper_version", "oci.example.com/zk:1")],
    );

    assert_eq!(
        config
            .command_line
            .flags(&pairs(&[("listener_class", "external-stable")])),
        " --add listener_class=external-stable"
    );
    assert_eq!(
        config.command_line.flags(&pairs(&[
            ("listener_class", "external-stable"),
            ("zookeeper_version", "3.9.4")
        ])),
        " --add listener_class=external-stable --image zookeeper_version=oci.example.com/zk:1"
    );
}

#[test]
fn the_annotations_say_which_values_the_command_line_supplied() {
    let config = with(
        &[("zookeeper_version", "3.9.7")],
        &[("zookeeper_version", "oci.example.com/zk:1")],
    );
    let runs = run(
        &[("zookeeper_version", "3.9.7")],
        &[("zookeeper_version", "oci.example.com/zk:1")],
        "[zookeeper_version, use_server_tls]",
        &[],
        false,
    );

    let stamp = Stamp::new("smoke", "a1b2c3d4", "jig-smoke-1", &runs[0])
        .with_command_line(&config.command_line);
    let annotations: HashMap<String, String> = stamp.annotations(None).into_iter().collect();

    assert_eq!(
        annotations["jig.stackable.tech/dimensions"],
        "use_server_tls=false, zookeeper_version=3.9.7 (--add, --image oci.example.com/zk:1)"
    );
    assert_eq!(
        annotations["jig.stackable.tech/reproduce"],
        "--set use_server_tls=false,zookeeper_version=3.9.7 --add zookeeper_version=3.9.7 \
         --image zookeeper_version=oci.example.com/zk:1"
    );
}

#[test]
fn the_json_report_says_which_values_the_command_line_supplied() {
    let config = with(&[("listener_class", "external-stable")], &[]);
    let mut report =
        RunReport::new("smoke", Path::new("tests"), false).with_command_line(&config.command_line);
    report.plan(0, pairs(&[("listener_class", "external-stable")]));
    report.finish(0, true, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(&[report], true)).unwrap();
    let combination = &json["cases"][0]["combinations"][0];

    assert_eq!(combination["added"]["listener_class"], "external-stable");
    assert!(combination.get("images").is_none());
    assert_eq!(
        combination["reproduce"],
        "jig run --case smoke --set listener_class=external-stable --add \
         listener_class=external-stable"
    );
}

#[test]
fn a_run_without_the_flags_reports_nothing_extra() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    report.plan(0, pairs(&[("listener_class", "cluster-internal")]));
    report.finish(0, true, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(&[report], true)).unwrap();
    let combination = &json["cases"][0]["combinations"][0];

    assert!(combination.get("added").is_none());
    assert_eq!(
        combination["reproduce"],
        "jig run --case smoke --set listener_class=cluster-internal"
    );
}
