use std::collections::HashMap;

use jig_core::template::TemplateRenderer;

#[test]
fn interpolate_bool_dimension() {
    let mut dims = HashMap::new();
    dims.insert("use_tls".to_string(), yaml_serde::Value::Bool(true));
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &dims,
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer
        .render_string("{% if dimensions.use_tls %}yes{% endif %}")
        .unwrap();
    assert_eq!(result, "yes");
}

#[test]
fn interpolate_false_bool_dimension() {
    let mut dims = HashMap::new();
    dims.insert("use_tls".to_string(), yaml_serde::Value::Bool(false));
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &dims,
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer
        .render_string("{% if dimensions.use_tls %}yes{% else %}no{% endif %}")
        .unwrap();
    assert_eq!(result, "no");
}

/// The SDP `spec.image` block, written the way a product manifest should be able to write it.
/// The kuttl equivalent is six lines of `.find(",")` and `.split(',')[n]` in every manifest in
/// every operator repo.
const IMAGE_BLOCK: &str = r#"  image:
{%- if dimensions.zookeeper_version.custom_image %}
    custom: "{{ dimensions.zookeeper_version.custom_image }}"
{%- endif %}
    productVersion: "{{ dimensions.zookeeper_version.version }}""#;

fn image_dimension(config_yaml: &str) -> HashMap<String, yaml_serde::Value> {
    let config: jig_core::config::Config =
        yaml_serde::from_str(config_yaml).expect("the fixture must be valid");
    let dims = vec!["zookeeper_version".into()];
    jig_core::config::resolve_dimensions(&config.dimensions, &dims, &HashMap::new())
        .expect("the fixture must be valid")
}

#[test]
fn image_dimension_renders_product_version_only() {
    let dims = image_dimension(
        r#"
consts: {}
dimensions:
  zookeeper_version:
    type: image
    values: ["3.9.4", "3.9.5"]
    default: "3.9.4"
"#,
    );

    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &dims,
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer.render_string(IMAGE_BLOCK).unwrap();

    assert_eq!(
        result, "  image:\n    productVersion: \"3.9.4\"",
        "a bare version must not emit a custom: key"
    );
}

/// A bare `default:` names a version and picks up whatever that entry declares, so the plain run
/// and `--set zookeeper_version=3.9.4` are the same combination rather than two that differ by a
/// null `custom_image`.
#[test]
fn image_dimension_renders_custom_image() {
    let dims = image_dimension(
        r#"
consts: {}
dimensions:
  zookeeper_version:
    type: image
    values:
      - version: "3.9.4"
        custom_image: "oci.stackable.tech/sdp/zookeeper:3.9.4-stackable0.0.0-dev"
    default: "3.9.4"
"#,
    );

    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &dims,
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer.render_string(IMAGE_BLOCK).unwrap();

    assert_eq!(
        result,
        "  image:\n    custom: \"oci.stackable.tech/sdp/zookeeper:3.9.4-stackable0.0.0-dev\"\n    productVersion: \"3.9.4\""
    );
}

#[test]
fn interpolate_string_dimension() {
    let mut dims = HashMap::new();
    dims.insert(
        "zk_version".to_string(),
        yaml_serde::Value::String("3.9.4".into()),
    );
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &dims,
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer
        .render_string("v: {{ dimensions.zk_version }}")
        .unwrap();
    assert_eq!(result, "v: 3.9.4");
}

#[test]
fn interpolate_consts() {
    let mut consts = HashMap::new();
    consts.insert("zk_version".to_string(), yaml_serde::Value::from("3.9.4"));
    let renderer = TemplateRenderer::new(
        "test-ns",
        &consts,
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer
        .render_string("version: {{ consts.zk_version }}")
        .unwrap();
    assert_eq!(result, "version: 3.9.4");
}

#[test]
fn interpolate_namespace() {
    let renderer = TemplateRenderer::new(
        "jig-smoke-abc",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer.render_string("ns: {{ namespace }}").unwrap();
    assert_eq!(result, "ns: jig-smoke-abc");
}

#[test]
fn passthrough_without_templates() {
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let input = "apiVersion: v1\nkind: Pod";
    let result = renderer.render_string(input).unwrap();
    assert_eq!(result, input);
}

#[test]
fn error_on_undefined_variable() {
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer.render_string("{{ consts.nonexistent }}");
    assert!(result.is_err());
}

#[test]
fn interpolate_env_var() {
    // SAFETY: No other tests read/write JIG_TEST_VAR concurrently
    unsafe { std::env::set_var("JIG_TEST_VAR", "hello") };
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer
        .render_string("val: {{ env.JIG_TEST_VAR }}")
        .unwrap();
    assert_eq!(result, "val: hello");
    unsafe { std::env::remove_var("JIG_TEST_VAR") };
}

#[test]
fn conditional_on_missing_env_var() {
    unsafe { std::env::remove_var("JIG_TEST_MISSING") };
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer
        .render_string("{% if env.JIG_TEST_MISSING %}yes{% endif %}")
        .unwrap();
    assert_eq!(result, "");
}

#[test]
fn conditional_on_present_env_var() {
    // SAFETY: No other tests read/write JIG_TEST_COND concurrently
    unsafe { std::env::set_var("JIG_TEST_COND", "1") };
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let result = renderer
        .render_string("{% if env.JIG_TEST_COND %}yes{% endif %}")
        .unwrap();
    assert_eq!(result, "yes");
    unsafe { std::env::remove_var("JIG_TEST_COND") };
}

/// `{{ test_dir }}` is the case directory's parent, absolute, so a `run:` step reaching a helper
/// script shared with a sibling case does not depend on where jig was started.
#[test]
fn test_dir_is_the_parent_of_the_case_directory() {
    let case_dir = std::path::Path::new("tests/fixtures/simple/tests/smoke");
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        case_dir,
    );

    let path = renderer
        .render_string("{{ test_dir }}/shared.sh")
        .expect("the template must render");

    let expected = std::fs::canonicalize(case_dir.parent().unwrap()).unwrap();
    assert_eq!(path, format!("{}/shared.sh", expected.display()));
    assert!(
        path.starts_with('/'),
        "must be absolute or it inherits jig's working directory, which is the bug: {path}"
    );
}

/// A case directory that cannot be canonicalised still renders rather than failing the whole run.
/// The path is wrong, but every other part of the run reports a missing directory better than a
/// template variable can.
#[test]
fn test_dir_falls_back_when_the_case_directory_is_missing() {
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("no/such/place/case"),
    );

    assert_eq!(
        renderer.render_string("{{ test_dir }}").unwrap(),
        "no/such/place"
    );
}

