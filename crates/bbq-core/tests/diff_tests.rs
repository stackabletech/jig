use bbq_core::assertion::{match_fields, render_diff};
use serde_yaml::Value;

fn yaml(s: &str) -> Value {
    serde_yaml::from_str(s).unwrap()
}

#[test]
fn render_diff_shows_mismatched_fields() {
    let expected = yaml("status:\n  readyReplicas: 2\n  replicas: 2");
    let actual = yaml("status:\n  readyReplicas: 1\n  replicas: 2");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("StatefulSet", "my-sts", &diff);
    assert!(output.contains("StatefulSet/my-sts"));
    assert!(output.contains("-"));
    assert!(output.contains("+"));
    assert!(output.contains("readyReplicas"));
}

#[test]
fn render_diff_shows_missing_field() {
    let expected = yaml("status:\n  readyReplicas: 2");
    let actual = yaml("status:\n  replicas: 2");
    let diff = match_fields(&expected, &actual).unwrap_err();
    let output = render_diff("StatefulSet", "my-sts", &diff);
    assert!(output.contains("<missing>"));
}
