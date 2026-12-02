use std::sync::Arc;

use jig_core::{
    cleanup::{Target, find, remove},
    config::Scenario,
    exclusive::{
        Conflict, EXCLUSIVE_KEY, NAMESPACE, OPERATORS_KEY, RunLease, lapse, lease_name,
        parallel_refusal,
    },
    reactor::{MockReactor, Reactor, is_forbidden},
    release::{INSTALLED_BY_KEY, RecordedInstall, recorded_installs},
};
use yaml_serde::Value;

const LEASES: &str = "coordination.k8s.io/v1";

/// A Lease as another run wrote it, last renewed at `renewed`.
fn foreign_lease(run_id: &str, exclusive: Option<&str>, renewed: &str) -> Value {
    let annotations = exclusive.map_or_else(String::new, |case| {
        format!("  annotations: {{{EXCLUSIVE_KEY}: {case}}}\n")
    });
    yaml_serde::from_str(&format!(
        "apiVersion: {LEASES}\n\
         kind: Lease\n\
         metadata:\n  \
           name: {name}\n  \
           namespace: {NAMESPACE}\n  \
           labels: {{app.kubernetes.io/managed-by: jig, jig.stackable.tech/run: {run_id}}}\n\
         {annotations}\
         spec: {{holderIdentity: {run_id}, leaseDurationSeconds: 60, renewTime: \"{renewed}\"}}\n",
        name = lease_name(run_id),
    ))
    .expect("the Lease must parse")
}

fn now() -> String {
    k8s_openapi::jiff::Timestamp::now().to_string()
}

fn cluster_with(leases: &[Value]) -> Arc<MockReactor> {
    let reactor = Arc::new(MockReactor::new());
    for lease in leases {
        let name = lease["metadata"]["name"]
            .as_str()
            .expect("a Lease has a name");
        reactor.set_resource(LEASES, "Lease", name, lease.clone());
    }
    reactor
}

async fn lease_names(reactor: &MockReactor) -> Vec<String> {
    reactor
        .list(NAMESPACE, LEASES, "Lease", None)
        .await
        .expect("the mock lists")
        .iter()
        .filter_map(|lease| lease["metadata"]["name"].as_str())
        .map(str::to_string)
        .collect()
}

async fn exclusive_case_of(reactor: &MockReactor, run_id: &str) -> Option<String> {
    let lease = reactor
        .get(NAMESPACE, LEASES, "Lease", &lease_name(run_id))
        .await
        .expect("the run's Lease must exist");
    lease["metadata"]["annotations"][EXCLUSIVE_KEY]
        .as_str()
        .map(str::to_string)
}

#[test]
fn parallel_is_refused_for_a_run_with_an_exclusive_case_and_names_it() {
    let refusal = parallel_refusal(&["upgrade".to_string()], 2).unwrap();

    assert!(
        refusal.starts_with("--parallel 2 cannot run case upgrade because it is exclusive"),
        "{refusal}"
    );
    assert_eq!(parallel_refusal(&["upgrade".to_string()], 1), None);
    assert_eq!(parallel_refusal(&[], 4), None);
}

#[test]
fn exclusive_is_a_case_key_that_defaults_to_false() {
    let marked: Scenario = yaml_serde::from_str("exclusive: true\ntasks: []\n").unwrap();
    let plain: Scenario = yaml_serde::from_str("tasks: []\n").unwrap();

    assert!(marked.exclusive);
    assert!(!plain.exclusive);
}

#[tokio::test]
async fn a_run_writes_its_own_lease_and_deletes_it_on_release() {
    let reactor = cluster_with(&[]);

    let (lease, acquired) = RunLease::acquire(reactor.clone(), "aaaa1111", None)
        .await
        .unwrap()
        .unwrap();

    assert!(acquired.taken_over.is_empty());
    assert_eq!(lease_names(&reactor).await, ["jig-run-aaaa1111"]);
    lease.release().await;
    assert!(lease_names(&reactor).await.is_empty());
}

