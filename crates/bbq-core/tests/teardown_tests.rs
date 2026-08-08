use bbq_core::reactor::{KindRef, MockReactor, Reactor};
use bbq_core::teardown::ordered_teardown;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
async fn deletes_discovered_stackable_custom_resources() {
    let reactor = populated_reactor();

    ordered_teardown(&reactor, "bbq-test", deadline(), INTERVAL)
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

    ordered_teardown(&reactor, "bbq-test", deadline(), INTERVAL)
        .await
        .unwrap();

    let log = reactor.teardown_log();
    let namespace_delete = log
        .iter()
        .position(|entry| entry == "delete_namespace")
        .expect("namespace should have been deleted");
    let pod_force_delete = log
        .iter()
        .position(|entry| entry.contains("Pod") && entry.contains("Force"))
        .expect("pods should have been force-deleted");

    assert!(
        pod_force_delete < namespace_delete,
        "pods must be force-deleted before the namespace delete, else the StatefulSet \
         controller recreates them mid-deletion. Log: {log:#?}"
    );
}

#[tokio::test]
async fn leaves_stackable_managed_workloads_to_their_operator() {
    let reactor = populated_reactor();

    ordered_teardown(&reactor, "bbq-test", deadline(), INTERVAL)
        .await
        .unwrap();

    // Deleting a Stackable-managed StatefulSet directly races the operator into recreating it
    // from a stale informer cache. They must go via their CR instead.
    let direct_sts_delete = reactor.teardown_log().into_iter().find(|entry| {
        entry.contains("StatefulSet") && !entry.contains("notin")
    });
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

    ordered_teardown(&reactor, "bbq-test", deadline(), INTERVAL)
        .await
        .unwrap();

    assert!(
        reactor.live_objects(&statefulset()).is_empty(),
        "unmanaged workloads must be deleted directly so they stop recreating pods"
    );
}

#[tokio::test]
async fn fails_when_pods_never_go_away() {
    let reactor = MockReactor::new();
    reactor.add_object(&pod(), "wedged-pod", &[("keeps", "coming-back")]);
    // A pod that survives deletion, like one wedged on a CSI mount holding pvc-protection.
    reactor.set_undeletable_kinds(&[pod()]);

    let err = ordered_teardown(
        &reactor,
        "bbq-test",
        Instant::now() + Duration::from_millis(100),
        INTERVAL,
    )
    .await
    .unwrap_err();

    let msg = format!("{err:#}");
    assert!(
        msg.contains("wedged-pod") || msg.contains("Pod"),
        "the failure must say what is still there: {msg}"
    );
}

#[tokio::test]
async fn waits_for_the_namespace_to_actually_go_away() {
    let reactor = MockReactor::new();
    reactor.keep_namespace_terminating();

    let err = ordered_teardown(
        &reactor,
        "bbq-test",
        Instant::now() + Duration::from_millis(100),
        INTERVAL,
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
async fn succeeds_on_an_already_empty_namespace() {
    let reactor = MockReactor::new();

    ordered_teardown(&reactor, "bbq-test", deadline(), INTERVAL)
        .await
        .unwrap();

    assert!(!Reactor::namespace_exists(&reactor, "bbq-test").await.unwrap());
}

#[tokio::test]
async fn is_usable_through_a_trait_object() {
    let reactor: Arc<dyn Reactor> = Arc::new(populated_reactor());

    ordered_teardown(reactor.as_ref(), "bbq-test", deadline(), INTERVAL)
        .await
        .unwrap();
}
