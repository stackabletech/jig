use jig_core::{
    assertion::{FieldDiff, match_fields, number, render_diff, summarise_diff},
    manifest::validate_matchers,
};
use rstest::rstest;
use yaml_serde::Value;

fn yaml(s: &str) -> Value {
    yaml_serde::from_str(s).expect("the fixture must be valid")
}

#[rstest]
#[case::integer("3", Some(3.0))]
#[case::float("0.5", Some(0.5))]
#[case::numeric_string("'3'", Some(3.0))]
#[case::padded_string("' 42 '", Some(42.0))]
#[case::prometheus_exponent("'1.0E9'", Some(1e9))]
#[case::prometheus_inf("'+Inf'", Some(f64::INFINITY))]
#[case::milli("'500m'", Some(0.5))]
#[case::binary("'2Gi'", Some(2.0 * 1024.0 * 1024.0 * 1024.0))]
#[case::decimal_suffix("'1k'", Some(1000.0))]
#[case::exa_not_exponent("'1E'", Some(1e18))]
#[case::exponent_not_exa("'1e3'", Some(1000.0))]
#[case::word("abc", None)]
#[case::suffix_on_inf("'infk'", None)]
#[case::bool("true", None)]
#[case::null("null", None)]
fn a_value_reads_as_a_number(#[case] value: &str, #[case] wanted: Option<f64>) {
    assert_eq!(number(&yaml(value)), wanted);
}

#[rstest]
#[case::gt_passes("{$jig/gt: 0}", "1", true)]
#[case::gt_is_strict("{$jig/gt: 1}", "1", false)]
#[case::ge_includes("{$jig/ge: 3}", "3", true)]
#[case::ge_float_against_int("{$jig/ge: 3}", "3.0", true)]
#[case::lt_passes("{$jig/lt: 500}", "200", true)]
#[case::le_fails("{$jig/le: 1}", "2", false)]
#[case::between_low_end("{$jig/between: [1, 5]}", "1", true)]
#[case::between_high_end("{$jig/between: [1, 5]}", "5", true)]
#[case::between_outside("{$jig/between: [1, 5]}", "6", false)]
#[case::numeric_string("{$jig/ge: 1}", "'17'", true)]
#[case::sample_text("{$jig/gt: 0}", "'1.0E9'", true)]
#[case::quantity_against_quantity("{$jig/ge: 1Gi}", "'1024Mi'", true)]
#[case::quantity_below("{$jig/lt: 1}", "'500m'", true)]
#[case::nan_fails_everything("{$jig/ge: 0}", "NaN", false)]
#[case::text_fails("{$jig/ge: 0}", "abc", false)]
#[case::bool_fails("{$jig/ge: 0}", "true", false)]
#[case::null_fails("{$jig/ge: 0}", "null", false)]
fn a_numeric_matcher_compares_by_value(
    #[case] matcher: &str,
    #[case] actual: &str,
    #[case] passes: bool,
) {
    let expected = yaml(&format!("n: {matcher}"));
    let actual = yaml(&format!("n: {actual}"));
    assert_eq!(match_fields(&expected, &actual).is_ok(), passes);
}

#[test]
fn a_numeric_matcher_reaches_into_an_embedded_document() {
    let expected = yaml("body: {$jig/json: [{n: {$jig/ge: 5}}]}");
    assert!(match_fields(&expected, &yaml("body: '[{\"n\":6}]'")).is_ok());
    assert!(match_fields(&expected, &yaml("body: '[{\"n\":4}]'")).is_err());
}

#[test]
fn a_numeric_matcher_reaches_xml_text() {
    let expected = yaml(
        "x:\n  $jig/xml:\n    configuration:\n      property[name=partitions]:\n        value: {$jig/gt: 8}",
    );
    let actual = yaml(
        "x: '<configuration><property><name>partitions</name><value>16</value></property></configuration>'",
    );
    assert!(match_fields(&expected, &actual).is_ok());
}

#[rstest]
#[case::gt("{$jig/gt: 3}", "0", "> 3")]
#[case::ge("{$jig/ge: 3}", "0", ">= 3")]
#[case::lt("{$jig/lt: 3}", "7", "< 3")]
#[case::le("{$jig/le: 3}", "7", "<= 3")]
#[case::between("{$jig/between: [1, 5]}", "7", "between 1 and 5")]
#[case::quantity("{$jig/ge: 2Gi}", "'1Gi'", ">= 2Gi")]
fn a_failed_numeric_matcher_reads_as_its_claim(
    #[case] matcher: &str,
    #[case] live: &str,
    #[case] wanted: &str,
) {
    let expected = yaml(&format!("status:\n  replicas: {matcher}"));
    let actual = yaml(&format!("status:\n  replicas: {live}"));
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches[0].expected, wanted);
    assert_eq!(diff.mismatches[0].actual, live.trim_matches('\''));
}

