use std::collections::HashMap;

use jig_core::config::{
    Config, apply_preset_others, expand_matrix_with_pins, resolve_dimensions, resolve_overrides,
};
use rstest::rstest;

/// Mirrors the shape every operator repo's `test-definition.yaml` uses.
fn parity_config() -> Config {
    let yaml = r#"
consts: {}
dimensions:
  zookeeper_version:
    values: ["3.9.4", "3.9.5"]
    default: "3.9.4"
  use_server_tls:
    type: bool
  openshift:
    type: bool
"#;
    yaml_serde::from_str(yaml).expect("the fixture must be valid")
}

fn scenario_dims() -> Vec<jig_core::config::ScenarioDimension> {
    vec![
        "zookeeper_version".into(),
        "use_server_tls".into(),
        "openshift".into(),
    ]
}

fn image_config() -> Config {
    let yaml = r#"
consts: {}
dimensions:
  zookeeper_version:
    type: image
    values:
      - "3.9.4"
      - version: "3.9.5"
        custom_image: "oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev"
    default: "3.9.4"
"#;
    yaml_serde::from_str(yaml).expect("the fixture must be valid")
}

fn version_of(value: &yaml_serde::Value) -> &str {
    value
        .get("version")
        .and_then(|v| v.as_str())
        .expect("the fixture must be valid")
}

// A case says which slice of a dimension it wants, rather than the config declaring a second
// dimension per policy. Upstream needs `zookeeper` and `zookeeper-latest` because beku cannot express
// this, which puts the newest version in two places that have to be bumped together.

#[test]
fn a_bare_dimension_name_carries_no_selector() {
    let scenario: jig_core::config::Scenario =
        yaml_serde::from_str("dimensions: [zookeeper_version]\ntasks: []").unwrap();
    assert_eq!(scenario.dimensions.len(), 1);
    assert_eq!(scenario.dimensions[0].name, "zookeeper_version");
    assert_eq!(scenario.dimensions[0].selector, None);
}

#[test]
fn a_dimension_can_be_pinned_by_the_case_that_uses_it() {
    let scenario: jig_core::config::Scenario =
        yaml_serde::from_str("dimensions: [{zookeeper_version: last}, openshift]\ntasks: []")
            .unwrap();
    assert_eq!(scenario.dimensions[0].name, "zookeeper_version");
    assert_eq!(scenario.dimensions[0].selector.as_deref(), Some("last"));
    assert_eq!(scenario.dimensions[1].name, "openshift");
    assert_eq!(scenario.dimensions[1].selector, None);
}

#[test]
fn a_case_pinned_to_last_gets_one_combination() {
    let config = parity_config();
    let dims = vec![jig_core::config::ScenarioDimension {
        name: "zookeeper_version".to_string(),
        selector: Some("last".to_string()),
    }];
    let combos = expand_matrix_with_pins(&config.dimensions, &dims, &HashMap::new()).unwrap();

    assert_eq!(combos.len(), 1, "expected the newest version only");
    assert_eq!(
        combos[0].get("zookeeper_version").unwrap().as_str(),
        Some("3.9.5")
    );
}

#[test]
fn a_case_pinning_a_bool_to_last_gets_true() {
    let config = parity_config();
    let dims = vec![jig_core::config::ScenarioDimension {
        name: "use_server_tls".to_string(),
        selector: Some("last".to_string()),
    }];
    let combos = expand_matrix_with_pins(&config.dimensions, &dims, &HashMap::new()).unwrap();

    assert_eq!(combos.len(), 1);
    assert_eq!(
        combos[0].get("use_server_tls").unwrap(),
        &yaml_serde::Value::Bool(true)
    );
}

#[test]
fn the_same_dimension_unpinned_still_gets_every_value() {
    // The control: without this, the test above would pass on a dimension that had one value.
    let config = parity_config();
    let dims = vec!["zookeeper_version".into()];
    let combos = expand_matrix_with_pins(&config.dimensions, &dims, &HashMap::new()).unwrap();

    assert_eq!(combos.len(), 2);
}

#[test]
fn an_explicit_pin_beats_the_case_selector() {
    // The person running it is being more specific than the case was. A case asking for "one
    // version, the newest" is still satisfied by a run that pins an older one.
    let config = parity_config();
    let dims = vec![jig_core::config::ScenarioDimension {
        name: "zookeeper_version".to_string(),
        selector: Some("last".to_string()),
    }];
    let pins = HashMap::from([("zookeeper_version".to_string(), "3.9.4".to_string())]);
    let combos = expand_matrix_with_pins(&config.dimensions, &dims, &pins).unwrap();

    assert_eq!(combos.len(), 1);
    assert_eq!(
        combos[0].get("zookeeper_version").unwrap().as_str(),
        Some("3.9.4")
    );
}

