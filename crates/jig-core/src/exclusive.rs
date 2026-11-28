//! `exclusive: true`: a case that changes cluster-wide state gets the cluster to itself.
//!
//! Every `jig run` holds a Lease of its own in [`NAMESPACE`] for as long as it runs, and marks it
//! with [`EXCLUSIVE_KEY`] while an exclusive case runs. A run refuses to start while another run's
//! Lease is marked, and an exclusive case refuses to start while any other run's Lease exists.
//!
//! Each side writes its own Lease before it reads the others', so two runs starting at once cannot
//! both miss each other: at worst both refuse.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result};
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use yaml_serde::Value;

use crate::{
    errln,
    reactor::{KindRef, Reactor, ResourceRef},
    stamp,
};

/// Where every run's Lease lives. It exists on every cluster, so no run has to create a namespace
/// that a later `jig cleanup` or a run's teardown could delete under another run.
pub const NAMESPACE: &str = "kube-system";

/// How long a Lease that is not renewed keeps other runs out. A jig killed without its teardown
/// blocks the cluster for at most this long.
pub const LEASE_DURATION: Duration = Duration::from_mins(1);

/// Four renewals per [`LEASE_DURATION`], so three can fail before another run takes the Lease over.
pub const RENEW_EVERY: Duration = Duration::from_secs(15);

/// Set on a run's Lease while one of its exclusive cases runs. The value is the case.
pub const EXCLUSIVE_KEY: &str = "jig.stackable.tech/exclusive";

const API_VERSION: &str = "coordination.k8s.io/v1";
const KIND: &str = "Lease";

pub fn lease_name(run_id: &str) -> String {
    format!("jig-run-{run_id}")
}

pub fn lease_kind() -> KindRef {
    KindRef::new(API_VERSION, KIND)
}

/// Why `--parallel` cannot be used, or `None` when it can. `exclusive` names the selected cases
/// that are exclusive.
pub fn parallel_refusal(exclusive: &[String], parallel: usize) -> Option<String> {
    if parallel <= 1 || exclusive.is_empty() {
        return None;
    }
    let (cases, they) = if exclusive.len() == 1 {
        ("case", "it is")
    } else {
        ("cases", "they are")
    };
    Some(format!(
        "--parallel {parallel} cannot run {cases} {} because {they} exclusive: an exclusive case \
         changes cluster-wide state, so its combinations run one at a time; run without --parallel",
        exclusive.join(", "),
    ))
}

/// Another run's Lease, as this run read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherRun {
    pub run_id: String,
    /// The exclusive case it is running.
    pub exclusive: Option<String>,
    pub renewed: Option<Timestamp>,
}

impl OtherRun {
    fn from_lease(lease: &Value) -> Option<Self> {
        let metadata = lease.get("metadata")?;
        let run_id = metadata
            .get("labels")?
            .get(stamp::PREFIX.to_string() + "run")?
            .as_str()?
            .to_string();
        let exclusive = metadata
            .get("annotations")
            .and_then(|annotations| annotations.get(EXCLUSIVE_KEY))
            .and_then(Value::as_str)
            .map(str::to_string);
        Some(Self {
            run_id,
            exclusive,
            renewed: renew_time(lease),
        })
    }
}

/// A Lease that was not renewed for [`LEASE_DURATION`] belongs to a jig that was killed. One
/// without a renew time counts as expired, since every run writes one.
fn expired(lease: &Value, now: Timestamp) -> bool {
    let seconds = lease
        .get("spec")
        .and_then(|spec| spec.get("leaseDurationSeconds"))
        .and_then(Value::as_i64)
        .unwrap_or(LEASE_DURATION.as_secs().cast_signed());
    renew_time(lease).is_none_or(|renewed| renewed + SignedDuration::from_secs(seconds) <= now)
}

fn renew_time(lease: &Value) -> Option<Timestamp> {
    lease.get("spec")?.get("renewTime")?.as_str()?.parse().ok()
}

/// Why a run or one of its cases may not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conflict {
    /// Another run is in an exclusive case.
    HeldExclusively { run_id: String, case: String },
    /// This exclusive case would share the cluster with other runs.
    OthersRunning { case: String, run_ids: Vec<String> },
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HeldExclusively { run_id, case } => write!(
                f,
                "run {run_id} is running the exclusive case {case}, which needs the cluster to \
                 itself; start again once it has ended. If that jig was killed, its Lease \
                 {NAMESPACE}/{} expires {}s after its last renewal",
                lease_name(run_id),
                LEASE_DURATION.as_secs(),
            ),
            Self::OthersRunning { case, run_ids } => write!(
                f,
                "case {case} is exclusive and needs the cluster to itself, but {} {} active on \
                 this cluster; start again once {} ended",
                if run_ids.len() == 1 { "run" } else { "runs" },
                if run_ids.len() == 1 {
                    format!("{} is", run_ids[0])
                } else {
                    format!("{} are", run_ids.join(", "))
                },
                if run_ids.len() == 1 {
                    "it has"
                } else {
                    "they have"
                },
            ),
        }
    }
}

