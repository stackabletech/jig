use bbq_core::template::TemplateRenderer;
use std::collections::HashMap;

#[test]
fn interpolate_consts() {
    let mut consts = HashMap::new();
    consts.insert("zk-version".to_string(), "3.9.4".to_string());
    let renderer = TemplateRenderer::new("test-ns", &consts).unwrap();
    let result = renderer.render_string("version: {{ consts['zk-version'] }}").unwrap();
    assert_eq!(result, "version: 3.9.4");
}

#[test]
fn interpolate_namespace() {
    let renderer = TemplateRenderer::new("bbq-smoke-abc", &HashMap::new()).unwrap();
    let result = renderer.render_string("ns: {{ namespace }}").unwrap();
    assert_eq!(result, "ns: bbq-smoke-abc");
}

#[test]
fn passthrough_without_templates() {
    let renderer = TemplateRenderer::new("ns", &HashMap::new()).unwrap();
    let input = "apiVersion: v1\nkind: Pod";
    let result = renderer.render_string(input).unwrap();
    assert_eq!(result, input);
}

#[test]
fn error_on_undefined_variable() {
    let renderer = TemplateRenderer::new("ns", &HashMap::new()).unwrap();
    let result = renderer.render_string("{{ consts.nonexistent }}");
    assert!(result.is_err());
}