#[test]
fn an_unknown_selector_is_rejected_rather_than_ignored() {
    // Same reasoning as the `$jig/` directive guard: a near-miss that silently takes every value
    // would make a case quietly test more than it says, and nothing would report it.
    let config = parity_config();
    let dims = vec![jig_core::config::ScenarioDimension {
        name: "zookeeper_version".to_string(),
        selector: Some("newest".to_string()),
    }];
    let err = expand_matrix_with_pins(&config.dimensions, &dims, &HashMap::new()).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("newest") && msg.contains("last"),
        "the error should name the typo and what is supported: {msg}"
    );
}

#[test]
fn a_single_run_honours_the_case_selector_over_the_dimension_default() {
    // `jig run --case znode` with no preset: the default is 3.9.4, but the case asked for the newest.
    let config = parity_config();
    let dims = vec![jig_core::config::ScenarioDimension {
        name: "zookeeper_version".to_string(),
        selector: Some("last".to_string()),
    }];
    let resolved = resolve_dimensions(&config.dimensions, &dims, &HashMap::new()).unwrap();

    assert_eq!(
        resolved.get("zookeeper_version").unwrap().as_str(),
        Some("3.9.5")
    );
}

fn custom_image_of(value: &yaml_serde::Value) -> Option<&str> {
    value.get("custom_image").and_then(|v| v.as_str())
}

#[test]
fn image_dimension_without_a_comma_has_no_custom_image() {
    let config = image_config();
    let plain = &config.dimensions["zookeeper_version"].values[0];

    assert_eq!(version_of(plain), "3.9.4");
    assert_eq!(
        custom_image_of(plain),
        None,
        "a bare version must not invent a custom image"
    );
}

#[test]
fn image_dimension_splits_version_and_custom_image() {
    let config = image_config();
    let custom = &config.dimensions["zookeeper_version"].values[1];

    assert_eq!(version_of(custom), "3.9.5");
    assert_eq!(
        custom_image_of(custom),
        Some("oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev")
    );
}

#[test]
fn pinning_an_image_dimension_by_version_keeps_its_custom_image() {
    // --set zookeeper_version=3.9.5 must select the declared entry, custom image and all,
    // rather than silently dropping it.
    let config = image_config();
    let pins = HashMap::from([("zookeeper_version".to_string(), "3.9.5".to_string())]);
    let dims = vec!["zookeeper_version".into()];

    let resolved = resolve_dimensions(&config.dimensions, &dims, &pins).unwrap();
    let value = &resolved["zookeeper_version"];

    assert_eq!(version_of(value), "3.9.5");
    assert_eq!(
        custom_image_of(value),
        Some("oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev")
    );
}

#[test]
fn last_on_an_image_dimension_resolves_to_the_final_entry() {
    let config = image_config();
    let raw = HashMap::from([("zookeeper_version".to_string(), "last".to_string())]);

    // A pin is always just the version — there is no packed string form anywhere.
    let resolved = resolve_overrides(&config.dimensions, &raw).unwrap();
    assert_eq!(resolved["zookeeper_version"], "3.9.5");

    let dims = vec!["zookeeper_version".into()];
    let dimensions = resolve_dimensions(&config.dimensions, &dims, &resolved).unwrap();
    assert_eq!(version_of(&dimensions["zookeeper_version"]), "3.9.5");
    assert_eq!(
        custom_image_of(&dimensions["zookeeper_version"]),
        Some("oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev"),
        "resolving `last` must keep the entry's custom image"
    );
}

#[test]
fn the_packed_version_image_syntax_is_rejected_with_a_pointer_to_the_new_form() {
    // kuttl/beku packed these into one comma-separated string, which is why every product
    // manifest carried a find(",")/split(',') dance. Copying that syntax over should say so
    // rather than silently treating the whole thing as a version.
    let yaml = r#"
consts: {}
dimensions:
  zookeeper_version:
    type: image
    values: ["3.9.5,oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev"]
    default: "3.9.5"
"#;
    let err = yaml_serde::from_str::<Config>(yaml).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("custom_image"),
        "error should point at the structured form: {msg}"
    );
}

#[test]
fn unknown_keys_in_an_image_value_are_rejected() {
    let yaml = r#"
consts: {}
dimensions:
  zookeeper_version:
    type: image
    values:
      - version: "3.9.5"
        custom_imag: "typo"
    default: "3.9.5"
"#;
    let err = yaml_serde::from_str::<Config>(yaml).unwrap_err();
    assert!(
        err.to_string().contains("custom_imag"),
        "error should name the unknown key: {err}"
    );
}

