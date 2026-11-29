//! `jig cleanup`: remove what earlier runs left on the cluster, found by the labels jig stamps on
//! everything it creates.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::{
    exclusive, operator_stop,
    reactor::{Reactor, Remaining, ResourceRef},
    stamp,
    teardown::{DISCOVERY_FAILURE_GRACE, StillTerminating, ordered_teardown},
};

/// How long finding what to remove may take. It lists every cluster-scoped kind the cluster
/// serves.
pub const FIND_TIME_LIMIT: Duration = Duration::from_secs(30);

/// Which runs' leftovers to remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Run(String),
    /// Everything jig created on the cluster, including what a run still going is using.
    All,
}

impl Target {
    pub fn selector(&self) -> String {
        match self {
            Self::Run(id) => stamp::run_selector(id),
            Self::All => format!("{}={}", stamp::MANAGED_BY_KEY, stamp::MANAGED_BY_VALUE),
        }
    }

    /// Picks [`crate::release::OPERATOR_NAMESPACE`] when the target's runs installed into it.
    pub fn installed_selector(&self) -> String {
        match self {
            Self::Run(id) => format!("{}={id}", crate::release::INSTALLED_BY_KEY),
            Self::All => crate::release::INSTALLED_BY_KEY.to_string(),
        }
    }

    /// Picks the operator Deployments the target's runs stopped.
    pub fn stopped_selector(&self) -> String {
        match self {
            Self::Run(id) => operator_stop::run_selector(id),
            Self::All => operator_stop::STOPPED_BY_KEY.to_string(),
        }
    }
}

/// What carries the target's label.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub namespaces: Vec<String>,
    /// Cluster-scoped objects other than namespaces that a run owns, by their ownerReference to
    /// its namespace. Most go with the namespace, so these are deleted after the namespaces.
    pub objects: Vec<ResourceRef>,
    /// Cluster-scoped objects with the label and no ownerReference to a namespace: what a run
    /// applied under `cluster_scoped.allow`, such as an operator's own CRD. Teardown leaves them,
    /// and so does cleanup, because a later run uses them too.
    pub not_owned: Vec<ResourceRef>,
    /// The runs' Leases in [`exclusive::NAMESPACE`], by name. A run still going writes its own
    /// again at its next renewal.
    pub leases: Vec<String>,
    /// The SDP operators those Leases kept after a failed case, and those the runs recorded on
    /// [`crate::release::OPERATOR_NAMESPACE`] before installing them, as stackablectl names them.
    pub operators: Vec<String>,
    /// Operator Deployments an `operator:` step stopped and no run started again, because jig was
    /// killed.
    pub stopped: Vec<operator_stop::StoppedDeployment>,
    /// What could not be listed. Something with the label may be there too.
    pub problems: Vec<String>,
}

impl Found {
    pub fn is_empty(&self) -> bool {
        self.namespaces.is_empty()
            && self.objects.is_empty()
            && self.leases.is_empty()
            && self.operators.is_empty()
            && self.stopped.is_empty()
    }
}

pub async fn find(reactor: &dyn Reactor, target: &Target) -> Result<Found> {
    let selector = target.selector();
    let labelled =
        tokio::time::timeout(FIND_TIME_LIMIT, reactor.labelled_cluster_objects(&selector))
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "listing the cluster-scoped kinds took longer than {}s",
                    FIND_TIME_LIMIT.as_secs()
                )
            })?
            .with_context(|| format!("failed to find what is labelled {selector}"))?;

    let mut found = Found {
        problems: labelled.problems,
        ..Found::default()
    };
    for labelled in labelled.objects {
        let object = labelled.object;
        if object.kind.api_version == "v1" && object.kind.kind == "Namespace" {
            found.namespaces.push(object.name);
        } else if labelled.owned_by_namespace {
            found.objects.push(object);
        } else {
            found.not_owned.push(object);
        }
    }
    let mut operators = std::collections::BTreeSet::new();
    match reactor
        .list(
            exclusive::NAMESPACE,
            &exclusive::lease_kind().api_version,
            &exclusive::lease_kind().kind,
            Some(&selector),
        )
        .await
    {
        Ok(leases) => {
            found.leases = leases.iter().filter_map(object_name).collect();
            operators.extend(
                leases
                    .iter()
                    .flat_map(exclusive::OtherRun::kept_operators_of),
            );
        }
        // A run under this identity could not have written one, and another's expires by itself.
        Err(error) if crate::reactor::is_forbidden(&error) => {}
        Err(error) => found
            .problems
            .push(format!("Leases in {}: {error:#}", exclusive::NAMESPACE)),
    }
    // A jig killed before its teardown leaves the operators without a kept Lease.
    match crate::release::recorded_installs(reactor, &target.installed_selector()).await {
        Ok(recorded) => {
            operators.extend(recorded.into_iter().flat_map(|install| install.operators));
        }
        Err(error) => found.problems.push(format!("{error:#}")),
    }
    found.operators = operators.into_iter().collect();
    match operator_stop::find_stopped(reactor, &target.stopped_selector()).await {
        Ok(stopped) => found.stopped = stopped,
        Err(error) => found.problems.push(format!("{error:#}")),
    }
    Ok(found)
}

fn object_name(object: &yaml_serde::Value) -> Option<String> {
    Some(object.get("metadata")?.get("name")?.as_str()?.to_string())
}

