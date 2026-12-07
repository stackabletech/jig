use std::collections::{BTreeMap, BTreeSet};

use jig_core::{
    operators::{self, Operator, OperatorContainer, RunOperators, short_digest, version_from_log},
    reactor::MockReactor,
};
use yaml_serde::Value;

fn yaml(text: &str) -> Value {
    yaml_serde::from_str(text).expect("valid YAML in the test")
}

fn applied(pairs: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    pairs
        .iter()
        .map(|(a, k)| ((*a).to_string(), (*k).to_string()))
        .collect()
}

const START_LINE: &str = "2026-11-25T11:15:38Z  INFO stackable_zookeeper_operator: Starting Stackable Operator for Apache ZooKeeper built_info.pkg_version=\"26.7.0\" built_info.git_version=\"26.7.0-dev-abc\" built_info.target=\"x86_64-unknown-linux-gnu\"\n";

/// A ZooKeeper CRD whose webhook names `stackable-operators/zookeeper-operator`, and that Service,
/// selecting `app=zk-op`.
fn zookeeper_crd_and_service(reactor: &MockReactor, selector: &str) {
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "zookeeperclusters.zookeeper.stackable.tech",
        yaml(
            "metadata: {name: zookeeperclusters.zookeeper.stackable.tech}
spec:
  group: zookeeper.stackable.tech
  names: {kind: ZookeeperCluster}
  conversion:
    strategy: Webhook
    webhook:
      clientConfig:
        service: {namespace: stackable-operators, name: zookeeper-operator, port: 8443}",
        ),
    );
    reactor.set_resource(
        "v1",
        "Service",
        "zookeeper-operator",
        yaml(&format!(
            "metadata: {{name: zookeeper-operator}}\nspec: {{selector: {selector}}}"
        )),
    );
}

fn operator_pod(reactor: &MockReactor, name: &str, phase: &str) {
    reactor.set_resource(
        "v1",
        "Pod",
        name,
        yaml(&format!(
            "metadata: {{name: {name}, labels: {{app: zk-op}}}}
spec:
  containers: [{{name: zookeeper-operator, image: 'oci.stackable.tech/sdp/zookeeper-operator:0.0.0-dev'}}]
status:
  phase: {phase}
  containerStatuses:
    - name: zookeeper-operator
      image: 'oci.stackable.tech/sdp/zookeeper-operator:0.0.0-dev'
      imageID: 'oci.stackable.tech/sdp/zookeeper-operator@sha256:51d2b4f64be6cb3dbdc1a63147c0691bc6a868a02aee78fa33bc6f40e2b4de58'"
        )),
    );
}

#[tokio::test]
async fn an_operator_is_found_through_the_conversion_webhook_of_a_crd_the_run_applies() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{app: zk-op}");
    operator_pod(&reactor, "zk-op-1", "Running");
    reactor.set_log("zk-op-1", "zookeeper-operator", START_LINE);

    let found = operators::find(
        &reactor,
        &applied(&[
            ("zookeeper.stackable.tech/v1alpha1", "ZookeeperCluster"),
            ("v1", "ConfigMap"),
        ]),
    )
    .await
    .expect("find answers");

    assert_eq!(found.operators.len(), 1);
    let operator = &found.operators[0];
    assert_eq!(operator.service, "stackable-operators/zookeeper-operator");
    assert_eq!(
        operator.crds,
        vec!["zookeeperclusters.zookeeper.stackable.tech"]
    );
    assert_eq!(
        operator.containers,
        vec![OperatorContainer {
            namespace: "stackable-operators".to_string(),
            pod: "zk-op-1".to_string(),
            container: "zookeeper-operator".to_string(),
            image: "oci.stackable.tech/sdp/zookeeper-operator:0.0.0-dev".to_string(),
            image_id: Some("oci.stackable.tech/sdp/zookeeper-operator@sha256:51d2b4f64be6cb3dbdc1a63147c0691bc6a868a02aee78fa33bc6f40e2b4de58".to_string()),
            version: Some("26.7.0-dev-abc".to_string()),
            package_version: Some("26.7.0".to_string()),
        }]
    );
    assert_eq!(
        found.startup_lines(),
        vec![
            "zookeeper-operator  oci.stackable.tech/sdp/zookeeper-operator:0.0.0-dev (sha256:51d2b4f64be6), version 26.7.0-dev-abc"
        ]
    );
    assert_eq!(
        found.pods_by_namespace().get("stackable-operators"),
        Some(&vec!["zk-op-1".to_string()])
    );
}

