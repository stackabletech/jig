use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use jig_core::{
    reactor::{KindRef, MockReactor, Reactor, ResourceRef},
    teardown::{Applied, StillTerminating, ordered_teardown},
};

const VENDOR: &str = "stackable.tech/vendor";

fn zk_cluster() -> KindRef {
    KindRef::new("zookeeper.stackable.tech/v1alpha1", "ZookeeperCluster")
}

fn statefulset() -> KindRef {
    KindRef::new("apps/v1", "StatefulSet")
}

fn pod() -> KindRef {
    KindRef::new("v1", "Pod")
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

const INTERVAL: Duration = Duration::from_millis(5);

const GRACE: Duration = jig_core::teardown::DISCOVERY_FAILURE_GRACE;

/// A ZookeeperCluster owning a StatefulSet owning a Pod — the ownership chain teardown relies on,
/// since deleting the CR is what removes the operator-managed workload.
fn populated_reactor() -> MockReactor {
    let reactor = MockReactor::new();
    reactor.set_discoverable_kinds(&[zk_cluster()]);
    reactor.add_object(&zk_cluster(), "test-zk", &[]);
    reactor.add_owned_object(
        &statefulset(),
        "test-zk-server",
        &[(VENDOR, "Stackable")],
        (&zk_cluster(), "test-zk"),
    );
    reactor.add_owned_object(
        &pod(),
        "test-zk-server-0",
        &[(VENDOR, "Stackable")],
        (&statefulset(), "test-zk-server"),
    );
    reactor
}

#[tokio::test]
async fn deletes_recorded_resources_in_reverse_apply_order() {
    let hdfs = KindRef::new("hdfs.stackable.tech/v1alpha1", "HdfsCluster");
    let reactor = MockReactor::new();
    reactor.add_object(&zk_cluster(), "test-zk", &[]);
    reactor.add_object(&hdfs, "test-hdfs", &[]);

    // Applied in dependency order: ZooKeeper first, then HDFS which depends on it.
    let applied = vec![
        Applied::Resource(ResourceRef {
            kind: zk_cluster(),
            name: "test-zk".to_string(),
        }),
        Applied::Resource(ResourceRef {
            kind: hdfs.clone(),
            name: "test-hdfs".to_string(),
        }),
    ];

    ordered_teardown(
        &reactor,
        "jig-test",
        &applied,
        deadline(),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap();

    let log = reactor.teardown_log();
    let hdfs_delete = log
        .iter()
        .position(|e| e.contains("test-hdfs"))
        .expect("the HdfsCluster must have been deleted");
    let zk_delete = log
        .iter()
        .position(|e| e.contains("test-zk"))
        .expect("the ZookeeperCluster must have been deleted");

    // Reverse apply order is reverse dependency order: the dependent dies before what it needs,
    // so HDFS is not left talking to a ZooKeeper that is already going away.
    assert!(
        hdfs_delete < zk_delete,
        "dependents must be torn down first. Log: {log:#?}"
    );
}

#[tokio::test]
async fn deletes_discovered_stackable_custom_resources() {
    let reactor = populated_reactor();

    ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        deadline(),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap();

    assert!(
        reactor.live_objects(&zk_cluster()).is_empty(),
        "Stackable CRs must be deleted via discovery, without hardcoding product names"
    );
}

#[tokio::test]
async fn deletes_the_namespace_only_after_the_statefulsets_are_gone() {
    let reactor = populated_reactor();

    ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        deadline(),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap();

    let log = reactor.teardown_log();
    let namespace_delete = log
        .iter()
        .position(|entry| entry == "delete_namespace")
        .expect("the namespace must have been deleted");
    let pod_force_delete = log
        .iter()
        .position(|entry| entry.contains("Pod") && entry.contains("Force"))
        .expect("the pods must have been force-deleted");

    assert!(
        pod_force_delete < namespace_delete,
        "pods must be force-deleted before the namespace delete, else the StatefulSet \
         controller recreates them mid-deletion. Log: {log:#?}"
    );
}

#[tokio::test]
async fn leaves_stackable_managed_workloads_to_their_operator() {
    let reactor = populated_reactor();
    // The CR outlives the delete call, as it does while the operator's finalizer or GC runs, so
    // its StatefulSet is still there when teardown reaches the workloads.
    reactor.set_undeletable_kinds(&[zk_cluster()]);

    let _ = ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        Instant::now() + Duration::from_millis(100),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await;

    // Deleting a Stackable-managed StatefulSet directly races the operator into recreating it
    // from a stale informer cache. They must go via their CR instead.
    let direct_sts_delete = reactor
        .teardown_log()
        .into_iter()
        .find(|entry| entry == "delete StatefulSet/test-zk-server");
    assert!(
        direct_sts_delete.is_none(),
        "Stackable-managed StatefulSets must not be deleted directly, got: {direct_sts_delete:?}"
    );
}

#[tokio::test]
async fn deletes_unmanaged_helper_workloads_directly() {
    let reactor = MockReactor::new();
    // A test helper with no vendor label: nothing owns it, so nothing recreates it.
    reactor.add_object(&statefulset(), "minio", &[]);

    ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        deadline(),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap();

    assert!(
        reactor.live_objects(&statefulset()).is_empty(),
        "unmanaged workloads must be deleted directly so they stop recreating pods"
    );
}

#[tokio::test]
async fn deletes_an_unowned_workload_that_carries_the_vendor_label() {
    let job = KindRef::new("batch/v1", "Job");
    let deployment = KindRef::new("apps/v1", "Deployment");
    let reactor = MockReactor::new();
    // stackablectl labels the manifests it applies, and a stack passes the label to Helm charts,
    // so no operator owns these.
    reactor.add_object(&job, "create-nifi-ingestion-job", &[(VENDOR, "Stackable")]);
    reactor.add_object(&deployment, "grafana", &[(VENDOR, "Stackable")]);

    ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        deadline(),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap();

    assert!(
        reactor.live_objects(&job).is_empty() && reactor.live_objects(&deployment).is_empty(),
        "a workload without an owner must be deleted whatever its labels, else it recreates its \
         pods for the whole cleanup timeout. Log: {:#?}",
        reactor.teardown_log()
    );
    assert!(
        reactor
            .teardown_log()
            .contains(&"delete_namespace".to_string())
    );
}

#[tokio::test]
async fn leaves_an_owned_workload_to_its_owner_without_the_vendor_label() {
    // Another operator's custom resource, which teardown leaves to the namespace delete.
    let postgres = KindRef::new("acid.zalan.do/v1", "postgresql");
    let reactor = MockReactor::new();
    reactor.add_object(&postgres, "db", &[]);
    reactor.add_owned_object(&statefulset(), "db", &[], (&postgres, "db"));

    ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        deadline(),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap();

    let log = reactor.teardown_log();
    assert!(
        !log.iter().any(|entry| entry == "delete StatefulSet/db"),
        "an owned workload must go with its owner, not be deleted directly. Log: {log:#?}"
    );
    assert!(log.contains(&"delete_namespace".to_string()));
}

#[tokio::test]
async fn fails_when_pods_never_go_away() {
    let reactor = MockReactor::new();
    reactor.add_object(&pod(), "wedged-pod", &[("keeps", "coming-back")]);
    // A pod that survives deletion, like one wedged on a CSI mount holding pvc-protection.
    reactor.set_undeletable_kinds(&[pod()]);

    let err = ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        Instant::now() + Duration::from_millis(100),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap_err();

    let msg = format!("{err:#}");
    assert!(
        msg.contains("wedged-pod") || msg.contains("Pod"),
        "the failure must say what is still there: {msg}"
    );
    assert!(
        err.downcast_ref::<StillTerminating>().is_none(),
        "the namespace was never deleted, so it is not terminating"
    );
}

#[tokio::test]
async fn waits_for_the_namespace_to_actually_go_away() {
    let reactor = MockReactor::new();
    reactor.keep_namespace_terminating();

    let err = ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        Instant::now() + Duration::from_millis(100),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap_err();

    // Fire-and-forget deletion is what let wedged namespaces pile up unnoticed.
    let msg = format!("{err:#}");
    assert!(
        msg.contains("namespace"),
        "expected a namespace-still-terminating error, got: {msg}"
    );
}

#[tokio::test]
async fn a_namespace_that_will_not_go_is_reported_with_what_holds_it() {
    let reactor = MockReactor::new();
    reactor.keep_namespace_terminating();
    reactor.set_namespace_conditions(&[(
        "NamespaceFinalizersRemaining",
        "Some content in the namespace has finalizers remaining: example.com/hold in 1 resource instances",
    )]);

    let err = ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        Instant::now() + Duration::from_millis(100),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap_err();

    let msg = format!("{err:#}");
    assert!(
        msg.contains("NamespaceFinalizersRemaining: Some content in the namespace has finalizers remaining: example.com/hold"),
        "{msg}"
    );
    let still = err
        .downcast_ref::<StillTerminating>()
        .expect("the namespace was deleted, so it is terminating");
    assert_eq!(
        still.discovery_failure, None,
        "a finalizer is this namespace's own, not the cluster's"
    );
}

const DISCOVERY_FAILED: (&str, &str) = (
    "NamespaceDeletionDiscoveryFailure",
    "Discovery failed for some groups, 1 failing: unable to retrieve the complete list of server APIs: broken.example.com/v1alpha1: stale GroupVersion discovery: broken.example.com/v1alpha1",
);

/// The namespace controller cannot finish a namespace while an API group fails discovery, and
/// nothing in a test run brings the group back.
#[tokio::test]
async fn a_failing_api_group_stops_the_wait_for_the_namespace_after_the_grace_window() {
    let reactor = MockReactor::new();
    reactor.keep_namespace_terminating();
    reactor.set_namespace_conditions(&[DISCOVERY_FAILED]);
    let grace = Duration::from_millis(500);
    let start = Instant::now();

    let err = ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        Instant::now() + grace * 4,
        Duration::from_millis(10),
        grace,
        &|_| {},
    )
    .await
    .unwrap_err();

    let elapsed = start.elapsed();
    assert!(elapsed >= grace && elapsed < grace * 2, "{elapsed:?}");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("broken.example.com/v1alpha1: stale GroupVersion discovery"),
        "{msg}"
    );
    assert!(msg.contains("once the group is served again"), "{msg}");
    let still = err
        .downcast_ref::<StillTerminating>()
        .expect("the namespace was deleted, so it is terminating");
    assert_eq!(still.conditions[0].condition, DISCOVERY_FAILED.0);
    assert_eq!(still.discovery_failure.as_deref(), Some(DISCOVERY_FAILED.1));
}