#[tokio::test]
async fn a_run_refuses_to_start_while_another_run_holds_the_cluster_exclusively() {
    let reactor = cluster_with(&[foreign_lease("bbbb2222", Some("upgrade"), &now())]);

    let conflict = RunLease::acquire(reactor.clone(), "aaaa1111", None)
        .await
        .unwrap()
        .err()
        .unwrap();

    assert_eq!(
        conflict,
        Conflict::HeldExclusively {
            run_id: "bbbb2222".to_string(),
            case: "upgrade".to_string()
        }
    );
    assert!(
        conflict.to_string().starts_with(
            "run bbbb2222 is running the exclusive case upgrade, which needs the cluster to itself"
        ),
        "{conflict}"
    );
    assert_eq!(
        lease_names(&reactor).await,
        ["jig-run-bbbb2222"],
        "the refused run takes its own Lease away again"
    );
}

#[tokio::test]
async fn a_run_starts_beside_another_run_that_is_not_exclusive() {
    let reactor = cluster_with(&[foreign_lease("bbbb2222", None, &now())]);

    assert!(
        RunLease::acquire(reactor.clone(), "aaaa1111", None)
            .await
            .unwrap()
            .is_ok()
    );
}

#[tokio::test]
async fn a_run_starting_with_an_exclusive_case_refuses_while_another_run_is_active() {
    let reactor = cluster_with(&[foreign_lease("bbbb2222", None, &now())]);

    let conflict = RunLease::acquire(reactor.clone(), "aaaa1111", Some("upgrade"))
        .await
        .unwrap()
        .err()
        .unwrap();

    assert_eq!(
        conflict,
        Conflict::OthersRunning {
            case: "upgrade".to_string(),
            run_ids: vec!["bbbb2222".to_string()]
        }
    );
}

#[tokio::test]
async fn an_exclusive_case_later_in_the_run_refuses_once_another_run_started_and_unmarks_the_lease()
{
    let reactor = cluster_with(&[]);
    let (lease, _) = RunLease::acquire(reactor.clone(), "aaaa1111", None)
        .await
        .unwrap()
        .unwrap();
    reactor.set_resource(
        LEASES,
        "Lease",
        &lease_name("bbbb2222"),
        foreign_lease("bbbb2222", None, &now()),
    );

    let conflict = lease.begin_exclusive("upgrade").await.unwrap().err();

    assert!(
        matches!(conflict, Some(Conflict::OthersRunning { .. })),
        "{conflict:?}"
    );
    assert_eq!(exclusive_case_of(&reactor, "aaaa1111").await, None);
}

#[tokio::test]
async fn an_exclusive_case_marks_the_lease_until_it_ends() {
    let reactor = cluster_with(&[]);
    let (lease, _) = RunLease::acquire(reactor.clone(), "aaaa1111", None)
        .await
        .unwrap()
        .unwrap();

    lease.begin_exclusive("upgrade").await.unwrap().unwrap();
    assert_eq!(
        exclusive_case_of(&reactor, "aaaa1111").await.as_deref(),
        Some("upgrade")
    );
    lease.renew().await.unwrap();
    assert_eq!(
        exclusive_case_of(&reactor, "aaaa1111").await.as_deref(),
        Some("upgrade"),
        "a renewal keeps the mark"
    );

    lease.end_exclusive().await.unwrap();
    assert_eq!(exclusive_case_of(&reactor, "aaaa1111").await, None);
}

#[tokio::test]
async fn an_expired_lease_of_a_killed_run_is_taken_over() {
    let reactor = cluster_with(&[foreign_lease(
        "bbbb2222",
        Some("upgrade"),
        "2020-01-01T00:00:00.000000Z",
    )]);

    let (_, acquired) = RunLease::acquire(reactor.clone(), "aaaa1111", Some("demo"))
        .await
        .unwrap()
        .unwrap();

    assert_eq!(acquired.taken_over.len(), 1);
    assert_eq!(acquired.taken_over[0].run_id, "bbbb2222");
    assert_eq!(lease_names(&reactor).await, ["jig-run-aaaa1111"]);
}

#[tokio::test]
async fn a_renewal_writes_the_lease_again_after_something_deleted_it() {
    let reactor = cluster_with(&[]);
    let (lease, _) = RunLease::acquire(reactor.clone(), "aaaa1111", None)
        .await
        .unwrap()
        .unwrap();
    remove(
        reactor.as_ref(),
        &find(reactor.as_ref(), &Target::All).await.unwrap(),
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(10),
        &|_| {},
    )
    .await;
    assert!(lease_names(&reactor).await.is_empty());

    let renewal = lease.renew().await.unwrap();

    assert_eq!(lease_names(&reactor).await, ["jig-run-aaaa1111"]);
    assert!(renewal.deleted);
    assert!(
        lease
            .deleted()
            .await
            .is_some_and(|why| why.contains("was deleted while this run held it")),
        "the run cannot tell this from a takeover, so it stops"
    );
}