#[tokio::test]
async fn an_operator_scaled_down_and_run_elsewhere_is_not_reported_as_running() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{app: zk-op}");
    // The Deployment scaled to 0 leaves no pod, or one still terminating.
    operator_pod(&reactor, "zk-op-old", "Failed");

    let found = operators::find(
        &reactor,
        &applied(&[("zookeeper.stackable.tech/v1alpha1", "ZookeeperCluster")]),
    )
    .await
    .expect("find answers");

    assert!(found.operators[0].containers.is_empty());
    assert_eq!(
        found.startup_lines(),
        vec![
            "zookeeper-operator  not running in the cluster: no pod behind Service stackable-operators/zookeeper-operator"
        ]
    );
    assert!(found.pods_by_namespace().is_empty());
}

#[tokio::test]
async fn a_service_without_a_selector_has_no_pod_of_the_cluster_behind_it() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{}");
    operator_pod(&reactor, "zk-op-1", "Running");

    let found = operators::find(
        &reactor,
        &applied(&[("zookeeper.stackable.tech/v1alpha1", "ZookeeperCluster")]),
    )
    .await
    .expect("find answers");

    assert!(found.operators[0].containers.is_empty());
}

#[test]
fn a_sidecar_that_logs_no_build_is_left_out_of_the_startup_line() {
    let container = |name: &str, image: &str, version: Option<&str>| OperatorContainer {
        namespace: "stackable-operators".to_string(),
        pod: "listener-operator-csi-provisioner-1".to_string(),
        container: name.to_string(),
        image: image.to_string(),
        image_id: None,
        version: version.map(str::to_string),
        package_version: version.map(str::to_string),
    };
    let found = RunOperators {
        operators: vec![Operator {
            service: "stackable-operators/listener-operator".to_string(),
            crds: vec!["listeners.listeners.stackable.tech".to_string()],
            containers: vec![
                container(
                    "csi-controller-service",
                    "oci.stackable.tech/sdp/listener-operator:26.7.0",
                    Some("26.7.0"),
                ),
                container(
                    "external-provisioner",
                    "oci.stackable.tech/sdp/sig-storage/csi-provisioner:v5.3.0",
                    None,
                ),
            ],
            service_gone: false,
        }],
        without_webhook: Vec::new(),
    };

    assert_eq!(
        found.startup_lines(),
        vec!["listener-operator  oci.stackable.tech/sdp/listener-operator:26.7.0, version 26.7.0"]
    );
}

#[tokio::test]
async fn a_kind_applied_at_two_versions_is_one_crd() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{app: zk-op}");
    operator_pod(&reactor, "zk-op-1", "Running");

    let found = operators::find(
        &reactor,
        &applied(&[
            ("zookeeper.stackable.tech/v1alpha1", "ZookeeperCluster"),
            ("zookeeper.stackable.tech/v1beta1", "ZookeeperCluster"),
            ("apps/v1", "Deployment"),
        ]),
    )
    .await
    .expect("find answers");

    assert_eq!(
        found.operators[0].crds,
        vec!["zookeeperclusters.zookeeper.stackable.tech"]
    );
}

