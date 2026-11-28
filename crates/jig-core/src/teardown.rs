//! Ordered namespace teardown.
//!
//! A plain `kubectl delete namespace` races the StatefulSet controller and can leave the namespace
//! wedged in `Terminating` on `pvc-protection` (`stackabletech/issues#862`). So everything that can
//! recreate a Pod is stopped before the namespace is deleted.

use std::time::{Duration, Instant};

use anyhow::Result;

use crate::{
    poll::poll_until_through_interrupt,
    reactor::{DeleteGrace, KindRef, NamespaceCondition, Reactor, Remaining, ResourceRef},
};

/// Every Stackable CRD lives under this group suffix, so discovery finds them all without
/// hardcoding product names.
const STACKABLE_GROUP_SUFFIX: &str = ".stackable.tech";

/// Set while an API group the cluster lists fails discovery, such as an `APIService` whose backend
/// is gone. The namespace controller then does not finish deleting any namespace until the group
/// is served again, which nothing in a test run brings about.
const DISCOVERY_FAILURE: &str = "NamespaceDeletionDiscoveryFailure";

/// How long [`DISCOVERY_FAILURE`] has to stay set before a run's teardown stops waiting. The
/// controller sets it on every sync that hits a failing group, so one sighting can be an
/// `APIService` that flaps, as metrics-server's does while it starts and under load.
pub const DISCOVERY_FAILURE_GRACE: Duration = Duration::from_secs(30);

const STACKABLE_MANAGED: &str = "stackable.tech/vendor=Stackable";

/// How long listing what is left in a namespace that will not go may take. It lists every kind
/// the cluster serves, and it runs after teardown has already used its timeout.
pub const REMAINING_TIME_LIMIT: Duration = Duration::from_secs(10);

/// How many of the objects left in a namespace that will not go are kept. The ones with finalizers
/// come first, and they are what holds a namespace.
pub const MAX_REMAINING: usize = 50;

/// Teardown deleted the namespace and it was still there when teardown stopped waiting.
///
/// Another delete does nothing for it. The namespace controller removes it once what its
/// conditions name clears.
#[derive(Debug)]
pub struct StillTerminating {
    /// The conditions the namespace controller had set to True when last read, empty when it had
    /// set none or the namespace could not be read.
    pub conditions: Vec<NamespaceCondition>,
    /// What was still in the namespace when teardown stopped waiting.
    pub remaining: Remaining,
    /// The message of a [`DISCOVERY_FAILURE`] that stayed set for the grace period and ended the
    /// wait. It holds every namespace on the cluster, not only this one.
    pub discovery_failure: Option<String>,
    error: anyhow::Error,
}

impl std::fmt::Display for StillTerminating {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.error)
    }
}

impl std::error::Error for StillTerminating {}