#[test]
fn preset_others_pins_every_unset_dimension() {
    // beku's unnamed patch: `- expr: last` with no name pins all dimensions at once. Used by the
    // smoke-latest and openshift suites in all seven operator repos.
    let config = parity_config();
    let pins = apply_preset_others(
        &config.dimensions,
        &scenario_dims(),
        &HashMap::new(),
        Some("last"),
    )
    .unwrap();

    assert_eq!(pins["zookeeper_version"], "3.9.5");
    assert_eq!(pins["use_server_tls"], "true");
    assert_eq!(pins["openshift"], "true");
}

#[test]
fn explicit_set_overrides_preset_others() {
    // The openshift suite is exactly this: pin everything to last, then force openshift=true.
    let config = parity_config();
    let explicit = HashMap::from([("openshift".to_string(), "true".to_string())]);

    let pins = apply_preset_others(
        &config.dimensions,
        &scenario_dims(),
        &explicit,
        Some("last"),
    )
    .unwrap();

    assert_eq!(
        pins["openshift"], "true",
        "explicit set must win over default"
    );
    assert_eq!(pins["zookeeper_version"], "3.9.5");
}

#[test]
fn preset_others_collapses_the_matrix_to_one_combination() {
    let config = parity_config();
    let pins = apply_preset_others(
        &config.dimensions,
        &scenario_dims(),
        &HashMap::new(),
        Some("last"),
    )
    .unwrap();

    let combos = expand_matrix_with_pins(&config.dimensions, &scenario_dims(), &pins).unwrap();
    assert_eq!(
        combos.len(),
        1,
        "every dimension pinned means one combination"
    );
}

#[test]
fn without_a_default_unset_dimensions_still_expand() {
    let config = parity_config();
    let explicit = HashMap::from([("openshift".to_string(), "false".to_string())]);

    let pins = apply_preset_others(&config.dimensions, &scenario_dims(), &explicit, None).unwrap();
    assert_eq!(pins, explicit, "no default means no extra pins");

    let combos = expand_matrix_with_pins(&config.dimensions, &scenario_dims(), &pins).unwrap();
    // 2 versions x 2 tls values x pinned openshift
    assert_eq!(combos.len(), 4);
}

#[test]
fn resolve_dimensions_uses_defaults() {
    let yaml = r#"
consts: {}
dimensions:
  use_server_tls:
    type: bool
  zookeeper_version:
    values: ["3.9.4"]
    default: "3.9.4"
"#;
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let scenario_dims = vec!["use_server_tls".into(), "zookeeper_version".into()];
    let overrides = HashMap::new();

    let resolved = resolve_dimensions(&config.dimensions, &scenario_dims, &overrides).unwrap();
    assert_eq!(resolved["use_server_tls"], yaml_serde::Value::Bool(false));
    assert_eq!(
        resolved["zookeeper_version"],
        yaml_serde::Value::String("3.9.4".into())
    );
}

#[test]
fn resolve_dimensions_with_overrides() {
    let yaml = r"
consts: {}
dimensions:
  use_server_tls:
    type: bool
";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let scenario_dims = vec!["use_server_tls".into()];
    let mut overrides = HashMap::new();
    overrides.insert("use_server_tls".to_string(), "true".to_string());

    let resolved = resolve_dimensions(&config.dimensions, &scenario_dims, &overrides).unwrap();
    assert_eq!(resolved["use_server_tls"], yaml_serde::Value::Bool(true));
}

#[test]
fn resolve_dimensions_errors_on_unknown_dimension() {
    let config: Config = yaml_serde::from_str("consts: {}").unwrap();
    let scenario_dims = vec!["nonexistent".into()];
    let overrides = HashMap::new();

    let result = resolve_dimensions(&config.dimensions, &scenario_dims, &overrides);
    assert!(result.is_err());
}

#[test]
fn expand_matrix_two_bool_dimensions() {
    let yaml = r"
consts: {}
dimensions:
  use_tls:
    type: bool
  openshift:
    type: bool
";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let scenario_dims = vec!["use_tls".into(), "openshift".into()];

    let combos =
        expand_matrix_with_pins(&config.dimensions, &scenario_dims, &HashMap::new()).unwrap();
    assert_eq!(combos.len(), 4); // 2 x 2
}

