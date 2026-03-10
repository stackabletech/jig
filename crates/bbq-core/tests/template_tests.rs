use bbq_core::template::TemplateRenderer;
use std::collections::HashMap;

#[test]
fn interpolate_bool_dimension() {
    let mut dims = HashMap::new();
    dims.insert("use_tls".to_string(), serde_yaml::Value::Bool(true));
    let renderer = TemplateRenderer::new("ns", &HashMap::new(), &dims).unwrap();
    let result = renderer.render_string("{% if dimensions.use_tls %}yes{% endif %}").unwrap();
    assert_eq!(result, "yes");
}

#[test]
fn interpolate_false_bool_dimension() {
    let mut dims = HashMap::new();
    dims.insert("use_tls".to_string(), serde_yaml::Value::Bool(false));
    let renderer = TemplateRenderer::new("ns", &HashMap::new(), &dims).unwrap();
    let result = renderer.render_string("{% if dimensions.use_tls %}yes{% else %}no{% endif %}").unwrap();
    assert_eq!(result, "no");
}

#[test]
fn interpolate_string_dimension() {
    let mut dims = HashMap::new();
    dims.insert("zk_version".to_string(), serde_yaml::Value::String("3.9.4".into()));
    let renderer = TemplateRenderer::new("ns", &HashMap::new(), &dims).unwrap();
    let result = renderer.render_string("v: {{ dimensions.zk_version }}").unwrap();
    assert_eq!(result, "v: 3.9.4");
}

#[test]
fn interpolate_consts() {
    let mut consts = HashMap::new();
    consts.insert("zk_version".to_string(), "3.9.4".to_string());
    let renderer = TemplateRenderer::new("test-ns", &consts, &HashMap::new()).unwrap();
    let result = renderer.render_string("version: {{ consts.zk_version }}").unwrap();
    assert_eq!(result, "version: 3.9.4");
}

#[test]
fn interpolate_namespace() {
    let renderer = TemplateRenderer::new("bbq-smoke-abc", &HashMap::new(), &HashMap::new()).unwrap();
    let result = renderer.render_string("ns: {{ namespace }}").unwrap();
    assert_eq!(result, "ns: bbq-smoke-abc");
}

#[test]
fn passthrough_without_templates() {
    let renderer = TemplateRenderer::new("ns", &HashMap::new(), &HashMap::new()).unwrap();
    let input = "apiVersion: v1\nkind: Pod";
    let result = renderer.render_string(input).unwrap();
    assert_eq!(result, input);
}

#[test]
fn error_on_undefined_variable() {
    let renderer = TemplateRenderer::new("ns", &HashMap::new(), &HashMap::new()).unwrap();
    let result = renderer.render_string("{{ consts.nonexistent }}");
    assert!(result.is_err());
}

#[test]
fn interpolate_env_var() {
    // SAFETY: No other tests read/write BBQ_TEST_VAR concurrently
    unsafe { std::env::set_var("BBQ_TEST_VAR", "hello") };
    let renderer = TemplateRenderer::new("ns", &HashMap::new(), &HashMap::new()).unwrap();
    let result = renderer.render_string("val: {{ env.BBQ_TEST_VAR }}").unwrap();
    assert_eq!(result, "val: hello");
    unsafe { std::env::remove_var("BBQ_TEST_VAR") };
}

#[test]
fn conditional_on_missing_env_var() {
    unsafe { std::env::remove_var("BBQ_TEST_MISSING") };
    let renderer = TemplateRenderer::new("ns", &HashMap::new(), &HashMap::new()).unwrap();
    let result = renderer
        .render_string("{% if env.BBQ_TEST_MISSING %}yes{% endif %}")
        .unwrap();
    assert_eq!(result, "");
}

#[test]
fn conditional_on_present_env_var() {
    // SAFETY: No other tests read/write BBQ_TEST_COND concurrently
    unsafe { std::env::set_var("BBQ_TEST_COND", "1") };
    let renderer = TemplateRenderer::new("ns", &HashMap::new(), &HashMap::new()).unwrap();
    let result = renderer
        .render_string("{% if env.BBQ_TEST_COND %}yes{% endif %}")
        .unwrap();
    assert_eq!(result, "yes");
    unsafe { std::env::remove_var("BBQ_TEST_COND") };
}