/// A run on a machine whose clock runs ahead reads a live Lease as expired and deletes it. The
/// run holding it judges its own Lease by its own clock, so only the Lease being gone shows it.
#[tokio::test]
async fn a_run_whose_lease_another_run_took_over_finds_out_at_its_next_renewal() {
    let reactor = cluster_with(&[]);
    let (holder, _) = RunLease::acquire(reactor.clone(), "aaaa1111", None)
        .await
        .unwrap()
        .unwrap();
    holder.begin_exclusive("upgrade").await.unwrap().unwrap();
    assert_eq!(
        holder.renew().await.unwrap(),
        jig_core::exclusive::Renewal::default()
    );
    assert_eq!(holder.deleted().await, None);

    // Renewed a moment ago by the holder's clock, 62 seconds ago by the other machine's.
    let skewed = (k8s_openapi::jiff::Timestamp::now()
        - k8s_openapi::jiff::SignedDuration::from_secs(62))
    .to_string();
    reactor.set_resource(
        LEASES,
        "Lease",
        "jig-run-aaaa1111",
        foreign_lease("aaaa1111", Some("upgrade"), &skewed),
    );
    let (_, acquired) = RunLease::acquire(reactor.clone(), "bbbb2222", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(acquired.taken_over.len(), 1);

    let renewal = holder.renew().await.unwrap();

    assert!(renewal.deleted);
    let why = holder.deleted().await.expect("the takeover is noticed");
    assert!(
        why.contains("jig-run-aaaa1111 was deleted while this run held it")
            && why.contains("Repeat the run"),
        "{why}"
    );
}

#[tokio::test]
async fn cleanup_of_a_run_removes_its_lease_and_leaves_another_runs() {
    let reactor = cluster_with(&[
        foreign_lease("aaaa1111", None, &now()),
        foreign_lease("bbbb2222", Some("upgrade"), &now()),
    ]);

    let found = find(reactor.as_ref(), &Target::Run("aaaa1111".to_string()))
        .await
        .unwrap();
    assert_eq!(found.leases, ["jig-run-aaaa1111"]);
    assert!(!found.is_empty(), "a Lease alone is something to remove");
    let failed = remove(
        reactor.as_ref(),
        &found,
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(10),
        &|_| {},
    )
    .await;

    assert_eq!(failed, 0);
    assert_eq!(lease_names(&reactor).await, ["jig-run-bbbb2222"]);
}

#[tokio::test]
async fn cleanup_all_removes_every_runs_lease() {
    let reactor = cluster_with(&[
        foreign_lease("aaaa1111", None, &now()),
        foreign_lease("bbbb2222", Some("upgrade"), &now()),
    ]);

    let found = find(reactor.as_ref(), &Target::All).await.unwrap();

    assert_eq!(found.leases, ["jig-run-aaaa1111", "jig-run-bbbb2222"]);
}

#[tokio::test]
async fn a_lease_this_identity_may_not_write_or_read_is_forbidden_and_nothing_else_is() {
    let reactor = cluster_with(&[]);
    reactor.refuse(
        "Lease",
        "jig-run-aaaa1111",
        403,
        "leases.coordination.k8s.io is forbidden",
    );
    let write = RunLease::acquire(reactor.clone(), "aaaa1111", None)
        .await
        .err()
        .expect("a forbidden write fails the acquire");
    assert!(is_forbidden(&write));
    assert!(lease_names(&reactor).await.is_empty());

    let reactor = cluster_with(&[]);
    reactor.forbid_list("Lease");
    let read = RunLease::acquire(reactor.clone(), "aaaa1111", None)
        .await
        .err()
        .expect("a forbidden read fails the acquire");
    assert!(is_forbidden(&read));
    assert!(
        reactor
            .get(NAMESPACE, LEASES, "Lease", &lease_name("aaaa1111"))
            .await
            .is_err(),
        "the Lease written before the read is deleted again"
    );

    let reactor = cluster_with(&[]);
    reactor.refuse("Lease", "jig-run-aaaa1111", 422, "invalid");
    let invalid = RunLease::acquire(reactor.clone(), "aaaa1111", None)
        .await
        .err()
        .expect("an invalid Lease fails the acquire");
    assert!(!is_forbidden(&invalid));
    assert!(!is_forbidden(&anyhow::anyhow!("connection refused")));
}

#[tokio::test]
async fn cleanup_does_not_fail_on_leases_this_identity_may_not_read() {
    let reactor = cluster_with(&[]);
    reactor.forbid_list("Lease");

    let found = find(reactor.as_ref(), &Target::All).await.unwrap();

    assert!(found.leases.is_empty());
    assert!(found.problems.is_empty(), "{:?}", found.problems);
}

/// A Lease kept after a failed `operators:` case, last renewed long ago.
fn kept_lease(run_id: &str, case: &str, operators: &str) -> Value {
    let mut lease = foreign_lease(run_id, Some(case), "2020-01-01T00:00:00.000000Z");
    lease["metadata"]["annotations"][OPERATORS_KEY] = Value::from(operators);
    lease
}

#[tokio::test]
async fn a_lease_kept_for_a_failed_cases_operators_refuses_every_run_and_never_expires() {
    let reactor = cluster_with(&[kept_lease("bbbb2222", "upgrade", "secret,zookeeper")]);

    let conflict = RunLease::acquire(reactor.clone(), "aaaa1111", None)
        .await
        .unwrap()
        .err()
        .unwrap();

    assert_eq!(
        conflict,
        Conflict::Kept {
            run_id: "bbbb2222".to_string(),
            case: "upgrade".to_string()
        }
    );
    assert!(
        conflict
            .to_string()
            .contains("`jig cleanup --run bbbb2222` removes them"),
        "{conflict}"
    );
    assert_eq!(lease_names(&reactor).await, ["jig-run-bbbb2222"]);
}

#[tokio::test]
async fn a_kept_lease_outlives_the_end_of_its_case_and_its_run() {
    let reactor = cluster_with(&[]);
    let (lease, _) = RunLease::acquire(reactor.clone(), "aaaa1111", Some("upgrade"))
        .await
        .unwrap()
        .unwrap();

    lease
        .keep("upgrade", &["secret".to_string(), "zookeeper".to_string()])
        .await
        .unwrap();
    lease.end_exclusive().await.unwrap();
    lease.release().await;

    assert_eq!(lease_names(&reactor).await, ["jig-run-aaaa1111"]);
    assert_eq!(
        exclusive_case_of(&reactor, "aaaa1111").await.as_deref(),
        Some("upgrade")
    );
    let kept = reactor
        .get(NAMESPACE, LEASES, "Lease", "jig-run-aaaa1111")
        .await
        .unwrap();
    assert_eq!(
        kept["metadata"]["annotations"][OPERATORS_KEY].as_str(),
        Some("secret,zookeeper")
    );
}

#[tokio::test]
async fn cleanup_removes_the_kept_operators_before_their_lease() {
    let reactor = cluster_with(&[kept_lease("bbbb2222", "upgrade", "secret,zookeeper")]);
    reactor.set_command_result(
        "stackablectl operator uninstall 'secret' 'zookeeper' --no-cache",
        0,
        "",
        "",
    );
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "zookeeperclusters.zookeeper.stackable.tech",
        yaml_serde::from_str(
            "metadata: {name: zookeeperclusters.zookeeper.stackable.tech}\nspec: {group: zookeeper.stackable.tech}",
        )
        .unwrap(),
    );

    let found = find(reactor.as_ref(), &Target::Run("bbbb2222".to_string()))
        .await
        .unwrap();
    assert_eq!(found.operators, ["secret", "zookeeper"]);
    let failed = remove(
        reactor.as_ref(),
        &found,
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(10),
        &|_| {},
    )
    .await;

    assert_eq!(failed, 0);
    assert!(lease_names(&reactor).await.is_empty());
    assert!(
        reactor
            .teardown_log()
            .iter()
            .any(|entry| entry.contains("CustomResourceDefinition/zookeeperclusters")),
        "{:?}",
        reactor.teardown_log()
    );
    assert_eq!(reactor.deleted_namespaces(), ["stackable-operators"]);
}