#[test]
fn a_value_that_is_not_a_number_says_so() {
    let diff = match_fields(&yaml("n: {$jig/ge: 1}"), &yaml("n: 'three'")).unwrap_err();
    assert_eq!(diff.mismatches[0].actual, "three (not a number)");
    let diff = match_fields(&yaml("n: {$jig/ge: 1}"), &yaml("n: '3x'")).unwrap_err();
    assert_eq!(diff.mismatches[0].actual, "3x (not a number)");
}

#[test]
fn a_numeric_matcher_on_a_missing_key_reads_as_its_claim() {
    let diff =
        match_fields(&yaml("status:\n  ready: {$jig/ge: 1}"), &yaml("status: {}")).unwrap_err();
    assert_eq!(diff.mismatches[0].expected, ">= 1");
    assert_eq!(diff.mismatches[0].actual, "<missing>");
}

#[rstest]
#[case::text("{$jig/ge: three}", "takes the number")]
#[case::list("{$jig/gt: [1]}", "takes the number")]
#[case::nan("{$jig/lt: .nan}", "takes the number")]
#[case::sibling("{$jig/ge: 1, other: 2}", "must be the only key")]
#[case::between_one("{$jig/between: [1]}", "[low, high]")]
#[case::between_text("{$jig/between: [a, 5]}", "[low, high]")]
#[case::between_reversed("{$jig/between: [5, 1]}", "5 is above 1")]
fn a_malformed_numeric_matcher_is_refused_at_parse_time(#[case] matcher: &str, #[case] says: &str) {
    let error = validate_matchers(&yaml(&format!("n: {matcher}"))).unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains(says), "{message}");
}

const METRICS: &str = r#"# HELP kafka_network_requestmetrics_requests_total Number of requests
# TYPE kafka_network_requestmetrics_requests_total counter
kafka_network_requestmetrics_requests_total{request="Metadata",version="12",} 17.0
kafka_network_requestmetrics_requests_total{request="Produce",version="9",} 0.0
kafka_server_brokertopicmetrics_messagesin_total{topic="smoke"} 3.0
zk_quorum_size 3.0
hadoop_datanode_blocks_read{host="hdfs-datanode-default-0.hdfs.svc",kind="DataNodeActivity",port="9866"} 1.0E9
jvm_info{runtime="OpenJDK \"Temurin\"",path="C:\\x"} 1 1700000000000
# EOF
"#;

/// The mismatches of `claim` against [`METRICS`], none when it holds.
fn metrics(claim: &str) -> FieldDiff {
    let expected = yaml(&format!("body: {{$jig/metric: {claim}}}"));
    validate_matchers(&expected).expect("the claim must be valid");
    let mut actual = yaml_serde::Mapping::new();
    actual.insert("body".into(), Value::String(METRICS.to_string()));
    match_fields(&expected, &Value::Mapping(actual))
        .err()
        .unwrap_or(FieldDiff {
            mismatches: Vec::new(),
        })
}

#[rstest]
#[case::name_only("{name: zk_quorum_size}")]
#[case::plain_value_matches_its_float("{name: zk_quorum_size, value: 3}")]
#[case::label_subset(
    "{name: kafka_network_requestmetrics_requests_total, labels: {request: Metadata}, value: {$jig/ge: 1}}"
)]
#[case::number_label("{name: hadoop_datanode_blocks_read, labels: {port: 9866}}")]
#[case::label_matcher(
    "{name: hadoop_datanode_blocks_read, labels: {host: {$jig/regex: 'hdfs-datanode-default-[0-9]+\\..*'}}}"
)]
#[case::exact_labels(
    "{name: kafka_server_brokertopicmetrics_messagesin_total, labels: {$jig/exact: true, topic: smoke}}"
)]
#[case::escaped_label("{name: jvm_info, labels: {runtime: 'OpenJDK \"Temurin\"', path: 'C:\\x'}}")]
#[case::exponent_value("{name: hadoop_datanode_blocks_read, value: {$jig/gt: 1000}}")]
#[case::list(
    "[{name: zk_quorum_size}, {name: kafka_server_brokertopicmetrics_messagesin_total, value: {$jig/between: [1, 5]}}]"
)]
fn a_metric_claim_holds(#[case] claim: &str) {
    let diff = metrics(claim);
    assert!(
        diff.mismatches.is_empty(),
        "{claim} should hold:\n{}",
        render_diff("Response", "metrics", &diff)
    );
}

#[rstest]
#[case::absent_name("{name: zk_quorum_sizes}")]
#[case::wrong_label(
    "{name: kafka_server_brokertopicmetrics_messagesin_total, labels: {topic: other}}"
)]
#[case::wrong_value(
    "{name: kafka_network_requestmetrics_requests_total, labels: {request: Produce}, value: {$jig/ge: 1}}"
)]
#[case::label_on_another_sample(
    "{name: kafka_network_requestmetrics_requests_total, labels: {request: Produce}, value: 17}"
)]
#[case::extra_label_under_exact(
    "{name: kafka_network_requestmetrics_requests_total, labels: {$jig/exact: true, request: Metadata}}"
)]
#[case::one_of_a_list("[{name: zk_quorum_size}, {name: no_such_metric}]")]
#[case::one_of_several_samples_off_value(
    "{name: kafka_network_requestmetrics_requests_total, value: {$jig/ge: 1}}"
)]
fn a_metric_claim_fails(#[case] claim: &str) {
    assert!(!metrics(claim).mismatches.is_empty(), "{claim} should fail");
}

