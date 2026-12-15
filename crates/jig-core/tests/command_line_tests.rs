//! `--add` and `--image`: dimension values the command line supplies rather than `jig.yaml`.

use std::{collections::HashMap, path::Path, time::Duration};

use jig_core::{
    config::{
        Config, DimensionDef, RunConfig, command_line_overrides, discover_test_cases,
        run_combinations, select_run,
    },
    events::Event,
    junit,
    plan::{Plan, plan},
    report::{RunReport, RunSummary, render_combinations},
    stamp::Stamp,
    style::Style,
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

fn with(adds: &[(&str, &str)], images: &[(&str, &str)]) -> RunConfig {
    RunConfig::new(&config(), &pairs(adds), &pairs(images)).expect("the flags must be accepted")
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
    let (run, overrides) =
        command_line_overrides(&config(), &pairs(sets), &pairs(adds), &pairs(images), None)
            .expect("the flags must resolve");
    run_combinations(&run, &scenario(dimensions), &overrides, None, matrix)
        .expect("the combinations must resolve")
}

#[test]
fn an_added_value_runs_alongside_the_declared_ones_in_a_matrix_run() {
    let runs = run(
        &[("listener_class", "external-stable")],
        &[],
        "[listener_class]",
        &[],
        true,
    );

    let values: Vec<_> = runs.iter().map(|run| &run["listener_class"]).collect();
    assert_eq!(
        values,
        ["external-stable", "cluster-internal", "external-unstable"]
    );
}

#[test]
fn two_values_added_to_one_dimension_both_run() {
    let runs = run(
        &[
            ("listener_class", "external-stable"),
            ("listener_class", "load-balancer"),
        ],
        &[],
        "[listener_class]",
        &[],
        true,
    );

    assert_eq!(runs.len(), 4);
}

#[rstest]
#[case::a_plain_run(false)]
#[case::a_matrix_run(true)]
fn a_set_naming_the_added_value_runs_it_alone(#[case] matrix: bool) {
    let runs = run(
        &[("listener_class", "external-stable")],
        &[],
        "[listener_class, use_server_tls]",
        &[("listener_class", "external-stable")],
        matrix,
    );

    assert!(
        runs.iter()
            .all(|run| run["listener_class"] == "external-stable")
    );
}

/// `last` is positional, and the position of a value from the command line says nothing about
/// whether it is the newest.
#[rstest]
#[case::a_set(&[("zookeeper_version", "last")], "[zookeeper_version]")]
#[case::a_case_selector(&[], "[{zookeeper_version: last}]")]
fn last_names_the_last_declared_value(#[case] sets: &[(&str, &str)], #[case] dimensions: &str) {
    let runs = run(
        &[("zookeeper_version", "3.9.7")],
        &[],
        dimensions,
        sets,
        true,
    );

    assert_eq!(runs.len(), 1);
    assert_eq!(version(&runs[0]["zookeeper_version"]), "3.9.5");
}

/// The plan of `cases` from the ZooKeeper suite with these flags.
fn zookeeper_plan(
    cases: &[&str],
    adds: &[(&str, &str)],
    sets: &[(&str, &str)],
    preset: Option<&str>,
    matrix: bool,
) -> anyhow::Result<Plan> {
    let config = Config::from_file(Path::new("../../tests/zookeeper/jig.yaml"))?;
    let (run, overrides) =
        command_line_overrides(&config, &pairs(sets), &pairs(adds), &[], preset)?;
    let preset_others = preset.and_then(|name| config.presets[name].others.clone());
    let cases: Vec<_> = cases.iter().flat_map(|name| zookeeper_case(name)).collect();
    plan(&run, &cases, &overrides, preset_others.as_deref(), matrix)
}

fn versions(planned: &Plan) -> Vec<String> {
    planned
        .cases
        .iter()
        .flat_map(|case| &case.combinations)
        .flat_map(|combination| &combination.dimensions)
        .filter(|(name, _)| name == "zookeeper_version")
        .map(|(_, version)| version.clone())
        .collect()
}

#[test]
fn a_run_selecting_the_added_value_in_one_case_is_accepted() {
    let planned = zookeeper_plan(
        &["delete-rolegroup", "znode"],
        &[("zookeeper_version", "3.9.7")],
        &[],
        None,
        true,
    )
    .unwrap();

    assert_eq!(versions(&planned), ["3.9.7", "3.9.5", "3.9.6", "3.9.6"]);
}

#[rstest]
#[case::a_plain_run(&["delete-rolegroup"], &[], None, false, "each case here resolves to one combination")]
#[case::a_case_selector(&["znode"], &[], None, true, "narrows it")]
#[case::a_set_naming_another_value(&["delete-rolegroup"], &[("zookeeper_version", "3.9.5")], None, true, "narrows it")]
#[case::a_preset_set(&["delete-rolegroup"], &[], Some("nightly"), true, "narrows it")]
#[case::a_preset_others(&["zk-smoke"], &[], Some("smoke_latest"), true, "narrows it")]
fn an_added_value_no_combination_selects_is_refused(
    #[case] cases: &[&str],
    #[case] sets: &[(&str, &str)],
    #[case] preset: Option<&str>,
    #[case] matrix: bool,
    #[case] reason: &str,
) {
    let error = zookeeper_plan(
        cases,
        &[("zookeeper_version", "3.9.7")],
        sets,
        preset,
        matrix,
    )
    .unwrap_err()
    .to_string();

    assert!(error.contains(reason), "{error}");
    assert!(
        error.contains("give --add zookeeper_version=3.9.7 --set zookeeper_version=3.9.7"),
        "{error}"
    );
}

#[test]
fn a_set_of_the_added_value_beats_the_preset() {
    let planned = zookeeper_plan(
        &["delete-rolegroup"],
        &[("zookeeper_version", "3.9.7")],
        &[("zookeeper_version", "3.9.7")],
        Some("nightly"),
        true,
    )
    .unwrap();

    assert_eq!(versions(&planned), ["3.9.7"]);
}

#[test]
fn an_added_value_on_a_dimension_no_case_uses_is_refused() {
    let mut config = Config::from_file(Path::new("../../tests/zookeeper/jig.yaml"))
        .expect("the fixture must be valid");
    config.dimensions.insert(
        "listener_class".to_string(),
        DimensionDef {
            values: vec!["cluster-internal".into()],
            default: "cluster-internal".into(),
        },
    );
    let (run, overrides) = command_line_overrides(
        &config,
        &[],
        &pairs(&[("listener_class", "external-stable")]),
        &[],
        None,
    )
    .unwrap();

    let error = plan(&run, &zookeeper_case("znode"), &overrides, None, true).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("no case here uses 'listener_class'"),
        "{error:#}"
    );
}