/// A second Ctrl+C, the forced exit or SIGKILL ends a run before it keeps its Lease, so the
/// record on the operators' namespace is all that names what it installed.
#[tokio::test]
async fn cleanup_removes_the_operators_a_killed_run_recorded_on_their_namespace() {
    let reactor = cluster_with(&[]);
    reactor.set_resource(
        "v1",
        "Namespace",
        "stackable-operators",
        yaml_serde::from_str(&format!(
            "metadata:
  name: stackable-operators
  labels: {{{INSTALLED_BY_KEY}: bbbb2222}}
  annotations: {{{OPERATORS_KEY}: 'commons,zookeeper'}}"
        ))
        .unwrap(),
    );
    reactor.set_command_result(
        "stackablectl operator uninstall 'commons' 'zookeeper' --no-cache",
        0,
        "",
        "",
    );
    reactor.set_resource(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "zookeeperclusters.zookeeper.stackable.tech",
        yaml_serde::from_str(
            "metadata: {name: zookeeperclusters.zookeeper.stackable.tech}\nspec: {group: zookeeper.stackable.tech}",
        )
        .unwrap(),
    );

    let other = find(reactor.as_ref(), &Target::Run("cccc3333".to_string()))
        .await
        .unwrap();
    assert!(other.is_empty(), "{other:?}");
    let found = find(reactor.as_ref(), &Target::Run("bbbb2222".to_string()))
        .await
        .unwrap();
    assert_eq!(found.operators, ["commons", "zookeeper"]);
    assert!(!found.is_empty());
    let failed = remove(
        reactor.as_ref(),
        &found,
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(10),
        &|_| {},
    )
    .await;

    assert_eq!(failed, 0);
    assert!(
        reactor
            .teardown_log()
            .iter()
            .any(|entry| entry.contains("CustomResourceDefinition/zookeeperclusters")),
        "{:?}",
        reactor.teardown_log()
    );
    assert_eq!(reactor.deleted_namespaces(), ["stackable-operators"]);
}