#[tokio::test]
async fn a_crd_without_a_conversion_webhook_is_named_as_unknown() {
    let reactor = MockReactor::new();
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "widgets.example.com",
        yaml(
            "metadata: {name: widgets.example.com}
spec: {group: example.com, names: {kind: Widget}, conversion: {strategy: None}}",
        ),
    );

    let found = operators::find(&reactor, &applied(&[("example.com/v1", "Widget")]))
        .await
        .expect("find answers");

    assert!(found.operators.is_empty());
    assert_eq!(found.without_webhook, vec!["widgets.example.com"]);
    assert_eq!(
        found.startup_lines(),
        vec!["unknown for widgets.example.com: it has no conversion webhook"]
    );
}

#[tokio::test]
async fn a_run_applying_only_core_kinds_reads_nothing() {
    let reactor = MockReactor::new();
    let found = operators::find(&reactor, &applied(&[("v1", "ConfigMap")]))
        .await
        .expect("find answers");
    assert!(found.operators.is_empty() && found.without_webhook.is_empty());
}

#[test]
fn the_version_is_read_quoted_or_bare_and_only_when_there() {
    assert_eq!(
        version_from_log(START_LINE).as_deref(),
        Some("26.7.0-dev-abc")
    );
    assert_eq!(
        version_from_log("starting git_version=1.2.3 target=x").as_deref(),
        Some("1.2.3")
    );
    assert_eq!(version_from_log("starting up"), None);
    assert_eq!(version_from_log("git_version=\"\""), None);
}

#[test]
fn a_digest_is_shortened_to_twelve_hex_digits() {
    assert_eq!(
        short_digest("repo@sha256:51d2b4f64be6cb3dbdc1a6").as_deref(),
        Some("sha256:51d2b4f64be6")
    );
    assert_eq!(short_digest("docker://abc"), None);
}

fn expected(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(operator, version)| ((*operator).to_string(), (*version).to_string()))
        .collect()
}

/// `find_stackable` lists the CRDs rather than reading those of applied kinds, because before the
/// install nothing the case applies is served yet.
#[tokio::test]
async fn an_operator_is_at_its_release_once_every_pod_behind_it_logs_that_package_version() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{app: zk-op}");
    operator_pod(&reactor, "zk-op-1", "Running");
    reactor.set_log("zk-op-1", "zookeeper-operator", START_LINE);

    let found = operators::find_stackable(&reactor)
        .await
        .expect("find answers");

    assert_eq!(
        operators::not_at(&found, &expected(&[("zookeeper", "26.7.0")])),
        Vec::<String>::new()
    );
    assert_eq!(
        operators::not_at(&found, &expected(&[("zookeeper", "0.0.0-dev")])),
        vec!["zookeeper-operator: 26.7.0, waiting for 0.0.0-dev"]
    );
}

/// The old pod of a rolling update is still Running beside the new one for a while, and until it is
/// gone two builds answer the webhook.
#[tokio::test]
async fn an_operator_with_an_old_pod_still_running_is_not_at_the_release() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{app: zk-op}");
    operator_pod(&reactor, "zk-op-old", "Running");
    reactor.set_log("zk-op-old", "zookeeper-operator", START_LINE);
    operator_pod(&reactor, "zk-op-new", "Running");
    reactor.set_log(
        "zk-op-new",
        "zookeeper-operator",
        &START_LINE.replace("26.7.0", "0.0.0-dev"),
    );

    let found = operators::find_stackable(&reactor)
        .await
        .expect("find answers");

    assert_eq!(
        operators::not_at(&found, &expected(&[("zookeeper", "0.0.0-dev")])),
        vec!["zookeeper-operator: 0.0.0-dev and 26.7.0, waiting for 0.0.0-dev"]
    );
}

#[tokio::test]
async fn an_operator_whose_crds_are_not_there_yet_is_waited_for_by_name() {
    let reactor = MockReactor::new();

    let found = operators::find_stackable(&reactor)
        .await
        .expect("find answers");

    assert_eq!(
        operators::not_at(&found, &expected(&[("spark-k8s", "26.7.0")])),
        vec!["spark-k8s-operator: serves no CRD yet, waiting for 26.7.0"]
    );
}