#[test]
fn an_added_image_version_has_no_custom_image() {
    let runs = run(
        &[("zookeeper_version", "3.9.7")],
        &[],
        "[zookeeper_version]",
        &[("zookeeper_version", "3.9.7")],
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
        &[("zookeeper_version", "3.9.7")],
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
#[case::last(&[("listener_class", "last")], &[], "last declared value")]
#[case::an_empty_value(&[("listener_class", "")], &[], "non-empty")]
#[case::whitespace(&[("listener_class", "a b")], &[], "whitespace")]
#[case::two_values(&[("listener_class", "a,b")], &[], "one value per --add")]
#[case::a_packed_image(&[("zookeeper_version", "3.9.7,oci.example.com/zk:1")], &[], "--image")]
#[case::one_value_twice(&[("listener_class", "a"), ("listener_class", "a")], &[], "given twice")]
#[case::an_image_on_a_plain_dimension(&[], &[("listener_class", "oci.example.com/x:1")], "not a `type: image` dimension")]
#[case::an_image_on_an_undeclared_dimension(&[], &[("nope", "oci.example.com/x:1")], "--image names 'nope'")]
#[case::an_empty_image(&[], &[("zookeeper_version", "")], "not an image reference")]
#[case::two_images(&[], &[("zookeeper_version", "a:1"), ("zookeeper_version", "b:1")], "twice")]
#[case::an_image_for_an_undeclared_version(&[], &[("zookeeper_version", "3.9.7=oci.example.com/zk:1")], "'3.9.7' is not a version of 'zookeeper_version'. Its versions: 3.9.4, 3.9.5")]
#[case::one_version_given_two_images(&[], &[("zookeeper_version", "3.9.4=a:1"), ("zookeeper_version", "3.9.4=b:1")], "two images")]
#[case::every_then_per_version(&[], &[("zookeeper_version", "a:1"), ("zookeeper_version", "3.9.4=b:1")], "Use one form")]
#[case::per_version_then_every(&[], &[("zookeeper_version", "3.9.4=b:1"), ("zookeeper_version", "a:1")], "Use one form")]
#[case::an_empty_per_version_image(&[], &[("zookeeper_version", "3.9.4=")], "not an image reference")]
#[case::a_third_equals_sign(&[], &[("zookeeper_version", "3.9.4=a=b")], "not an image reference")]
#[case::last_as_the_version(&[], &[("zookeeper_version", "last=oci.example.com/zk:1")], "so name the version. Its versions: 3.9.4, 3.9.5")]
fn malformed_flags_are_refused_before_the_run(
    #[case] adds: &[(&str, &str)],
    #[case] images: &[(&str, &str)],
    #[case] expected: &str,
) {
    let error = RunConfig::new(&config(), &pairs(adds), &pairs(images)).unwrap_err();

    assert!(error.to_string().contains(expected), "{error:#}");
}

#[rstest]
#[case::two_values(&[("listener_class", "cluster-internal"), ("listener_class", "external-unstable")])]
#[case::one_value_twice(&[("listener_class", "cluster-internal"), ("listener_class", "cluster-internal")])]
fn a_dimension_set_twice_is_refused(#[case] sets: &[(&str, &str)]) {
    let error = command_line_overrides(&config(), &pairs(sets), &[], &[], None).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("--set names 'listener_class' twice"),
        "{error:#}"
    );
}

#[test]
fn an_image_per_version_goes_only_on_its_version() {
    let config = with(
        &[],
        &[
            ("zookeeper_version", "3.9.4=oci.example.com/zk:a"),
            ("zookeeper_version", "3.9.5=oci.example.com/zk:b"),
        ],
    );

    let images: Vec<(&str, Option<&str>)> = config.dimensions["zookeeper_version"]
        .values
        .iter()
        .map(|value| (version(value), custom_image(value)))
        .collect();
    assert_eq!(
        images,
        [
            ("3.9.4", Some("oci.example.com/zk:a")),
            ("3.9.5", Some("oci.example.com/zk:b"))
        ]
    );
}

/// The image of a version the suite does not declare goes after the `--add` that declares it.
#[test]
fn an_added_version_takes_an_image_of_its_own() {
    let config = with(
        &[("zookeeper_version", "3.9.7")],
        &[("zookeeper_version", "3.9.7=oci.example.com/zk:c")],
    );

    let added = config.dimensions["zookeeper_version"]
        .values
        .iter()
        .find(|value| version(value) == "3.9.7")
        .unwrap();
    assert_eq!(custom_image(added), Some("oci.example.com/zk:c"));
    let declared = config.dimensions["zookeeper_version"]
        .values
        .iter()
        .find(|value| version(value) == "3.9.4")
        .unwrap();
    assert_eq!(custom_image(declared), None);
}

/// The flags reach the run's dimensions and never the loaded config, which stays what `jig.yaml`
/// says.
#[test]
fn a_selection_leaves_the_loaded_config_as_jig_yaml_says() {
    let config = config();
    let loaded = format!("{config:?}");

    let selection = select_run(
        &config,
        &[],
        &pairs(&[("zookeeper_version", "3.9.7")]),
        &pairs(&[("zookeeper_version", "oci.example.com/zk:1")]),
        None,
        false,
        false,
    )
    .unwrap();

    assert_eq!(format!("{config:?}"), loaded);
    assert_eq!(format!("{:?}", selection.config.file), loaded);
    let versions = |dimensions: &HashMap<String, DimensionDef>| -> Vec<(String, Option<String>)> {
        dimensions["zookeeper_version"]
            .values
            .iter()
            .map(|value| {
                (
                    version(value).to_string(),
                    custom_image(value).map(ToString::to_string),
                )
            })
            .collect()
    };
    assert_eq!(
        versions(&config.dimensions),
        [
            ("3.9.4".to_string(), None),
            (
                "3.9.5".to_string(),
                Some("oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev".to_string())
            ),
        ]
    );
    assert_eq!(
        versions(&selection.config.dimensions),
        [
            (
                "3.9.7".to_string(),
                Some("oci.example.com/zk:1".to_string())
            ),
            (
                "3.9.4".to_string(),
                Some("oci.example.com/zk:1".to_string())
            ),
            (
                "3.9.5".to_string(),
                Some("oci.example.com/zk:1".to_string())
            ),
        ]
    );
}

fn zookeeper_case(name: &str) -> Vec<jig_core::config::TestCase> {
    discover_test_cases(Path::new("../../tests/zookeeper"))
        .expect("the fixture must be valid")
        .into_iter()
        .filter(|case| case.name == name)
        .collect()
}

fn zookeeper_with_image() -> RunConfig {
    let config = Config::from_file(Path::new("../../tests/zookeeper/jig.yaml"))
        .expect("the fixture must be valid");
    RunConfig::new(
        &config,
        &[],
        &pairs(&[("zookeeper_version", "oci.example.com/zk:1")]),
    )
    .expect("the image must be accepted")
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
        error
            .to_string()
            .contains("Run one version with --set zookeeper_version=<version>"),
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

fn zookeeper_with_images(images: &[(&str, &str)]) -> RunConfig {
    let config = Config::from_file(Path::new("../../tests/zookeeper/jig.yaml"))
        .expect("the fixture must be valid");
    RunConfig::new(&config, &[], &pairs(images)).expect("the images must be accepted")
}

#[test]
fn an_image_for_every_version_the_run_selects_is_accepted() {
    let planned = plan(
        &zookeeper_with_images(&[
            ("zookeeper_version", "3.9.5=oci.example.com/zk:a"),
            ("zookeeper_version", "3.9.6=oci.example.com/zk:b"),
        ]),
        &zookeeper_case("delete-rolegroup"),
        &HashMap::new(),
        None,
        true,
    )
    .unwrap();

    assert!(planned.combination_count() > 1);
}

/// The version without an image would run its default image in a run that reads as a test of a
/// build.
#[test]
fn a_selected_version_without_an_image_is_refused() {
    let error = plan(
        &zookeeper_with_images(&[("zookeeper_version", "3.9.5=oci.example.com/zk:a")]),
        &zookeeper_case("delete-rolegroup"),
        &HashMap::new(),
        None,
        true,
    )
    .unwrap_err();

    assert_eq!(
        error.to_string(),
        "--image gives 'zookeeper_version' an image per version, and this run also selects a \
         version without one: 3.9.6 (delete-rolegroup). Give it --image \
         zookeeper_version=<version>=<image>, or narrow the run with --set \
         zookeeper_version=<version>"
    );
}

#[test]
fn an_image_for_a_version_the_run_does_not_select_is_refused() {
    let error = plan(
        &zookeeper_with_images(&[
            ("zookeeper_version", "3.9.5=oci.example.com/zk:a"),
            ("zookeeper_version", "3.9.6=oci.example.com/zk:b"),
        ]),
        &zookeeper_case("znode"),
        &HashMap::new(),
        None,
        true,
    )
    .unwrap_err();

    assert_eq!(
        error.to_string(),
        "--image zookeeper_version=3.9.5=oci.example.com/zk:a selects nothing, because no \
         combination of this run selects zookeeper_version=3.9.5"
    );
}

#[test]
fn the_flags_reproduce_only_the_image_of_a_combinations_version() {
    let config = with(
        &[],
        &[
            ("zookeeper_version", "3.9.4=oci.example.com/zk:a"),
            ("zookeeper_version", "3.9.5=oci.example.com/zk:b"),
        ],
    );
    let combination = pairs(&[("zookeeper_version", "3.9.5")]);

    assert_eq!(
        config.command_line.flags(&combination),
        " --image zookeeper_version=3.9.5=oci.example.com/zk:b"
    );
    assert_eq!(
        config.command_line.images_for(&combination),
        [(
            "zookeeper_version".to_string(),
            "oci.example.com/zk:b".to_string()
        )]
        .into()
    );
    assert_eq!(
        config.command_line.note("zookeeper_version", "3.9.4"),
        Some("--image oci.example.com/zk:a".to_string())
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
    assert_eq!(
        config
            .command_line
            .flags(&pairs(&[("listener_class", "cluster-internal")])),
        "",
        "a declared value runs without the --add"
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
        &[("zookeeper_version", "3.9.7")],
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
fn the_annotations_leave_a_declared_value_of_an_added_dimension_unmarked() {
    let config = with(&[("zookeeper_version", "3.9.7")], &[]);
    let runs = run(
        &[("zookeeper_version", "3.9.7")],
        &[],
        "[zookeeper_version]",
        &[("zookeeper_version", "3.9.5")],
        false,
    );

    let stamp = Stamp::new("smoke", "a1b2c3d4", "jig-smoke-1", &runs[0])
        .with_command_line(&config.command_line);
    let annotations: HashMap<String, String> = stamp.annotations(None).into_iter().collect();

    assert_eq!(
        annotations["jig.stackable.tech/dimensions"],
        "zookeeper_version=3.9.5"
    );
    assert_eq!(
        annotations["jig.stackable.tech/reproduce"],
        "--set zookeeper_version=3.9.5"
    );
}

#[test]
fn the_json_report_says_which_values_the_command_line_supplied() {
    let config = with(&[("listener_class", "external-stable")], &[]);
    let mut report =
        RunReport::new("smoke", Path::new("tests"), false).with_command_line(&config.command_line);
    report.plan(0, pairs(&[("listener_class", "external-stable")]));
    report.finish(0, true, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();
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
fn the_json_report_leaves_a_declared_value_of_an_added_dimension_out() {
    let config = with(&[("listener_class", "external-stable")], &[]);
    let mut report =
        RunReport::new("smoke", Path::new("tests"), false).with_command_line(&config.command_line);
    report.plan(0, pairs(&[("listener_class", "cluster-internal")]));
    report.finish(0, true, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();
    let combination = &json["cases"][0]["combinations"][0];

    assert!(combination.get("added").is_none());
    assert_eq!(
        combination["reproduce"],
        "jig run --case smoke --set listener_class=cluster-internal"
    );
}

#[test]
fn a_run_without_the_flags_reports_nothing_extra() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    report.plan(0, pairs(&[("listener_class", "cluster-internal")]));
    report.finish(0, true, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();
    let combination = &json["cases"][0]["combinations"][0];

    assert!(combination.get("added").is_none());
    assert_eq!(
        combination["reproduce"],
        "jig run --case smoke --set listener_class=cluster-internal"
    );
}

/// A test directory with `jig.yaml` declaring `registry` as a const, and one case per entry,
/// each case's file holding the given `consts:` mapping.
fn suite_with_case_consts(
    name: &str,
    cases: &[(&str, &str)],
) -> (Config, Vec<jig_core::config::TestCase>) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("set-const-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    for (case, consts) in cases {
        std::fs::create_dir_all(dir.join(case)).expect("the target directory must be writable");
        std::fs::write(
            dir.join(case).join(format!("{case}.yaml")),
            format!("dimensions: [listener_class]\nconsts: {consts}\ntasks: []\n"),
        )
        .expect("the case directory must be writable");
    }
    let mut config = config();
    config.consts.insert(
        "registry".to_string(),
        yaml_serde::Value::from("oci.example"),
    );
    (
        config,
        discover_test_cases(&dir).expect("the fixture must be valid"),
    )
}

fn plan_with_sets(
    config: &Config,
    cases: &[jig_core::config::TestCase],
    sets: &[(&str, &str)],
) -> anyhow::Result<(RunConfig, Plan)> {
    let (run, overrides) = command_line_overrides(config, &pairs(sets), &[], &[], None)?;
    let planned = plan(&run, cases, &overrides, None, false)?;
    Ok((run, planned))
}

/// A `--set` naming no dimension pins a const, and leaves the dimensions to the rest of the flag.
#[test]
fn a_set_naming_a_const_pins_it_and_not_a_dimension() {
    let mut config = config();
    config
        .consts
        .insert("opa_version".to_string(), yaml_serde::Value::from("1.20.2"));

    let (run, overrides) = command_line_overrides(
        &config,
        &pairs(&[
            ("opa_version", "1.16.2"),
            ("listener_class", "external-unstable"),
        ]),
        &[],
        &[],
        None,
    )
    .unwrap();

    assert_eq!(overrides.len(), 1);
    assert_eq!(overrides["listener_class"], "external-unstable");
    assert_eq!(run.command_line.consts["opa_version"], "1.16.2");
}

#[rstest]
#[case::in_jig_yaml("registry")]
#[case::in_the_case("opa_version")]
fn a_set_const_replaces_the_declared_value(#[case] name: &str) {
    let (config, cases) =
        suite_with_case_consts(name, &[("kerberos", r#"{opa_version: "1.20.2"}"#)]);
    let (run, _) = plan_with_sets(&config, &cases, &[(name, "1.16.2")]).unwrap();
    let scenario = jig_core::config::Scenario::from_file(&cases[0].scenario_file).unwrap();

    let consts = jig_core::config::merge_consts(&run, &scenario).unwrap();

    assert_eq!(consts[name], "1.16.2");
}

/// One case declaring the const is enough, so a run of several cases can pin a const only some of
/// them declare. Only that case's reproduce command carries it.
#[test]
fn a_const_one_case_declares_is_pinned_for_that_case_alone() {
    let (config, cases) = suite_with_case_consts(
        "one-case",
        &[("kerberos", r#"{opa_version: "1.20.2"}"#), ("smoke", "{}")],
    );

    let (run, _) = plan_with_sets(&config, &cases, &[("opa_version", "1.16.2")]).unwrap();

    let dimensions = pairs(&[("listener_class", "cluster-internal")]);
    let reproduce = |case: &jig_core::config::TestCase| {
        let scenario = jig_core::config::Scenario::from_file(&case.scenario_file).unwrap();
        jig_core::plan::reproduce_flags(&dimensions, &run.command_line_for(&scenario))
    };
    assert_eq!(
        reproduce(&cases[0]),
        "--set listener_class=cluster-internal,opa_version=1.16.2"
    );
    assert_eq!(
        reproduce(&cases[1]),
        "--set listener_class=cluster-internal"
    );
}

#[rstest]
#[case::declared_nowhere("opa_versio", "1.16.2", "selects nothing")]
#[case::declared_by_a_case_the_run_leaves_out("opa_version", "1.16.2", "selects nothing")]
#[case::a_table("rolegroups", "x", "not a string")]
#[case::a_bool("use_tls", "false", "not a string")]
#[case::last("opa_version_in_smoke", "last", "no last one")]
fn a_set_const_that_cannot_mean_what_it_says_is_refused(
    #[case] name: &str,
    #[case] value: &str,
    #[case] expected: &str,
) {
    let (config, cases) = suite_with_case_consts(
        &format!("refused-{name}"),
        &[
            ("kerberos", r#"{opa_version: "1.20.2"}"#),
            (
                "smoke",
                r#"{opa_version_in_smoke: "1.20.2", use_tls: true, rolegroups: [{name: a}]}"#,
            ),
        ],
    );
    let smoke: Vec<_> = cases.into_iter().filter(|c| c.name == "smoke").collect();

    let error = plan_with_sets(&config, &smoke, &[(name, value)]).unwrap_err();

    assert!(format!("{error:#}").contains(expected), "{error:#}");
}

/// The refusal names what could have been meant, and leaves out a kind the suite declares none of.
#[test]
fn a_set_naming_nothing_lists_the_declared_dimensions_and_consts() {
    let (config, cases) = suite_with_case_consts("misspelt", &[("smoke", "{opa_version: x}")]);

    let error = plan_with_sets(&config, &cases, &[("greting", "servus")]).unwrap_err();

    assert!(
        format!("{error:#}").ends_with(
            "Declared dimensions: listener_class, use_server_tls, zookeeper_version. \
             Declared consts: opa_version, registry."
        ),
        "{error:#}"
    );
}

#[test]
fn a_set_naming_nothing_in_a_suite_without_dimensions_lists_only_the_consts() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("set-const-no-dimensions");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("hello")).expect("the target directory must be writable");
    std::fs::write(dir.join("hello/hello.yaml"), "tasks: []\n")
        .expect("the case directory must be writable");
    let config: Config =
        yaml_serde::from_str("consts:\n  greeting: hallo\n").expect("the fixture must be valid");
    let cases = discover_test_cases(&dir).expect("the fixture must be valid");

    let error = plan_with_sets(&config, &cases, &[("greting", "servus")]).unwrap_err();

    let message = format!("{error:#}");
    assert!(message.ends_with("Declared consts: greeting."), "{message}");
    assert!(!message.contains("dimensions:"), "{message}");
}

/// A case with no dimensions still needs the `--set` to reproduce what ran.
#[test]
fn a_set_const_is_reproduced_without_any_dimension() {
    let mut config = RunConfig::from(config());
    config
        .command_line
        .consts
        .insert("opa_version".to_string(), "1.16.2".to_string());
    let mut report =
        RunReport::new("smoke", Path::new("tests"), false).with_command_line(&config.command_line);
    report.plan(0, Vec::new());
    report.finish(0, true, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();
    let combination = &json["cases"][0]["combinations"][0];

    assert_eq!(combination["consts"]["opa_version"], "1.16.2");
    assert_eq!(
        combination["reproduce"],
        "jig run --case smoke --set opa_version=1.16.2"
    );
}

/// The plan of `cases` from the `custom-image` fixture with `--image product_version=...`.
fn custom_image_plan(cases: &[&str]) -> anyhow::Result<Plan> {
    custom_image_matrix_plan(cases, false)
}

/// [`custom_image_plan`] with `--set product_version=1.0.0`, as a matrix run or not.
fn custom_image_matrix_plan(cases: &[&str], matrix: bool) -> anyhow::Result<Plan> {
    let dir = Path::new("tests/fixtures/custom-image");
    let config = Config::from_file(&dir.join("jig.yaml"))?;
    let (run, overrides) = command_line_overrides(
        &config,
        &pairs(&[("product_version", "1.0.0")]),
        &[],
        &pairs(&[("product_version", "oci.example.com/product:pr-1")]),
        None,
    )?;
    let cases: Vec<_> = discover_test_cases(dir)?
        .into_iter()
        .filter(|case| cases.contains(&case.name.as_str()))
        .collect();
    plan(&run, &cases, &overrides, None, matrix)
}

#[test]
fn an_image_a_case_renders_is_accepted() {
    let planned = custom_image_plan(&["uses-image", "no-dimension"]).unwrap();

    assert_eq!(planned.combination_count(), 2);
}

/// The case resolves the version, so the run would be green on the default image of that version.
#[test]
fn an_image_a_case_never_renders_is_refused() {
    let error = custom_image_plan(&["uses-image", "version-only"])
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("would not be used by case 'version-only'"),
        "{error}"
    );
    assert!(error.contains("product_version=1.0.0"), "{error}");
}

/// The case reads the image only where `gate` is true, which is the default and the first
/// combination of a matrix run, so the matrix's other combination would run the default image.
#[test]
fn an_image_one_combination_never_renders_is_refused() {
    custom_image_matrix_plan(&["gated"], false).unwrap();
    let error = custom_image_matrix_plan(&["gated"], true)
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("would not be used by case 'gated' with gate=false, product_version=1.0.0"),
        "{error}"
    );
}

#[test]
fn an_image_no_case_uses_is_refused() {
    let error = custom_image_plan(&["no-dimension"])
        .unwrap_err()
        .to_string();

    assert_eq!(
        error,
        "--image product_version=oci.example.com/product:pr-1 selects nothing, because no case \
         here uses 'product_version'"
    );
}

#[rstest]
#[case::hive("hive", "hive_version")]
#[case::kafka("kafka", "kafka_kraft_version")]
#[case::nifi("nifi", "nifi_version")]
fn an_upgrade_uses_an_image(#[case] suite: &str, #[case] dimension: &str) {
    let dir = Path::new("../../tests").join(suite);
    let config = Config::from_file(&dir.join("jig.yaml")).unwrap();
    let (run, overrides) = command_line_overrides(
        &config,
        &[],
        &[],
        &pairs(&[(dimension, "oci.example.com/product:pr-1")]),
        None,
    )
    .unwrap();
    let cases: Vec<_> = discover_test_cases(&dir)
        .unwrap()
        .into_iter()
        .filter(|case| case.name == "upgrade")
        .collect();

    plan(&run, &cases, &overrides, None, false).unwrap();
}

#[test]
fn a_custom_image_is_marked_wherever_a_combination_is_read_but_not_in_the_junit_name() {
    let config = with(&[], &[("zookeeper_version", "oci.example.com/zk:1")]);
    let mut report =
        RunReport::new("smoke", Path::new("tests"), false).with_command_line(&config.command_line);
    for index in 0..2 {
        report.plan(
            index,
            pairs(&[
                ("listener_class", "cluster-internal"),
                ("zookeeper_version", "3.9.5"),
            ]),
        );
    }
    report.observe(
        0,
        &Event::TaskStarted {
            task_id: "install".to_string(),
        },
    );
    report.observe(
        0,
        &Event::TaskFailed {
            task_id: "install".to_string(),
            error: "broken".to_string(),
        },
    );
    report.finish(0, false, Duration::from_secs(1));
    report.finish(1, true, Duration::from_secs(1));

    let label = "listener_class=cluster-internal, zookeeper_version=3.9.5 (custom image)";
    let failure = report.render(&Style::plain(), false, false);
    assert!(
        failure.contains(&format!("━━━ [1/2] FAILED ━━━ {label} ━━━")),
        "{failure}"
    );
    let summary = render_combinations(std::slice::from_ref(&report), false, Style::plain());
    assert!(summary.contains(&format!("[2/2] {label}")), "{summary}");

    let junit = junit::render("4a4abc57", &[report], true, None, None, None);
    assert!(
        junit.contains(
            "<testcase name=\"listener_class=cluster-internal, zookeeper_version=3.9.5\" \
             classname=\"smoke\""
        ),
        "a run on a custom image keeps the test case name its history is keyed on:\n{junit}"
    );
    assert!(
        junit.contains("<system-out>image  zookeeper_version  oci.example.com/zk:1</system-out>"),
        "{junit}"
    );
}

#[test]
fn the_json_report_has_the_images_the_pods_ran() {
    let mut report = RunReport::new("smoke", Path::new("tests"), false);
    report.plan(0, Vec::new());
    report.observe(
        0,
        &Event::PodImages {
            images: [(
                "oci.example.com/zk:1".to_string(),
                ["oci.example.com/zk@sha256:aaa".to_string()].into(),
            )]
            .into(),
        },
    );
    report.finish(0, true, Duration::from_secs(1));

    let json = serde_json::to_value(RunSummary::from_reports(
        "4a4abc57",
        &[report],
        true,
        None,
        None,
    ))
    .unwrap();

    assert_eq!(
        json["cases"][0]["combinations"][0]["pod_images"]["oci.example.com/zk:1"],
        serde_json::json!(["oci.example.com/zk@sha256:aaa"])
    );
}