#[test]
fn a_failed_metric_shows_the_samples_of_its_name_with_matching_labels_first() {
    let diff = metrics(
        "{name: kafka_network_requestmetrics_requests_total, labels: {request: Produce}, value: {$jig/ge: 1}}",
    );
    assert_eq!(
        summarise_diff("Response", "metrics", &diff),
        "Response/metrics: body.kafka_network_requestmetrics_requests_total is {request=\"Produce\",version=\"9\"} 0.0, {re…, expected {request=\"Produce\"} >= 1"
    );
    assert_eq!(
        diff.mismatches[0].path(),
        "body.kafka_network_requestmetrics_requests_total"
    );
    assert_eq!(diff.mismatches[0].expected, r#"{request="Produce"} >= 1"#);
    assert_eq!(
        diff.mismatches[0].actual,
        r#"{request="Produce",version="9"} 0.0, {request="Metadata",version="12"} 17.0"#
    );
}

/// The sample that breaks the claim comes first, not the one that keeps it.
#[test]
fn a_metric_claim_holds_only_when_every_sample_with_its_labels_has_the_value() {
    let diff = metrics("{name: kafka_network_requestmetrics_requests_total, value: {$jig/ge: 1}}");
    assert_eq!(
        diff.mismatches[0].actual,
        r#"{request="Produce",version="9"} 0.0"#
    );
}

#[test]
fn a_missing_metric_names_the_nearest_name() {
    let diff = metrics("{name: kafka_server_brokertopicmetrics_messagesin}");
    assert_eq!(
        diff.mismatches[0].actual,
        "<missing>, nearest name: kafka_server_brokertopicmetrics_messagesin_total"
    );
    let diff = metrics("{name: completely_unrelated}");
    assert_eq!(diff.mismatches[0].actual, "<missing> among 6 samples");
}

#[test]
fn each_failing_claim_of_a_list_is_its_own_mismatch() {
    let diff =
        metrics("[{name: zk_quorum_size, value: 5}, {name: zk_quorum_size}, {name: nope_total}]");
    assert_eq!(diff.mismatches.len(), 2);
    assert_eq!(diff.mismatches[0].path(), "body.zk_quorum_size");
    assert_eq!(diff.mismatches[0].expected, "5");
    assert_eq!(diff.mismatches[0].actual, "3.0");
    assert_eq!(diff.mismatches[1].expected, "a sample");
}

#[test]
fn a_metric_claim_on_a_missing_body_reads_as_the_sample_it_wants() {
    let expected = yaml(
        "body: {$jig/metric: [{name: up, labels: {job: a, n: 1}, value: {$jig/ge: 1}}, {name: zk_quorum_size, value: 3}]}",
    );
    let diff = match_fields(&expected, &yaml("status: 200")).unwrap_err();
    assert_eq!(
        diff.mismatches[0].expected,
        r#"metric up{job="a",n="1"} >= 1, metric zk_quorum_size 3"#
    );
}

#[test]
fn a_body_that_is_not_prometheus_text_is_reported_as_itself() {
    let expected = yaml("body: {$jig/metric: {name: up}}");
    let actual = yaml("body: '<html><body>Bad Gateway</body></html>'");
    let diff = match_fields(&expected, &actual).unwrap_err();
    assert_eq!(diff.mismatches[0].expected, "Prometheus metrics");
    assert!(
        diff.mismatches[0]
            .actual
            .starts_with("line 1 is not a Prometheus sample (no metric name at its start)"),
        "{}",
        diff.mismatches[0].actual
    );
}

#[rstest]
#[case::empty_list("[]", "claims nothing")]
#[case::no_name("{value: 1}", "needs the metric's 'name'")]
#[case::bad_name("{name: '1bad'}", "is not a metric name")]
#[case::unknown_key("{name: up, label: {a: b}}", "not 'label'")]
#[case::labels_list("{name: up, labels: [a]}", "mapping of label names")]
#[case::text_matcher_value("{name: up, value: {$jig/regex: '1'}}", "numeric matcher")]
#[case::text_value("{name: up, value: one}", "numeric matcher")]
#[case::nested_bound("{name: up, value: {$jig/ge: x}}", "takes the number")]
fn a_malformed_metric_claim_is_refused_at_parse_time(#[case] claim: &str, #[case] says: &str) {
    let error = validate_matchers(&yaml(&format!("body: {{$jig/metric: {claim}}}"))).unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains(says), "{message}");
}