/// A killed run's Lease expires after 60 seconds, so the record is what keeps the next run off
/// the operators and CRDs it left.
#[tokio::test]
async fn an_install_record_names_its_run_and_the_cleanup() {
    let reactor = cluster_with(&[]);
    reactor.set_resource(
        "v1",
        "Namespace",
        "default",
        yaml_serde::from_str("metadata: {name: default}").unwrap(),
    );
    reactor.set_resource(
        "v1",
        "Namespace",
        "stackable-operators",
        yaml_serde::from_str(&format!(
            "metadata:
  name: stackable-operators
  labels: {{{INSTALLED_BY_KEY}: bbbb2222}}
  annotations: {{{OPERATORS_KEY}: 'commons,zookeeper'}}"
        ))
        .unwrap(),
    );

    let installs = recorded_installs(reactor.as_ref(), INSTALLED_BY_KEY)
        .await
        .unwrap();

    assert_eq!(
        installs,
        [RecordedInstall {
            run_id: "bbbb2222".to_string(),
            operators: vec!["commons".to_string(), "zookeeper".to_string()],
        }]
    );
    assert_eq!(
        installs[0].to_string(),
        "namespace stackable-operators holds the operators commons, zookeeper that run bbbb2222 \
         installed. If that run is still going, wait for it, otherwise jig cleanup --run bbbb2222 \
         removes them"
    );
}

/// Deleting the Lease of operators that are still there would let the next run start on them.
#[tokio::test]
async fn a_kept_lease_stays_when_its_operators_could_not_be_removed() {
    let reactor = cluster_with(&[kept_lease("bbbb2222", "upgrade", "zookeeper")]);
    reactor.set_command_result(
        "stackablectl operator uninstall 'zookeeper' --no-cache",
        1,
        "",
        "no such release",
    );

    let found = find(reactor.as_ref(), &Target::Run("bbbb2222".to_string()))
        .await
        .unwrap();
    let failed = remove(
        reactor.as_ref(),
        &found,
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(10),
        &|_| {},
    )
    .await;

    assert_eq!(failed, 1);
    assert_eq!(lease_names(&reactor).await, ["jig-run-bbbb2222"]);
}

#[test]
fn a_lease_lapses_once_it_went_the_lease_duration_without_a_renewal() {
    let written: k8s_openapi::jiff::Timestamp = "2026-11-28T20:00:00Z".parse().unwrap();
    let at = |seconds: i64| written + k8s_openapi::jiff::SignedDuration::from_secs(seconds);

    assert_eq!(lapse(written, at(59)), None);
    assert_eq!(
        lapse(written, at(66)),
        Some(k8s_openapi::jiff::SignedDuration::from_secs(66))
    );
}