#[test]
fn expand_matrix_mixed_dimensions() {
    let yaml = r#"
consts: {}
dimensions:
  version:
    values: ["3.9.3", "3.9.4"]
    default: "3.9.4"
  use_tls:
    type: bool
"#;
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let scenario_dims = vec!["version".into(), "use_tls".into()];

    let combos =
        expand_matrix_with_pins(&config.dimensions, &scenario_dims, &HashMap::new()).unwrap();
    assert_eq!(combos.len(), 4); // 2 x 2
}

#[test]
fn resolve_overrides_last_picks_last_value() {
    let yaml = r#"
consts: {}
dimensions:
  zookeeper_version:
    values: ["3.9.3", "3.9.4"]
    default: "3.9.3"
"#;
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let mut raw_overrides = HashMap::new();
    raw_overrides.insert("zookeeper_version".to_string(), "last".to_string());

    let resolved = resolve_overrides(&config.dimensions, &raw_overrides).unwrap();
    assert_eq!(resolved["zookeeper_version"], "3.9.4");
}

#[test]
fn resolve_overrides_last_bool_picks_true() {
    let yaml = r"
consts: {}
dimensions:
  use_tls:
    type: bool
";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let mut raw_overrides = HashMap::new();
    raw_overrides.insert("use_tls".to_string(), "last".to_string());

    let resolved = resolve_overrides(&config.dimensions, &raw_overrides).unwrap();
    assert_eq!(resolved["use_tls"], "true");
}

#[test]
fn resolve_overrides_passthrough_non_last() {
    let yaml = r"
consts: {}
dimensions:
  use_tls:
    type: bool
";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let mut raw_overrides = HashMap::new();
    raw_overrides.insert("use_tls".to_string(), "true".to_string());

    let resolved = resolve_overrides(&config.dimensions, &raw_overrides).unwrap();
    assert_eq!(resolved["use_tls"], "true");
}

#[test]
fn expand_matrix_with_pins_reduces_matrix() {
    let yaml = r"
consts: {}
dimensions:
  use_tls:
    type: bool
  openshift:
    type: bool
";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let scenario_dims = vec!["use_tls".into(), "openshift".into()];
    let mut pins = HashMap::new();
    pins.insert("use_tls".to_string(), "true".to_string());

    let combos = expand_matrix_with_pins(&config.dimensions, &scenario_dims, &pins).unwrap();
    // use_tls pinned to true, openshift expands: 1 x 2 = 2
    assert_eq!(combos.len(), 2);
    for combo in &combos {
        assert_eq!(combo["use_tls"], yaml_serde::Value::Bool(true));
    }
}

#[test]
fn expand_matrix_with_pins_validates_value() {
    let yaml = r#"
consts: {}
dimensions:
  zk_version:
    values: ["3.9.3", "3.9.4"]
    default: "3.9.4"
"#;
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let scenario_dims = vec!["zk_version".into()];
    let mut pins = HashMap::new();
    pins.insert("zk_version".to_string(), "9.9.9".to_string());

    let result = expand_matrix_with_pins(&config.dimensions, &scenario_dims, &pins);
    assert!(result.is_err());
}

#[test]
fn expand_matrix_with_no_pins_is_full_matrix() {
    let yaml = r"
consts: {}
dimensions:
  use_tls:
    type: bool
  openshift:
    type: bool
";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let scenario_dims = vec!["use_tls".into(), "openshift".into()];
    let pins = HashMap::new();

    let combos = expand_matrix_with_pins(&config.dimensions, &scenario_dims, &pins).unwrap();
    assert_eq!(combos.len(), 4); // 2 x 2
}

/// `type: bool` is sugar for two values and a default, so a declared `default:` is the whole
/// reason a suite writes "assume OpenShift unless told otherwise".
#[rstest]
#[case::declared_true("openshift:\n    type: bool\n    default: true", true)]
#[case::declared_false("openshift:\n    type: bool\n    default: false", false)]
#[case::undeclared("openshift:\n    type: bool", false)]
fn a_bool_dimension_uses_its_declared_default(#[case] dimension: &str, #[case] expected: bool) {
    let config: Config =
        yaml_serde::from_str(&format!("consts: {{}}\ndimensions:\n  {dimension}\n"))
            .expect("the fixture must be valid");

    let resolved = resolve_dimensions(&config.dimensions, &["openshift".into()], &HashMap::new())
        .expect("the fixture must resolve");

    assert_eq!(
        resolved.get("openshift"),
        Some(&yaml_serde::Value::Bool(expected))
    );
}

/// `values:` beside `type: bool` can only contradict it, and silently voiding one of the two is
/// how a suite ends up running the branch it did not ask for.
#[test]
fn a_bool_dimension_rejects_declared_values() {
    let error = yaml_serde::from_str::<Config>(
        "consts: {}\ndimensions:\n  openshift:\n    type: bool\n    values: [\"yes\", \"no\"]\n",
    )
    .expect_err("values beside type: bool must be rejected");

    assert!(
        error.to_string().contains("cannot be set"),
        "the error must say which key is refused: {error}"
    );
}

