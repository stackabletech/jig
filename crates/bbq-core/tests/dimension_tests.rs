use bbq_core::config::{resolve_dimensions, Config};
use std::collections::HashMap;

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
