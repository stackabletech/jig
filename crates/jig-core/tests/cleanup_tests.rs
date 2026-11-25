use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use jig_core::{
    cleanup::{Found, Progress, Target, find, remove},
    reactor::{KindRef, MockReactor, ResourceRef},
};

const RUN: &str = "jig.stackable.tech/run";
const MANAGED_BY: &str = "app.kubernetes.io/managed-by";

fn namespace() -> KindRef {
    KindRef::new("v1", "Namespace")
}

fn secret_class() -> KindRef {
    KindRef::new("secrets.stackable.tech/v1alpha1", "SecretClass")
}

/// Two runs' leftovers, a namespace and a SecretClass each, beside a namespace jig did not make.
fn two_runs() -> MockReactor {
    let reactor = MockReactor::new();
    reactor.mark_cluster_scoped("SecretClass");
    for (run, name) in [("aaaa1111", "jig-znode-1"), ("bbbb2222", "jig-znode-2")] {
        let labels = [(MANAGED_BY, "jig"), (RUN, run)];
        reactor.add_object(&namespace(), name, &labels);
        reactor.add_owned_object(
            &secret_class(),
            &format!("tls-{name}"),
            &labels,
            (&namespace(), name),
        );
    }
    reactor.add_object(&namespace(), "kube-system", &[]);
    reactor
}

#[tokio::test]
async fn a_run_target_finds_only_that_runs_namespaces_and_cluster_scoped_objects() {
    let reactor = two_runs();

    let found = find(&reactor, &Target::Run("aaaa1111".to_string()))
        .await
        .unwrap();

    assert_eq!(found.namespaces, ["jig-znode-1"]);
    assert_eq!(
        found.objects,
        [ResourceRef {
            kind: secret_class(),
            name: "tls-jig-znode-1".to_string()
        }]
    );
}

#[tokio::test]
async fn the_all_target_finds_every_run_but_nothing_jig_did_not_make() {
    let reactor = two_runs();

    let found = find(&reactor, &Target::All).await.unwrap();

    assert_eq!(found.namespaces, ["jig-znode-1", "jig-znode-2"]);
    assert_eq!(found.objects.len(), 2);
}

/// A kind that was not read cannot be shown to hold nothing of the run's.
#[tokio::test]
async fn a_kind_that_cannot_be_listed_is_reported_and_does_not_stop_the_rest() {
    let reactor = two_runs();
    reactor.set_cluster_list_problems(&["failed to list Widget: 503"]);

    let found = find(&reactor, &Target::Run("aaaa1111".to_string()))
        .await
        .unwrap();

    assert_eq!(found.namespaces, ["jig-znode-1"]);
    assert_eq!(found.problems, ["failed to list Widget: 503"]);
}

/// What a run applied under `cluster_scoped.allow` carries the run's labels but is shared with
/// every other run, and deleting an operator's CRD would delete every object of its kind.
#[tokio::test]
async fn a_labelled_cluster_scoped_object_no_namespace_owns_is_left_alone() {
    let reactor = two_runs();
    reactor.mark_cluster_scoped("CustomResourceDefinition");
    let crd = KindRef::new("apiextensions.k8s.io/v1", "CustomResourceDefinition");
    reactor.add_object(
        &crd,
        "zookeeperclusters.zookeeper.stackable.tech",
        &[(MANAGED_BY, "jig"), (RUN, "aaaa1111")],
    );

    let found = find(&reactor, &Target::Run("aaaa1111".to_string()))
        .await
        .unwrap();
    let failed = remove(
        &reactor,
        &found,
        Duration::from_secs(5),
        Duration::from_millis(5),
        &|_| {},
    )
    .await;

    assert_eq!(failed, 0);
    assert_eq!(
        found.not_owned,
        [ResourceRef {
            kind: crd.clone(),
            name: "zookeeperclusters.zookeeper.stackable.tech".to_string()
        }]
    );
    assert_eq!(found.objects.len(), 1);
    assert_eq!(
        reactor.live_objects(&crd),
        ["zookeeperclusters.zookeeper.stackable.tech"]
    );
}

/// A cluster-scoped object such as a SecretClass is in use by the namespace's pods until they are
/// gone.
#[tokio::test]
async fn namespaces_are_torn_down_before_the_cluster_scoped_objects_are_deleted() {
    let reactor = two_runs();
    let found = find(&reactor, &Target::Run("aaaa1111".to_string()))
        .await
        .unwrap();
    let seen = Mutex::new(Vec::new());

    let failed = remove(
        &reactor,
        &found,
        Duration::from_secs(5),
        Duration::from_millis(5),
        &|progress| seen.lock().unwrap().push(format!("{progress:?}")),
    )
    .await;

    assert_eq!(failed, 0);
    assert_eq!(reactor.deleted_namespaces(), ["jig-znode-1"]);
    assert_eq!(reactor.live_objects(&secret_class()), ["tls-jig-znode-2"]);
    let log = reactor.teardown_log();
    let namespace_at = log.iter().position(|l| l == "delete_namespace").unwrap();
    let class_at = log
        .iter()
        .position(|l| l == "delete SecretClass/tls-jig-znode-1")
        .unwrap();
    assert!(namespace_at < class_at, "{log:?}");
    let seen = seen.into_inner().unwrap();
    assert!(seen[0].starts_with("NamespaceGone"), "{seen:?}");
    assert!(seen[1].starts_with("ObjectDeleted"), "{seen:?}");
}

#[tokio::test]
async fn a_namespace_that_will_not_go_is_counted_and_reported_with_what_is_left() {
    let reactor = two_runs();
    reactor.keep_namespace_terminating();
    let found = Found {
        namespaces: vec!["jig-znode-1".to_string()],
        ..Found::default()
    };
    let seen = Mutex::new(Vec::new());

    let failed = remove(
        &reactor,
        &found,
        Duration::from_millis(50),
        Duration::from_millis(5),
        &|progress| {
            if let Progress::NamespaceFailed {
                namespace,
                remaining,
                ..
            } = progress
            {
                seen.lock().unwrap().push((namespace, remaining.is_some()));
            }
        },
    )
    .await;

    assert_eq!(failed, 1);
    assert_eq!(
        seen.into_inner().unwrap(),
        [("jig-znode-1".to_string(), true)]
    );
}

/// One namespace that will not go must not hold up the others for its whole timeout.
#[tokio::test]
async fn namespaces_are_torn_down_at_the_same_time() {
    let reactor = two_runs();
    reactor.keep_namespace_terminating();
    let found = find(&reactor, &Target::All).await.unwrap();
    let timeout = Duration::from_millis(400);

    let started = Instant::now();
    let failed = remove(&reactor, &found, timeout, Duration::from_millis(5), &|_| {}).await;

    assert_eq!(failed, 2);
    assert!(
        started.elapsed() < timeout * 2,
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn the_all_target_selects_what_jig_stamps_on_everything() {
    assert_eq!(Target::All.selector(), "app.kubernetes.io/managed-by=jig");
    assert_eq!(
        Target::Run("aaaa1111".to_string()).selector(),
        "jig.stackable.tech/run=aaaa1111"
    );
}