/// One thing this run created, in the order it was created.
///
/// Reversed at teardown, so dependents go before what they depend on. A helm release shares the
/// list with applied resources because they answer the same ordering question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    Resource(ResourceRef),
    Release(String),
    /// SDP operators, as stackablectl names them, installed cluster-wide by the case's
    /// `operators:`. Removed by [`crate::release::remove`] once the namespace is gone, not here.
    Operators(Vec<String>),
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
/// The delete calls are best-effort, since owner-reference GC removes objects concurrently. The
/// waits decide success and report what is still standing.
///
/// `applied` must be in apply order: it is reversed here to get dependency order. The discovery
/// sweep still runs, covering anything a `run:` step created that jig never saw.
///
/// `warn` receives each delete that failed but did not stop the teardown, as it happens. What it
/// names may be left on the cluster even when this returns `Ok`.
///
/// The wait for the namespace stops once [`DISCOVERY_FAILURE`] has been set for `discovery_grace`,
/// which is [`DISCOVERY_FAILURE_GRACE`] everywhere but in tests.
///
/// An error from after the namespace delete was issued is a [`StillTerminating`].
pub async fn ordered_teardown(
    reactor: &dyn Reactor,
    namespace: &str,
    applied: &[Applied],
    deadline: Instant,
    interval: Duration,
    discovery_grace: Duration,
    warn: &(dyn Fn(String) + Sync),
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
                    warn(format!("{e:#}"));
                }
            }
            // Unwaited like everything else in this step. A chart's namespaced resources go with
            // the namespace regardless; what this reaches is anything cluster-scoped the chart
            // created, which nothing else in teardown can see because jig never applied it.
            Applied::Release(release) => {
                tracing::debug!("teardown: uninstalling release {release}");
                if let Err(e) = reactor
                    .uninstall_release(namespace, release, deadline)
                    .await
                {
                    warn(format!("{e:#}"));
                }
            }
            // Removing them now would leave the stacklets' pods unable to unmount volumes that the
            // secret and listener operators provide.
            Applied::Operators(_) => {}
        }
    }

    // 1. Stackable CRs. Their StatefulSets are operator-managed, so they must be removed via the
    //    CR: deleting the StatefulSet directly gets it recreated.
    //
    // A discovery failure must not pass for "nothing to delete": that would silently skip the
    // whole sweep and still look like a clean teardown.
    let kinds = match reactor.discover_kinds(STACKABLE_GROUP_SUFFIX).await {
        Ok(kinds) => kinds,
        Err(e) => {
            warn(format!(
                "discovering {STACKABLE_GROUP_SUFFIX} kinds failed, so their objects were not deleted first: {e:#}"
            ));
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
            warn(format!("{e:#}"));
        }
    }

    // 2. Workload controllers without an owner. Nothing recreates these, so deleting them sticks
    //    and they stop recreating Pods. An owned one goes with its owner, and deleting it directly
    //    races the owner's controller into recreating it from a stale informer cache.
    //    `stackable.tech/vendor=Stackable` does not mark an operator's object: stackablectl sets it
    //    on what it applies.
    for kind in workload_kinds() {
        let names = match reactor.unowned_names(namespace, &kind).await {
            Ok(names) => names,
            Err(e) => {
                warn(format!("{e:#}"));
                continue;
            }
        };
        for name in names {
            let resource = ResourceRef {
                kind: kind.clone(),
                name,
            };
            tracing::debug!("teardown: deleting unowned {resource}");
            if let Err(e) = reactor.delete(namespace, &resource).await {
                warn(format!("{e:#}"));
            }
        }
    }

    // 3. Wait for the Stackable-managed StatefulSets to go. Scoped to the vendor label so a
    //    foreign StatefulSet we cannot remove does not burn the whole deadline.
    poll_until_through_interrupt(deadline, interval, || async {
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
    if let Err(e) = reactor
        .delete_collection(namespace, &pod(), None, DeleteGrace::Force)
        .await
    {
        warn(format!("{e:#}"));
    }

    poll_until_through_interrupt(deadline, interval, || async {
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

    // When the discovery failure was first seen in its current unbroken run.
    let failing_since = std::sync::Mutex::new(None::<Instant>);
    let last_conditions = std::sync::Mutex::new(Vec::new());
    // `Some` ends the wait early, carrying the message of the discovery failure.
    let blocked = poll_until_through_interrupt(deadline, interval, || async {
        let Some(conditions) = reactor.namespace_status(namespace).await? else {
            return Ok(None);
        };
        last_conditions
            .lock()
            .expect("the lock must not be poisoned")
            .clone_from(&conditions);
        let mut since = failing_since.lock().expect("the lock must not be poisoned");
        match conditions.iter().find(|c| c.condition == DISCOVERY_FAILURE) {
            Some(failure) => {
                if since.get_or_insert_with(Instant::now).elapsed() >= discovery_grace {
                    return Ok(Some(failure.message.clone()));
                }
            }
            None => *since = None,
        }
        drop(since);
        if conditions.is_empty() {
            anyhow::bail!("namespace {namespace} is still terminating")
        }
        let why: Vec<String> = conditions
            .iter()
            .map(|c| format!("{}: {}", c.condition, c.message))
            .collect();
        anyhow::bail!(
            "namespace {namespace} is still terminating: {}",
            why.join("; ")
        )
    })
    .await;

    let (error, discovery_failure) = match blocked {
        Ok(None) => return Ok(()),
        Ok(Some(message)) => (
            anyhow::anyhow!(
                "namespace {namespace} cannot finish terminating while an API group fails \
                 discovery, so teardown stopped waiting; the namespace controller deletes it once \
                 the group is served again: {message}"
            ),
            Some(message),
        ),
        Err(error) => (error, None),
    };
    let mut remaining = match tokio::time::timeout(
        REMAINING_TIME_LIMIT,
        reactor.remaining_objects(namespace),
    )
    .await
    {
        Ok(Ok(remaining)) => remaining,
        Ok(Err(e)) => Remaining {
            problems: vec![format!("{e:#}")],
            ..Remaining::default()
        },
        Err(_) => Remaining {
            problems: vec![format!(
                "listing what is left in {namespace} took longer than {}s",
                REMAINING_TIME_LIMIT.as_secs()
            )],
            ..Remaining::default()
        },
    };
    remaining.objects.truncate(MAX_REMAINING);
    Err(StillTerminating {
        conditions: last_conditions
            .into_inner()
            .expect("the lock must not be poisoned"),
        remaining,
        discovery_failure,
        error,
    }
    .into())
}
