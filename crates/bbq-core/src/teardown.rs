//! Ordered namespace teardown.
//!
//! A plain `kubectl delete namespace` races the StatefulSet controller: GC removes a Pod while its
//! StatefulSet is still alive, the controller recreates it, and the replacement wedges on
//! ephemeral-PVC ownership or the listener/secret CSI mount and holds `pvc-protection`. The
//! namespace then sits in `Terminating` until something times out. See
//! `stackabletech/issues#862` — reproduced on kind, so not an AKS-specific problem.
//!
//! The fix is to stop everything that can recreate a Pod *before* deleting the namespace. In kuttl
//! that has to be injected into every test as a step, because kuttl owns the namespace delete and
//! offers no hook before it. bbq owns its cleanup phase, so it is just what cleanup does.

use anyhow::Result;
use std::time::{Duration, Instant};

use crate::poll::poll_until;
use crate::reactor::{DeleteGrace, KindRef, Reactor, ResourceRef};

/// Every Stackable CRD lives under this group suffix, so discovery finds them all without
/// hardcoding product names.
const STACKABLE_GROUP_SUFFIX: &str = ".stackable.tech";

const STACKABLE_MANAGED: &str = "stackable.tech/vendor=Stackable";

/// Matches objects whose vendor label is absent or not Stackable, i.e. exactly the unmanaged ones.
const NOT_STACKABLE_MANAGED: &str = "stackable.tech/vendor notin (Stackable)";

/// Pod-owning workload controllers. Unmanaged instances (test helpers, MinIO/Keycloak/LDAP/KDC)
/// are deleted directly; Stackable-managed ones are excluded and go via their CR.
/// One thing this run created, in the order it was created.
///
/// Reversed at teardown, so dependents go before what they depend on. A helm release sits in the
/// same list as an applied resource because the ordering question is the same one: a chart that
/// stood up postgres before a CR that uses it has to be uninstalled after that CR is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    Resource(ResourceRef),
    Release(String),
}

fn workload_kinds() -> Vec<KindRef> {
    vec![
        KindRef::new("apps/v1", "StatefulSet"),
        KindRef::new("apps/v1", "Deployment"),
        KindRef::new("apps/v1", "ReplicaSet"),
        KindRef::new("apps/v1", "DaemonSet"),
        KindRef::new("batch/v1", "Job"),
    ]
}

fn statefulset() -> KindRef {
    KindRef::new("apps/v1", "StatefulSet")
}

fn pod() -> KindRef {
    KindRef::new("v1", "Pod")
}

/// Tear the namespace down in an order that cannot race the StatefulSet controller, then delete
/// the namespace and wait for it to actually go.
///
/// The delete calls are best-effort: objects legitimately disappear underneath us during teardown
/// (owner-reference GC is running concurrently), so a failed delete is not itself interesting. The
/// waits are what decide success, and they report what is still standing.
/// `applied` is what this run applied, in apply order. Reversing it is reverse dependency order,
/// so dependents go before what they depend on — HBase before HDFS before ZooKeeper. The
/// discovery sweep below still runs: it is the fallback for anything a `run:` step created that
/// bbq never saw.
pub async fn ordered_teardown(
    reactor: &dyn Reactor,
    namespace: &str,
    applied: &[Applied],
    deadline: Instant,
    interval: Duration,
) -> Result<()> {
    // 0. What we created, newest first. Best-effort and unwaited: the sweep and the waits below
    //    are what guarantee the namespace is actually clear.
    tracing::debug!(
        "teardown: removing {} recorded items in reverse apply order",
        applied.len()
    );
    for item in applied.iter().rev() {
        match item {
            Applied::Resource(resource) => {
                tracing::debug!("teardown: deleting recorded {resource}");
                if let Err(e) = reactor.delete(namespace, resource).await {
                    tracing::warn!("teardown: deleting recorded {resource} failed: {e:#}");
                }
            }
            // Unwaited like everything else in this step. A chart's namespaced resources go with
            // the namespace regardless; what this reaches is anything cluster-scoped the chart
            // created, which nothing else in teardown can see because bbq never applied it.
            Applied::Release(release) => {
                tracing::debug!("teardown: uninstalling release {release}");
                if let Err(e) = reactor.uninstall_release(namespace, release).await {
                    tracing::warn!("teardown: uninstalling release {release} failed: {e:#}");
                }
            }
        }
    }

    // 1. Stackable CRs. Their StatefulSets are operator-managed, so they must be removed via the
    //    CR — deleting the StatefulSet directly just gets it recreated.
    //
    // A discovery failure must not pass for "nothing to delete": that would silently skip the
    // whole sweep and still look like a clean teardown.
    let kinds = match reactor.discover_kinds(STACKABLE_GROUP_SUFFIX).await {
        Ok(kinds) => kinds,
        Err(e) => {
            tracing::warn!("teardown: discovering {STACKABLE_GROUP_SUFFIX} kinds failed: {e:#}");
            Vec::new()
        }
    };
    tracing::debug!("teardown: discovered {} Stackable kinds", kinds.len());

    for kind in kinds {
        tracing::debug!("teardown: deleting all {kind} in {namespace}");
        if let Err(e) = reactor
            .delete_collection(namespace, &kind, None, DeleteGrace::Default)
            .await
        {
            tracing::warn!("teardown: deleting {kind} failed: {e:#}");
        }
    }

    // 2. Unmanaged workload controllers. Nothing watches these, so deleting the top-level object
    //    sticks and they stop recreating Pods.
    for kind in workload_kinds() {
        if let Err(e) = reactor
            .delete_collection(
                namespace,
                &kind,
                Some(NOT_STACKABLE_MANAGED),
                DeleteGrace::Default,
            )
            .await
        {
            tracing::warn!("teardown: deleting unmanaged {kind} failed: {e:#}");
        }
    }

    // 3. Wait for the Stackable-managed StatefulSets to go. Scoped to the vendor label so a
    //    foreign StatefulSet we cannot remove does not burn the whole deadline.
    poll_until(deadline, interval, || async {
        let remaining = reactor
            .list_names(namespace, &statefulset(), Some(STACKABLE_MANAGED))
            .await?;
        if remaining.is_empty() {
            Ok(())
        } else {
            anyhow::bail!("statefulsets still present: {}", remaining.join(", "))
        }
    })
    .await?;

    // 4. Nothing can recreate Pods now, so force-deleting them is safe and skips product shutdown
    //    grace periods.
    let _ = reactor
        .delete_collection(namespace, &pod(), None, DeleteGrace::Force)
        .await;

    poll_until(deadline, interval, || async {
        let remaining = reactor.list_names(namespace, &pod(), None).await?;
        if remaining.is_empty() {
            Ok(())
        } else {
            anyhow::bail!("pods still present: {}", remaining.join(", "))
        }
    })
    .await?;

    // 5. Now the namespace delete has no work left to race with. Wait for it: a fire-and-forget
    //    delete is what let wedged namespaces pile up unnoticed.
    reactor.delete_namespace(namespace).await?;

    poll_until(deadline, interval, || async {
        if reactor.namespace_exists(namespace).await? {
            anyhow::bail!("namespace {namespace} is still terminating")
        } else {
            Ok(())
        }
    })
    .await?;

    Ok(())
}