/// A removed operator leaves behind the CRDs it registered, whose webhook names a Service that is
/// gone.
#[tokio::test]
async fn a_crd_whose_webhook_service_is_gone_is_an_operator_that_is_not_running() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{app: zk-op}");
    operator_pod(&reactor, "zk-op-1", "Running");
    reactor.set_log("zk-op-1", "zookeeper-operator", START_LINE);
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "opensearchclusters.opensearch.stackable.tech",
        yaml(
            "metadata: {name: opensearchclusters.opensearch.stackable.tech}
spec:
  group: opensearch.stackable.tech
  names: {kind: OpenSearchCluster}
  conversion:
    strategy: Webhook
    webhook:
      clientConfig:
        service: {namespace: stackable-operators, name: opensearch-operator, port: 8443}",
        ),
    );

    let found = operators::find_stackable(&reactor)
        .await
        .expect("find_stackable should answer without the opensearch-operator Service");

    let opensearch = found
        .operators
        .iter()
        .find(|o| o.service == "stackable-operators/opensearch-operator")
        .expect("the orphaned CRD should be grouped under its Service");
    assert!(opensearch.service_gone);
    assert!(opensearch.containers.is_empty());
    assert!(
        found.startup_lines().contains(
            &"opensearch-operator  not running in the cluster: Service \
          stackable-operators/opensearch-operator does not exist"
                .to_string()
        )
    );
    assert_eq!(
        operators::not_at(&found, &expected(&[("zookeeper", "26.7.0")])),
        Vec::<String>::new()
    );
}

/// A local build removed from `default` leaves CRDs naming `default/zookeeper-operator`, which sorts
/// before the operator a release installed into `stackable-operators`.
#[test]
fn an_operator_is_judged_by_its_running_service_and_not_by_one_that_is_gone() {
    let found = RunOperators {
        operators: vec![
            Operator {
                service: "default/zookeeper-operator".to_string(),
                crds: vec!["zookeeperznodes.zookeeper.stackable.tech".to_string()],
                containers: Vec::new(),
                service_gone: true,
            },
            Operator {
                service: "stackable-operators/zookeeper-operator".to_string(),
                crds: vec!["zookeeperclusters.zookeeper.stackable.tech".to_string()],
                containers: vec![OperatorContainer {
                    namespace: "stackable-operators".to_string(),
                    pod: "zookeeper-operator-1".to_string(),
                    container: "zookeeper-operator".to_string(),
                    image: "oci.stackable.tech/sdp/zookeeper-operator:26.7.0".to_string(),
                    image_id: None,
                    version: Some("26.7.0".to_string()),
                    package_version: Some("26.7.0".to_string()),
                }],
                service_gone: false,
            },
        ],
        without_webhook: Vec::new(),
    };

    assert_eq!(
        operators::not_at(&found, &expected(&[("zookeeper", "26.7.0")])),
        Vec::<String>::new()
    );
}

/// A Service jig may not read is not taken for one that is gone.
#[tokio::test]
async fn a_webhook_service_that_cannot_be_read_fails_the_search() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{app: zk-op}");
    reactor.forbid_get("Service", "zookeeper-operator");

    let error = operators::find_stackable(&reactor)
        .await
        .expect_err("a forbidden Service should fail the search");

    assert_eq!(
        format!("{error:#}"),
        "failed to read Service stackable-operators/zookeeper-operator: failed to get \
         Service/zookeeper-operator: Service zookeeper-operator is forbidden"
    );
}

/// A ZooKeeper operator pod running `image`, whose log has no startup line left.
fn rotated_operator_pod(reactor: &MockReactor, name: &str, image: &str) {
    reactor.set_resource(
        "v1",
        "Pod",
        name,
        yaml(&format!(
            "metadata: {{name: {name}, labels: {{app: zk-op}}}}
spec:
  containers: [{{name: zookeeper-operator, image: '{image}'}}]
status:
  phase: Running
  containerStatuses: [{{name: zookeeper-operator, image: '{image}'}}]"
        )),
    );
    reactor.set_log(name, "zookeeper-operator", "INFO reconciled\n");
}