/// Tera lists every field of the parent map, which for `env` is every variable name in the process.
#[test]
fn an_unset_env_var_is_named_without_listing_the_environment() {
    // SAFETY: No other tests read/write these variables concurrently
    unsafe {
        std::env::remove_var("JIG_TEST_UNSET");
        std::env::set_var("JIG_TEST_SET_ELSEWHERE", "x");
    };
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let error = renderer
        .render_string("a: b\nc: {{ env.JIG_TEST_UNSET }}\n")
        .unwrap_err();
    let message = format!("{error:#}");
    unsafe { std::env::remove_var("JIG_TEST_SET_ELSEWHERE") };

    assert!(
        message.contains(
            "environment variable `JIG_TEST_UNSET` is not set; `{{ env.JIG_TEST_UNSET | \
             default(value='...') }}` gives a fallback\n  line 2: c: {{ env.JIG_TEST_UNSET }}"
        ),
        "{message}"
    );
    assert!(!message.contains("JIG_TEST_SET_ELSEWHERE"), "{message}");
}

/// Another map's fields are the template's own names, so listing them helps and is left to Tera.
#[test]
fn an_undefined_const_still_lists_the_consts() {
    let consts = HashMap::from([("heap".to_string(), yaml_serde::Value::from("1g"))]);
    let renderer = TemplateRenderer::new(
        "ns",
        &consts,
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );
    let message = format!(
        "{:#}",
        renderer.render_string("{{ consts.hepa }}").unwrap_err()
    );
    assert!(message.contains("Available fields: heap"), "{message}");
}

/// An upgrade case picks one of two patch tasks with these conditions, so exactly one must hold.
#[rstest::rstest]
#[case::no_custom_image(yaml_serde::Value::Null, false)]
#[case::custom_image("oci.example.com/nifi:pr-1".into(), true)]
fn exactly_one_of_two_custom_image_conditions_holds(
    #[case] custom_image: yaml_serde::Value,
    #[case] with_image: bool,
) {
    let mut version = yaml_serde::Mapping::new();
    version.insert("version".into(), "2.12.0".into());
    version.insert("custom_image".into(), custom_image);
    let mut dims = HashMap::new();
    dims.insert(
        "nifi_version".to_string(),
        yaml_serde::Value::Mapping(version),
    );
    let renderer = TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &dims,
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );

    assert_eq!(
        renderer
            .evaluate_condition("dimensions.nifi_version.custom_image")
            .unwrap(),
        with_image
    );
    assert_eq!(
        renderer
            .evaluate_condition("not dimensions.nifi_version.custom_image")
            .unwrap(),
        !with_image
    );
}

/// A manifest built by looping over a map has to come out the same on every run, or `jig render`
/// and a strict list assertion see a different document each time.
#[test]
fn a_loop_over_a_map_follows_the_map_literal_and_sorts_the_context() {
    let consts: HashMap<String, yaml_serde::Value> = ["h", "c", "f", "a", "g", "d", "b", "e"]
        .into_iter()
        .map(|name| (name.to_string(), yaml_serde::Value::from(name)))
        .collect();
    let renderer = TemplateRenderer::new(
        "ns",
        &consts,
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    );

    let literal = renderer
        .render_string(
            "{%- set env = {\"h\": 1, \"c\": 2, \"f\": 3, \"a\": 4, \"g\": 5, \"d\": 6, \"b\": 7, \
             \"e\": 8} %}{% for name, _ in env %}{{ name }}{% endfor %}",
        )
        .unwrap();
    assert_eq!(literal, "hcfagdbe");

    let context = renderer
        .render_string("{% for name, _ in consts %}{{ name }}{% endfor %}")
        .unwrap();
    assert_eq!(context, "abcdefgh");
}

fn plain_renderer() -> TemplateRenderer {
    TemplateRenderer::new(
        "ns",
        &HashMap::new(),
        &HashMap::new(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("tests/fixtures/simple/tests/smoke"),
    )
}

#[test]
fn release_is_what_the_flag_names() {
    let renderer = plain_renderer().with_release(Some("26.11"));
    assert_eq!(
        renderer
            .render_string(r#"{{ release }} {{ release | default(value="dev") }}"#)
            .unwrap(),
        "26.11 26.11"
    );
}

/// An empty string would reach stackablectl as `--release ''` and fail there, far from the cause.
#[test]
fn release_without_the_flag_fails_unless_the_template_gives_a_default() {
    let renderer = plain_renderer().with_release(None);
    assert_eq!(
        renderer
            .render_string(r#"{{ release | default(value="dev") }}"#)
            .unwrap(),
        "dev"
    );
    let error = renderer.render_string("{{ release }}").unwrap_err();
    assert!(format!("{error:#}").contains("release"), "{error:#}");
}