/// One step of [`remove`], as it happens.
#[derive(Debug)]
pub enum Progress {
    NamespaceGone {
        namespace: String,
        took: Duration,
    },
    NamespaceFailed {
        namespace: String,
        error: String,
        /// What was still in it, when it was deleted and did not finish terminating.
        remaining: Option<Remaining>,
    },
    ObjectDeleted(ResourceRef),
    /// The operators a Lease kept or a run recorded were uninstalled, and with them these Stackable
    /// CRDs.
    OperatorsRemoved {
        operators: Vec<String>,
        crds: Vec<String>,
    },
    /// The operators could not be removed, so the Leases stay.
    OperatorsFailed {
        operators: Vec<String>,
        error: String,
    },
    /// A run's Lease in [`exclusive::NAMESPACE`], by name.
    LeaseDeleted(String),
    /// An operator Deployment a killed run left stopped runs again, available with `replicas`.
    OperatorStarted {
        namespace: String,
        deployment: String,
        replicas: i64,
        /// Set when something else changed `spec.replicas` while it was stopped, which was left.
        changed: Option<i64>,
    },
    OperatorStartFailed {
        namespace: String,
        deployment: String,
        error: String,
    },
    ObjectFailed {
        object: ResourceRef,
        error: String,
    },
    /// A delete that failed without stopping a namespace's teardown.
    Warning(String),
}

/// Starts the operators a killed run left stopped and waits until they are available, tears down
/// every namespace at once, the way a run's teardown does, waiting up to `timeout` for them, then
/// deletes the cluster-scoped objects, removes the operators a Lease kept or a run recorded as a run's teardown does,
/// and deletes the Leases. Only the operators are waited for.
///
/// The Leases stay when the operators could not be removed, so no run starts on them.
///
/// Returns how many operators, namespaces and objects could not be started or removed.
pub async fn remove(
    reactor: &dyn Reactor,
    found: &Found,
    timeout: Duration,
    interval: Duration,
    report: &(dyn Fn(Progress) + Sync),
) -> usize {
    let deadline = Instant::now() + timeout;
    // First, so a namespace whose objects need the operator's conversion webhook can go.
    let mut failed = 0;
    for stopped in &found.stopped {
        let started = async {
            let started = operator_stop::restore(reactor, stopped).await?;
            operator_stop::wait_until_available(
                reactor,
                &stopped.namespace,
                &stopped.name,
                started.changed.unwrap_or(started.replicas),
                deadline,
                interval,
                |_| {},
            )
            .await?;
            anyhow::Ok(started)
        };
        match started.await {
            Ok(started) => report(Progress::OperatorStarted {
                namespace: stopped.namespace.clone(),
                deployment: stopped.name.clone(),
                replicas: started.replicas,
                changed: started.changed,
            }),
            Err(error) => {
                failed += 1;
                report(Progress::OperatorStartFailed {
                    namespace: stopped.namespace.clone(),
                    deployment: stopped.name.clone(),
                    error: format!("{error:#}"),
                });
            }
        }
    }

    // Concurrent, so a namespace that will not go holds up none of the others.
    let teardowns = found.namespaces.iter().map(|namespace| async move {
        let started = Instant::now();
        let warn = |message: String| report(Progress::Warning(message));
        let result = ordered_teardown(
            reactor,
            namespace,
            &[],
            deadline,
            interval,
            DISCOVERY_FAILURE_GRACE,
            &warn,
        )
        .await;
        match result {
            Ok(()) => {
                report(Progress::NamespaceGone {
                    namespace: namespace.clone(),
                    took: started.elapsed(),
                });
                0
            }
            Err(error) => {
                let remaining = error
                    .downcast_ref::<StillTerminating>()
                    .map(|stuck| stuck.remaining.clone());
                report(Progress::NamespaceFailed {
                    namespace: namespace.clone(),
                    error: format!("{error:#}"),
                    remaining,
                });
                1
            }
        }
    });
    failed += futures::future::join_all(teardowns)
        .await
        .into_iter()
        .sum::<usize>();

    for object in &found.objects {
        match reactor.delete("", object).await {
            Ok(()) => report(Progress::ObjectDeleted(object.clone())),
            Err(error) => {
                failed += 1;
                report(Progress::ObjectFailed {
                    object: object.clone(),
                    error: format!("{error:#}"),
                });
            }
        }
    }
    if !found.operators.is_empty() {
        let warn = |message: String| report(Progress::Warning(message));
        match crate::release::remove(reactor, &found.operators, deadline, interval, &warn).await {
            Ok(crds) => report(Progress::OperatorsRemoved {
                operators: found.operators.clone(),
                crds,
            }),
            Err(error) => {
                report(Progress::OperatorsFailed {
                    operators: found.operators.clone(),
                    error: format!("{error:#}"),
                });
                return failed + 1;
            }
        }
    }
    for name in &found.leases {
        let lease = ResourceRef {
            kind: exclusive::lease_kind(),
            name: name.clone(),
        };
        match reactor.delete(exclusive::NAMESPACE, &lease).await {
            Ok(()) => report(Progress::LeaseDeleted(name.clone())),
            Err(error) => {
                failed += 1;
                report(Progress::ObjectFailed {
                    object: lease,
                    error: format!("{error:#}"),
                });
            }
        }
    }
    failed
}