/// A default outside `values:` is the one combination a plain run tests and `--all` never covers.
#[rstest]
#[case::plain("zk:\n    values: [\"3.9.4\"]\n    default: \"9.9.9\"")]
#[case::image("zk:\n    type: image\n    values: [\"3.9.4\"]\n    default: \"9.9.9\"")]
fn a_default_outside_the_declared_values_is_rejected(#[case] dimension: &str) {
    let error =
        yaml_serde::from_str::<Config>(&format!("consts: {{}}\ndimensions:\n  {dimension}\n"))
            .expect_err("a default that is not a declared value must be rejected");

    assert!(
        error.to_string().contains("declared values"),
        "the error must name the declared values: {error}"
    );
}

/// A value YAML has already reshaped is not the value that was written down: `3.10` unquoted is
/// the number 3.1, so the dimension tests a version nobody declared.
#[rstest]
#[case::number("values: [3.9, 3.10]\n    default: 3.9")]
#[case::null("values: [\"a\", ~]\n    default: \"a\"")]
#[case::nested_list("values: [[\"a\"]]\n    default: [\"a\"]")]
fn a_dimension_value_yaml_would_reshape_is_rejected(#[case] body: &str) {
    let error =
        yaml_serde::from_str::<Config>(&format!("consts: {{}}\ndimensions:\n  zk:\n    {body}\n"))
            .expect_err("a value that is not a string or a bool must be rejected");

    assert!(
        error.to_string().contains("must be strings or true/false"),
        "the error must say what a value may be: {error}"
    );
}

/// A mapping-valued dimension is an image dimension. Accepting it untyped meant `--set` matched it
/// by `version` while the label renderer had no version to print.
#[test]
fn a_mapping_valued_dimension_is_directed_to_type_image() {
    let error = yaml_serde::from_str::<Config>(
        "consts: {}\ndimensions:\n  zk:\n    values:\n      - version: \"3.9.4\"\n    default:\n      version: \"3.9.4\"\n",
    )
    .expect_err("mapping values must be rejected without type: image");

    assert!(
        error.to_string().contains("type: image"),
        "the error must point at the type that means this: {error}"
    );
}

/// The failure this closes: `--set zookeper_version=3.9.3` against a suite declaring
/// `zookeeper_version` selected nothing, ran the default, and exited 0. Every stale paste of a
/// renamed dimension did the same.
#[test]
fn an_override_naming_no_dimension_is_rejected() {
    let config = parity_config();
    let mut overrides = HashMap::new();
    overrides.insert("zookeper_version".to_string(), "3.9.5".to_string());

    let error = resolve_overrides(&config.dimensions, &overrides)
        .expect_err("an override naming no dimension must be rejected");

    let message = error.to_string();
    assert!(
        message.contains("zookeper_version") && message.contains("zookeeper_version"),
        "the error must show the typo beside the dimensions that exist: {message}"
    );
}

/// The same rejection on both run paths. `--set x=9.9.9` was an error when the run expanded a
/// matrix and accepted when it did not, so one flag meant two things.
#[rstest]
#[case::single_case(false)]
#[case::matrix(true)]
fn an_undeclared_value_is_rejected_on_both_run_paths(#[case] matrix: bool) {
    let config = parity_config();
    let mut overrides = HashMap::new();
    overrides.insert("zookeeper_version".to_string(), "9.9.9".to_string());

    let error = if matrix {
        expand_matrix_with_pins(&config.dimensions, &scenario_dims(), &overrides)
            .expect_err("an undeclared value must be rejected on the matrix path")
    } else {
        resolve_dimensions(&config.dimensions, &scenario_dims(), &overrides)
            .expect_err("an undeclared value must be rejected on the single-case path")
    };

    let message = error.to_string();
    assert!(
        message.contains("9.9.9") && message.contains("zookeeper_version"),
        "the error must name the value and its dimension: {message}"
    );
}

/// The declared versions are listed as they are typed after `--set`, not as a Rust list.
#[test]
fn an_undeclared_image_version_lists_the_declared_ones() {
    let config = image_config();
    let pins = HashMap::from([("zookeeper_version".to_string(), "3.9.9".to_string())]);

    let error = resolve_overrides(&config.dimensions, &pins).unwrap_err();

    assert_eq!(
        error.to_string(),
        "dimension 'zookeeper_version' has no value with version '3.9.9', declared: 3.9.4, 3.9.5"
    );
}