/// What [`RunLease::acquire`] found besides a conflict.
#[derive(Debug, Default)]
pub struct Acquired {
    /// Expired Leases of other runs, deleted. Their runs may have left namespaces behind.
    pub taken_over: Vec<OtherRun>,
}

/// This run's Lease.
pub struct RunLease {
    reactor: Arc<dyn Reactor>,
    run_id: String,
    acquired: Timestamp,
    /// The exclusive case running, if one is. Held across each write so a renewal cannot write an
    /// older state over a newer one.
    exclusive: tokio::sync::Mutex<Option<String>>,
}

impl RunLease {
    /// Writes this run's Lease, marked for `exclusive_case` when the run starts with one, then
    /// reads every other run's. Deletes those that expired, and refuses when a live one is
    /// exclusive, or when `exclusive_case` is given and any live one exists. A refused run's Lease
    /// is deleted again.
    pub async fn acquire(
        reactor: Arc<dyn Reactor>,
        run_id: &str,
        exclusive_case: Option<&str>,
    ) -> Result<std::result::Result<(Self, Acquired), Conflict>> {
        let lease = Self {
            reactor,
            run_id: run_id.to_string(),
            acquired: Timestamp::now(),
            exclusive: tokio::sync::Mutex::new(exclusive_case.map(str::to_string)),
        };
        {
            let exclusive = lease.exclusive.lock().await;
            lease.write(exclusive.as_deref()).await?;
        }

        let (live, taken_over) = match lease.others(true).await {
            Ok(found) => found,
            Err(error) => {
                lease.release().await;
                return Err(error);
            }
        };
        let conflict = if let Some(holder) = live.iter().find(|other| other.exclusive.is_some()) {
            Some(Conflict::HeldExclusively {
                run_id: holder.run_id.clone(),
                case: holder.exclusive.clone().unwrap_or_default(),
            })
        } else if let Some(case) = exclusive_case
            && !live.is_empty()
        {
            Some(Conflict::OthersRunning {
                case: case.to_string(),
                run_ids: live.into_iter().map(|other| other.run_id).collect(),
            })
        } else {
            None
        };
        if let Some(conflict) = conflict {
            lease.release().await;
            return Ok(Err(conflict));
        }
        Ok(Ok((lease, Acquired { taken_over })))
    }

    /// Marks this run's Lease for `case`, then refuses when any other run's live Lease exists, and
    /// unmarks it again. A no-op when the Lease is already marked for `case`.
    pub async fn begin_exclusive(&self, case: &str) -> Result<std::result::Result<(), Conflict>> {
        let mut exclusive = self.exclusive.lock().await;
        if exclusive.as_deref() == Some(case) {
            return Ok(Ok(()));
        }
        self.write(Some(case)).await?;
        *exclusive = Some(case.to_string());
        let (live, _) = self.others(false).await?;
        if live.is_empty() {
            return Ok(Ok(()));
        }
        // Held while the others are read, so a renewal cannot mark it again in between.
        self.write(None).await?;
        *exclusive = None;
        Ok(Err(Conflict::OthersRunning {
            case: case.to_string(),
            run_ids: live.into_iter().map(|other| other.run_id).collect(),
        }))
    }

    /// Unmarks this run's Lease. When the write fails, the next renewal unmarks it.
    pub async fn end_exclusive(&self) -> Result<()> {
        let mut exclusive = self.exclusive.lock().await;
        if exclusive.take().is_none() {
            return Ok(());
        }
        self.write(None).await
    }

    /// Writes the Lease again with a new renew time. Recreates it when something deleted it, such
    /// as `jig cleanup --all`, since the run is still going.
    pub async fn renew(&self) -> Result<()> {
        let exclusive = self.exclusive.lock().await;
        self.write(exclusive.as_deref()).await
    }