/// The kubelet rotates the log of an operator that has run for hours, and the startup line naming
/// its version goes with it.
#[tokio::test]
async fn an_operator_whose_log_was_rotated_is_at_the_version_its_image_tag_names() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{app: zk-op}");
    rotated_operator_pod(
        &reactor,
        "zk-op-1",
        "oci.stackable.tech/sdp/zookeeper-operator:26.7.0",
    );

    let found = operators::find_stackable(&reactor)
        .await
        .expect("find answers");

    assert_eq!(
        operators::not_at(&found, &expected(&[("zookeeper", "26.7.0")])),
        Vec::<String>::new()
    );
    assert_eq!(
        operators::not_at(&found, &expected(&[("zookeeper", "0.0.0-dev")])),
        vec!["zookeeper-operator: image tag 26.7.0, waiting for 0.0.0-dev"]
    );
}

/// The image tag is only read when no log names a version: the log names the build that runs, the
/// tag only the image that was deployed.
#[tokio::test]
async fn a_logged_version_wins_over_the_image_tag() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{app: zk-op}");
    rotated_operator_pod(
        &reactor,
        "zk-op-1",
        "oci.stackable.tech/sdp/zookeeper-operator:26.7.0",
    );
    reactor.set_log(
        "zk-op-1",
        "zookeeper-operator",
        &START_LINE.replace("26.7.0", "0.0.0-dev"),
    );

    let found = operators::find_stackable(&reactor)
        .await
        .expect("find answers");

    assert_eq!(
        operators::not_at(&found, &expected(&[("zookeeper", "26.7.0")])),
        vec!["zookeeper-operator: 0.0.0-dev, waiting for 26.7.0"]
    );
}

fn container(image: &str) -> OperatorContainer {
    OperatorContainer {
        namespace: "stackable-operators".to_string(),
        pod: "pod".to_string(),
        container: "c".to_string(),
        image: image.to_string(),
        image_id: None,
        version: None,
        package_version: None,
    }
}

#[test]
fn only_the_operator_s_own_tagged_image_names_a_version() {
    let containers = [
        container("oci.stackable.tech/sdp/secret-operator:26.11.0@sha256:0123456789ab"),
        container("oci.stackable.tech/sdp/sig-storage/csi-provisioner:v5.3.0"),
        container("localhost:5000/secret-operator@sha256:0123456789ab"),
        container("localhost:5000/other/secret-operator-sidecar:1.0"),
    ];

    let running = operators::running_versions("secret", &containers);

    assert_eq!(running.versions, BTreeSet::from(["26.11.0"]));
    assert!(running.from_image);
    assert!(
        operators::running_versions("secret", &containers[1..])
            .versions
            .is_empty()
    );
}

/// In a rolling update the old pod has run long enough for its log to rotate, while the new pod
/// logs its version. The old pod still runs the old build, so the operator is not at the new
/// version until it is gone.
#[tokio::test]
async fn an_old_pod_with_a_rotated_log_holds_the_wait_beside_a_new_pod_that_logs() {
    let reactor = MockReactor::new();
    zookeeper_crd_and_service(&reactor, "{app: zk-op}");
    rotated_operator_pod(
        &reactor,
        "zk-op-old",
        "oci.stackable.tech/sdp/zookeeper-operator:26.7.0",
    );
    operator_pod(&reactor, "zk-op-new", "Running");
    reactor.set_log(
        "zk-op-new",
        "zookeeper-operator",
        &START_LINE.replace("26.7.0", "0.0.0-dev"),
    );

    let found = operators::find_stackable(&reactor)
        .await
        .expect("find answers");

    assert_eq!(
        operators::not_at(&found, &expected(&[("zookeeper", "0.0.0-dev")])),
        vec!["zookeeper-operator: 0.0.0-dev and 26.7.0, waiting for 0.0.0-dev"]
    );
}
