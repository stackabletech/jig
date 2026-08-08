use bbq_core::config::{
    apply_preset_default, expand_matrix, expand_matrix_with_pins, resolve_dimensions,
    resolve_overrides, Config,
};
use std::collections::HashMap;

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
    serde_yaml::from_str(yaml).unwrap()
}

fn scenario_dims() -> Vec<String> {
    vec![
        "zookeeper_version".to_string(),
        "use_server_tls".to_string(),
        "openshift".to_string(),
    ]
}

#[test]
fn preset_default_pins_every_unset_dimension() {
    // beku's unnamed patch: `- expr: last` with no name pins all dimensions at once. Used by the
    // smoke-latest and openshift suites in all seven operator repos.
    let config = parity_config();
    let pins = apply_preset_default(
        &config.dimensions,
        &scenario_dims(),
        &HashMap::new(),
        Some("last"),
    )
    .unwrap();

    assert_eq!(pins["zookeeper_version"], "3.9.5");
    assert_eq!(pins["use_server_tls"], "false");
    assert_eq!(pins["openshift"], "false");
}

#[test]
fn explicit_set_overrides_the_preset_default() {
    // The openshift suite is exactly this: pin everything to last, then force openshift=true.
    let config = parity_config();
    let explicit = HashMap::from([("openshift".to_string(), "true".to_string())]);

    let pins = apply_preset_default(
        &config.dimensions,
        &scenario_dims(),
        &explicit,
        Some("last"),
    )
    .unwrap();

    assert_eq!(pins["openshift"], "true", "explicit set must win over default");
    assert_eq!(pins["zookeeper_version"], "3.9.5");
}

#[test]
fn preset_default_collapses_the_matrix_to_one_combination() {
    let config = parity_config();
    let pins = apply_preset_default(
        &config.dimensions,
        &scenario_dims(),
        &HashMap::new(),
        Some("last"),
    )
    .unwrap();

    let combos = expand_matrix_with_pins(&config.dimensions, &scenario_dims(), &pins).unwrap();
    assert_eq!(combos.len(), 1, "every dimension pinned means one combination");
}

#[test]
fn without_a_default_unset_dimensions_still_expand() {
    let config = parity_config();
    let explicit = HashMap::from([("openshift".to_string(), "false".to_string())]);

    let pins = apply_preset_default(&config.dimensions, &scenario_dims(), &explicit, None).unwrap();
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
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    let scenario_dims = vec!["use_server_tls".to_string(), "zookeeper_version".to_string()];
    let overrides = HashMap::new();

    let resolved = resolve_dimensions(&config.dimensions, &scenario_dims, &overrides).unwrap();
    assert_eq!(resolved["use_server_tls"], serde_yaml::Value::Bool(false));
    assert_eq!(resolved["zookeeper_version"], serde_yaml::Value::String("3.9.4".into()));
}

#[test]
fn resolve_dimensions_with_overrides() {
    let yaml = r#"
consts: {}
dimensions:
  use_server_tls:
    type: bool
"#;
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    let scenario_dims = vec!["use_server_tls".to_string()];
    let mut overrides = HashMap::new();
    overrides.insert("use_server_tls".to_string(), "true".to_string());

    let resolved = resolve_dimensions(&config.dimensions, &scenario_dims, &overrides).unwrap();
    assert_eq!(resolved["use_server_tls"], serde_yaml::Value::Bool(true));
}

#[test]
fn resolve_dimensions_errors_on_unknown_dimension() {
    let config: Config = serde_yaml::from_str("consts: {}").unwrap();
    let scenario_dims = vec!["nonexistent".to_string()];
    let overrides = HashMap::new();

    let result = resolve_dimensions(&config.dimensions, &scenario_dims, &overrides);
    assert!(result.is_err());
}

#[test]
fn expand_matrix_two_bool_dimensions() {
    let yaml = r#"
consts: {}
dimensions:
  use_tls:
    type: bool
  openshift:
    type: bool
"#;
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    let scenario_dims = vec!["use_tls".to_string(), "openshift".to_string()];

    let combos = expand_matrix(&config.dimensions, &scenario_dims).unwrap();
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
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    let scenario_dims = vec!["version".to_string(), "use_tls".to_string()];

    let combos = expand_matrix(&config.dimensions, &scenario_dims).unwrap();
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
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    let mut raw_overrides = HashMap::new();
    raw_overrides.insert("zookeeper_version".to_string(), "last".to_string());

    let resolved = resolve_overrides(&config.dimensions, &raw_overrides).unwrap();
    assert_eq!(resolved["zookeeper_version"], "3.9.4");
}

#[test]
fn resolve_overrides_last_bool_picks_false() {
    let yaml = r#"
consts: {}
dimensions:
  use_tls:
    type: bool
"#;
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    let mut raw_overrides = HashMap::new();
    raw_overrides.insert("use_tls".to_string(), "last".to_string());

    let resolved = resolve_overrides(&config.dimensions, &raw_overrides).unwrap();
    assert_eq!(resolved["use_tls"], "false");
}

#[test]
fn resolve_overrides_passthrough_non_last() {
    let yaml = r#"
consts: {}
dimensions:
  use_tls:
    type: bool
"#;
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    let mut raw_overrides = HashMap::new();
    raw_overrides.insert("use_tls".to_string(), "true".to_string());

    let resolved = resolve_overrides(&config.dimensions, &raw_overrides).unwrap();
    assert_eq!(resolved["use_tls"], "true");
}

#[test]
fn expand_matrix_with_pins_reduces_matrix() {
    let yaml = r#"
consts: {}
dimensions:
  use_tls:
    type: bool
  openshift:
    type: bool
"#;
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    let scenario_dims = vec!["use_tls".to_string(), "openshift".to_string()];
    let mut pins = HashMap::new();
    pins.insert("use_tls".to_string(), "true".to_string());

    let combos = expand_matrix_with_pins(&config.dimensions, &scenario_dims, &pins).unwrap();
    // use_tls pinned to true, openshift expands: 1 x 2 = 2
    assert_eq!(combos.len(), 2);
    for combo in &combos {
        assert_eq!(combo["use_tls"], serde_yaml::Value::Bool(true));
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
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    let scenario_dims = vec!["zk_version".to_string()];
    let mut pins = HashMap::new();
    pins.insert("zk_version".to_string(), "9.9.9".to_string());

    let result = expand_matrix_with_pins(&config.dimensions, &scenario_dims, &pins);
    assert!(result.is_err());
}

#[test]
fn expand_matrix_with_no_pins_is_full_matrix() {
    let yaml = r#"
consts: {}
dimensions:
  use_tls:
    type: bool
  openshift:
    type: bool
"#;
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    let scenario_dims = vec!["use_tls".to_string(), "openshift".to_string()];
    let pins = HashMap::new();

    let combos = expand_matrix_with_pins(&config.dimensions, &scenario_dims, &pins).unwrap();
    assert_eq!(combos.len(), 4); // 2 x 2
}