    /// Renews every [`RENEW_EVERY`] until the returned task is aborted, printing a warning for a
    /// renewal that fails, and for one that succeeds after the Lease had expired.
    pub fn keep_renewed(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let lease = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(RENEW_EVERY);
            // The first tick is immediate, and the Lease was just written.
            ticks.tick().await;
            // Wall-clock time, as other runs judge expiry by it, and a monotonic clock stops while
            // the machine is suspended.
            let mut renewed = Timestamp::now();
            loop {
                ticks.tick().await;
                match lease.renew().await {
                    Ok(()) => {
                        let gap = Timestamp::now().duration_since(renewed);
                        if gap >= SignedDuration::from_secs(LEASE_DURATION.as_secs().cast_signed())
                        {
                            errln!(
                                "warning: the Lease {NAMESPACE}/{} went {}s without a renewal, so \
                                 another run may have taken it over and shared the cluster with \
                                 this one since",
                                lease_name(&lease.run_id),
                                gap.as_secs()
                            );
                        }
                        renewed = Timestamp::now();
                    }
                    Err(error) => errln!(
                        "warning: could not renew the Lease {NAMESPACE}/{}, which another run \
                         treats as expired {}s after the last renewal: {error:#}",
                        lease_name(&lease.run_id),
                        LEASE_DURATION.as_secs()
                    ),
                }
            }
        })
    }

    /// Deletes this run's Lease. A failure is printed rather than returned: the Lease expires by
    /// itself after [`LEASE_DURATION`].
    pub async fn release(&self) {
        if let Err(error) = self.reactor.delete(NAMESPACE, &self.resource()).await {
            errln!(
                "warning: could not delete the Lease {NAMESPACE}/{}, which keeps other runs out \
                 for up to {}s: {error:#}",
                lease_name(&self.run_id),
                LEASE_DURATION.as_secs()
            );
        }
    }

    fn resource(&self) -> ResourceRef {
        ResourceRef {
            kind: lease_kind(),
            name: lease_name(&self.run_id),
        }
    }

    async fn write(&self, exclusive: Option<&str>) -> Result<()> {
        let mut annotations = serde_json::Map::new();
        if let Some(case) = exclusive {
            annotations.insert(EXCLUSIVE_KEY.to_string(), case.into());
        }
        let lease = serde_json::json!({
            "apiVersion": API_VERSION,
            "kind": KIND,
            "metadata": {
                "name": lease_name(&self.run_id),
                "namespace": NAMESPACE,
                "labels": {
                    stamp::MANAGED_BY_KEY: stamp::MANAGED_BY_VALUE,
                    stamp::PREFIX.to_string() + "run": self.run_id,
                },
                "annotations": annotations,
            },
            "spec": {
                "holderIdentity": self.run_id,
                "leaseDurationSeconds": LEASE_DURATION.as_secs(),
                "acquireTime": micro_time(self.acquired),
                "renewTime": micro_time(Timestamp::now()),
            },
        });
        let lease: Value = yaml_serde::to_value(lease).context("failed to build the Lease")?;
        self.reactor
            .apply(NAMESPACE, &lease)
            .await
            .with_context(|| {
                format!(
                    "failed to write the Lease {NAMESPACE}/{}",
                    lease_name(&self.run_id)
                )
            })
    }

    /// The other runs' live Leases, and, when `delete_expired` is set, those that had expired, each
    /// deleted.
    async fn others(&self, delete_expired: bool) -> Result<(Vec<OtherRun>, Vec<OtherRun>)> {
        let selector = format!("{}={}", stamp::MANAGED_BY_KEY, stamp::MANAGED_BY_VALUE);
        let leases = self
            .reactor
            .list(NAMESPACE, API_VERSION, KIND, Some(&selector))
            .await
            .with_context(|| format!("failed to read the jig Leases in {NAMESPACE}"))?;
        let now = Timestamp::now();
        let mut live = Vec::new();
        let mut taken_over = Vec::new();
        for lease in &leases {
            let Some(other) = OtherRun::from_lease(lease) else {
                continue;
            };
            if other.run_id == self.run_id {
                continue;
            }
            if !expired(lease, now) {
                live.push(other);
            } else if delete_expired {
                let resource = ResourceRef {
                    kind: lease_kind(),
                    name: lease_name(&other.run_id),
                };
                self.reactor
                    .delete(NAMESPACE, &resource)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to delete the expired Lease {NAMESPACE}/{}",
                            resource.name
                        )
                    })?;
                taken_over.push(other);
            }
        }
        Ok((live, taken_over))
    }
}

/// A Lease's `MicroTime`, which the API server refuses without the fraction.
fn micro_time(time: Timestamp) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}