/// The condition is set on every sync that hits the failing group, so an `APIService` that flaps
/// once shows it to one check.
#[tokio::test]
async fn a_discovery_failure_seen_once_does_not_stop_the_wait() {
    let reactor = MockReactor::new();
    reactor.keep_namespace_terminating_for(10);
    reactor.set_namespace_conditions_for(1, &[DISCOVERY_FAILED]);

    ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        deadline(),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .expect("the namespace goes once the group is served again");
}

#[tokio::test]
async fn succeeds_on_an_already_empty_namespace() {
    let reactor = MockReactor::new();

    ordered_teardown(
        &reactor,
        "jig-test",
        &[],
        deadline(),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap();

    assert!(
        Reactor::namespace_status(&reactor, "jig-test")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn is_usable_through_a_trait_object() {
    let reactor: Arc<dyn Reactor> = Arc::new(populated_reactor());

    ordered_teardown(
        reactor.as_ref(),
        "jig-test",
        &[],
        deadline(),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap();
}

/// A helm release is removed at its *reverse* position, not first and not last.
///
/// That ordering is the whole reason a release lives in the same log as applied resources: a chart
/// that stood up postgres before a CR that uses it has to be uninstalled after that CR is gone.
#[tokio::test]
async fn a_helm_release_is_uninstalled_at_its_reverse_position() {
    let reactor = MockReactor::new();

    // Applied in this order: a Secret, then the chart, then a CR that depends on the chart.
    let applied = vec![
        Applied::Resource(ResourceRef {
            kind: KindRef::new("v1", "Secret"),
            name: "credentials".to_string(),
        }),
        Applied::Release("postgresql".to_string()),
        Applied::Resource(ResourceRef {
            kind: zk_cluster(),
            name: "test-zk".to_string(),
        }),
    ];

    ordered_teardown(
        &reactor,
        "jig-test",
        &applied,
        deadline(),
        INTERVAL,
        GRACE,
        &|_| {},
    )
    .await
    .unwrap();

    let log = reactor.teardown_log();
    let position = |needle: &str| {
        log.iter()
            .position(|entry| entry.contains(needle))
            .unwrap_or_else(|| panic!("{needle} missing from teardown log: {log:?}"))
    };

    let cr = position("test-zk");
    let release = position("uninstall_release postgresql");
    let secret = position("credentials");

    assert!(
        cr < release && release < secret,
        "reverse apply order is CR, then release, then Secret — got {log:?}"
    );
}

/// A pre-delete hook can hold `helm uninstall` for helm's own five minutes, and `--cleanup-timeout`
/// has to bound that too.
#[tokio::test]
async fn a_hung_helm_uninstall_ends_at_the_teardown_deadline() {
    let reactor = MockReactor::new();
    reactor.hang_release_uninstall("minio");
    let warnings = std::sync::Mutex::new(Vec::new());

    tokio::time::timeout(
        Duration::from_secs(5),
        ordered_teardown(
            &reactor,
            "jig-test",
            &[Applied::Release("minio".to_string())],
            Instant::now() + Duration::from_millis(200),
            INTERVAL,
            GRACE,
            &|warning| warnings.lock().unwrap().push(warning),
        ),
    )
    .await
    .expect("teardown must end at its deadline, not wait for the uninstall")
    .ok();

    let warnings = warnings.into_inner().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("helm uninstall minio was still running at the deadline")),
        "{warnings:?}"
    );
}

#[tokio::test]
async fn a_delete_that_fails_is_reported_and_teardown_carries_on() {
    let reactor = MockReactor::new();
    reactor.fail_release_uninstall("minio", "context deadline exceeded");
    let warnings = std::sync::Mutex::new(Vec::new());

    ordered_teardown(
        &reactor,
        "jig-test",
        &[Applied::Release("minio".to_string())],
        deadline(),
        INTERVAL,
        GRACE,
        &|message| {
            warnings
                .lock()
                .expect("the lock must not be poisoned")
                .push(message);
        },
    )
    .await
    .unwrap();

    let warnings = warnings
        .into_inner()
        .expect("the lock must not be poisoned");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("minio") && warnings[0].contains("context deadline exceeded"),
        "the warning must name what was left and why: {}",
        warnings[0]
    );
}
