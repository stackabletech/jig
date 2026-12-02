//! `exclusive: true`: a case that changes cluster-wide state gets the cluster to itself.
//!
//! Every `jig run` holds a Lease of its own in [`NAMESPACE`] for as long as it runs, and marks it
//! with [`EXCLUSIVE_KEY`] while an exclusive case runs. A run refuses to start while another run's
//! Lease is marked, and an exclusive case refuses to start while any other run's Lease exists.
//!
//! Each side writes its own Lease before it reads the others', so two runs starting at once cannot
//! both miss each other: at worst both refuse.
//!
//! A run that leaves the SDP operators of a failed case installed keeps its Lease, marked with
//! [`OPERATORS_KEY`]. Such a Lease never expires, and no run starts until `jig cleanup` removes the
//! operators and the Lease.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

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

/// Set on a run's Lease that is kept after its run ended, because a failed case left the SDP
/// operators it installed. The value is those operators, as stackablectl names them, comma-separated.
pub const OPERATORS_KEY: &str = "jig.stackable.tech/operators";

/// Set on a run's Lease for as long as it runs when it installed `jig.yaml`'s `operators:` or found
/// them installed. The value is each operator and the version the run needs, `name=version`,
/// comma-separated.
pub const VERSIONS_KEY: &str = "jig.stackable.tech/operator-versions";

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
         changes cluster-wide state, so its combinations run one at a time. Run without --parallel",
        exclusive.join(", "),
    ))
}

/// Another run's Lease, as this run read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherRun {
    pub run_id: String,
    /// The exclusive case it is running, or the one whose operators it kept.
    pub exclusive: Option<String>,
    pub renewed: Option<Timestamp>,
    /// The operators a failed case left installed, when the run ended and kept its Lease.
    pub kept_operators: Vec<String>,
    /// The version of each operator of `jig.yaml`'s `operators:` the run needs.
    pub operator_versions: BTreeMap<String, String>,
}

impl OtherRun {
    fn from_lease(lease: &Value) -> Option<Self> {
        let metadata = lease.get("metadata")?;
        let run_id = metadata
            .get("labels")?
            .get(stamp::PREFIX.to_string() + "run")?
            .as_str()?
            .to_string();
        let annotation = |key: &str| {
            metadata
                .get("annotations")
                .and_then(|annotations| annotations.get(key))
                .and_then(Value::as_str)
        };
        Some(Self {
            run_id,
            exclusive: annotation(EXCLUSIVE_KEY).map(str::to_string),
            renewed: renew_time(lease),
            kept_operators: annotation(OPERATORS_KEY)
                .map(|operators| {
                    operators
                        .split(',')
                        .filter(|operator| !operator.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            operator_versions: annotation(VERSIONS_KEY)
                .map(crate::suite_operators::parse_versions)
                .unwrap_or_default(),
        })
    }

    /// The operators of `lease`, a Lease as listed, when its run kept them.
    pub fn kept_operators_of(lease: &Value) -> Vec<String> {
        Self::from_lease(lease)
            .map(|run| run.kept_operators)
            .unwrap_or_default()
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
    /// Another run ended with the operators of a failed case still installed.
    Kept { run_id: String, case: String },
    /// Another run is in an exclusive case.
    HeldExclusively { run_id: String, case: String },
    /// This exclusive case would share the cluster with other runs.
    OthersRunning { case: String, run_ids: Vec<String> },
    /// Another run needs an operator of `jig.yaml`'s `operators:` at another version.
    OperatorVersion {
        run_id: String,
        operator: String,
        theirs: String,
        ours: String,
    },
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Kept { run_id, case } => write!(
                f,
                "run {run_id} kept the SDP operators its failed case {case} installed, to be \
                 looked at. `jig cleanup --run {run_id}` removes them and its Lease \
                 {NAMESPACE}/{}, and runs start again",
                lease_name(run_id),
            ),
            Self::HeldExclusively { run_id, case } => write!(
                f,
                "run {run_id} is running the exclusive case {case}, which needs the cluster to \
                 itself. Start again once it has ended. If that jig was killed, its Lease \
                 {NAMESPACE}/{} expires {}s after its last renewal",
                lease_name(run_id),
                LEASE_DURATION.as_secs(),
            ),
            Self::OthersRunning { case, run_ids } => write!(
                f,
                "case {case} is exclusive and needs the cluster to itself, but {} {} active on \
                 this cluster. Start again once {} ended",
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
            Self::OperatorVersion {
                run_id,
                operator,
                theirs,
                ours,
            } => write!(
                f,
                "run {run_id} needs {operator}-operator {theirs} and this run needs {ours}. \
                 Start again once it has ended, or run with --operator {operator}={theirs}. If \
                 that jig was killed, its Lease {NAMESPACE}/{} expires {}s after its last renewal",
                lease_name(run_id),
                LEASE_DURATION.as_secs(),
            ),
        }
    }
}

/// Why a run, or its exclusive `case`, cannot share the cluster with the `live` runs. `versions`
/// are the operator versions the run needs, and only [`RunLease::acquire_with_operators`] passes
/// any: a run already going has installed them.
fn conflict(
    live: Vec<OtherRun>,
    case: Option<&str>,
    versions: &BTreeMap<String, String>,
) -> Option<Conflict> {
    if let Some(kept) = live.iter().find(|other| !other.kept_operators.is_empty()) {
        return Some(Conflict::Kept {
            run_id: kept.run_id.clone(),
            case: kept.exclusive.clone().unwrap_or_default(),
        });
    }
    if let Some(holder) = live.iter().find(|other| other.exclusive.is_some()) {
        return Some(Conflict::HeldExclusively {
            run_id: holder.run_id.clone(),
            case: holder.exclusive.clone().unwrap_or_default(),
        });
    }
    for other in &live {
        for (operator, ours) in versions {
            if let Some(theirs) = other.operator_versions.get(operator)
                && theirs != ours
            {
                return Some(Conflict::OperatorVersion {
                    run_id: other.run_id.clone(),
                    operator: operator.clone(),
                    theirs: theirs.clone(),
                    ours: ours.clone(),
                });
            }
        }
    }
    match case {
        Some(case) if !live.is_empty() => Some(Conflict::OthersRunning {
            case: case.to_string(),
            run_ids: live.into_iter().map(|other| other.run_id).collect(),
        }),
        _ => None,
    }
}

/// What a run's Lease says, and what its renewals found.
struct LeaseState {
    /// The exclusive case running, if one is.
    exclusive: Option<String>,
    /// The operators a failed case left installed. Once set, the Lease stays marked and is not
    /// deleted.
    kept_operators: Vec<String>,
    /// See [`VERSIONS_KEY`].
    operator_versions: BTreeMap<String, String>,
    /// The last write that succeeded.
    written: Timestamp,
    /// How long the Lease went without a renewal while the exclusive case ran, when that was long
    /// enough for another run to take it over.
    lapsed: Option<SignedDuration>,
    /// A renewal found the Lease deleted. `jig cleanup --all` does that, and so does a run on a
    /// machine whose clock runs far enough ahead to judge a live Lease expired. Either way another
    /// run may have shared the cluster since, which this run's own clock cannot show.
    deleted: bool,
}

/// What a renewal found.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Renewal {
    /// How long the Lease had gone without one, when that was long enough for another run to take
    /// it over.
    pub gap: Option<SignedDuration>,
    /// Whether the Lease had been deleted, and was written again.
    pub deleted: bool,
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
    /// Held across each write so a renewal cannot write an older state over a newer one.
    state: tokio::sync::Mutex<LeaseState>,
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
        Self::acquire_with_operators(reactor, run_id, exclusive_case, &BTreeMap::new()).await
    }

    /// [`RunLease::acquire`] for a run that needs `operator_versions`, which the Lease records.
    /// Also refuses when a live Lease records another version of one of them.
    pub async fn acquire_with_operators(
        reactor: Arc<dyn Reactor>,
        run_id: &str,
        exclusive_case: Option<&str>,
        operator_versions: &BTreeMap<String, String>,
    ) -> Result<std::result::Result<(Self, Acquired), Conflict>> {
        let acquired = Timestamp::now();
        let lease = Self {
            reactor,
            run_id: run_id.to_string(),
            acquired,
            state: tokio::sync::Mutex::new(LeaseState {
                exclusive: exclusive_case.map(str::to_string),
                kept_operators: Vec::new(),
                operator_versions: operator_versions.clone(),
                written: acquired,
                lapsed: None,
                deleted: false,
            }),
        };
        {
            let mut state = lease.state.lock().await;
            lease.write(&mut state).await?;
        }

        let (live, taken_over) = match lease.others(true).await {
            Ok(found) => found,
            Err(error) => {
                lease.release().await;
                return Err(error);
            }
        };
        if let Some(conflict) = conflict(live, exclusive_case, operator_versions) {
            lease.release().await;
            return Ok(Err(conflict));
        }
        Ok(Ok((lease, Acquired { taken_over })))
    }

    /// Marks this run's Lease for `case`, then refuses when any other run's live Lease exists, and
    /// unmarks it again. A no-op when the Lease is already marked for `case`.
    pub async fn begin_exclusive(&self, case: &str) -> Result<std::result::Result<(), Conflict>> {
        let mut state = self.state.lock().await;
        state.lapsed = None;
        // A kept Lease keeps every other run out already, and names the case that failed.
        if state.exclusive.as_deref() == Some(case) || !state.kept_operators.is_empty() {
            return Ok(Ok(()));
        }
        let before = state.exclusive.replace(case.to_string());
        self.write(&mut state).await?;
        let (live, _) = self.others(false).await?;
        let Some(conflict) = conflict(live, Some(case), &BTreeMap::new()) else {
            return Ok(Ok(()));
        };
        // Held while the others are read, so a renewal cannot mark it again in between.
        state.exclusive = before;
        self.write(&mut state).await?;
        Ok(Err(conflict))
    }

    /// Unmarks this run's Lease, unless it keeps the operators of a failed case. When the write
    /// fails, the next renewal unmarks it.
    pub async fn end_exclusive(&self) -> Result<()> {
        let mut state = self.state.lock().await;
        if !state.kept_operators.is_empty() || state.exclusive.take().is_none() {
            return Ok(());
        }
        self.write(&mut state).await
    }

    /// Marks this run's Lease with the operators `case` left installed, so that it outlives the run
    /// and every other run refuses to start until `jig cleanup` removes both.
    pub async fn keep(&self, case: &str, operators: &[String]) -> Result<()> {
        let mut state = self.state.lock().await;
        state.exclusive = Some(case.to_string());
        state.kept_operators = operators.to_vec();
        self.write(&mut state).await
    }

    /// Why the result of the exclusive case running now cannot be trusted: the Lease went
    /// [`LEASE_DURATION`] without a renewal while it ran, so another run may have taken it over and
    /// shared the cluster. `None` when the renewals kept up.
    pub async fn lapsed(&self) -> Option<String> {
        let state = self.state.lock().await;
        let lapsed = state
            .lapsed
            .or_else(|| lapse(state.written, Timestamp::now()))?;
        Some(format!(
            "the Lease {NAMESPACE}/{} of exclusive case {} went {}s without a renewal, so another \
             run may have taken it over and shared the cluster with the case. Repeat it",
            lease_name(&self.run_id),
            state.exclusive.as_deref().unwrap_or_default(),
            lapsed.as_secs(),
        ))
    }

    /// Why this run has to stop: a renewal found its Lease deleted, so another run may have shared
    /// the cluster with it. `None` while the Lease stayed in place.
    pub async fn deleted(&self) -> Option<String> {
        if !self.state.lock().await.deleted {
            return None;
        }
        Some(format!(
            "the Lease {NAMESPACE}/{} was deleted while this run held it, by `jig cleanup --all` \
             or by a run on a machine whose clock runs ahead and judged it expired, so another \
             run may have shared the cluster with this one. Repeat the run",
            lease_name(&self.run_id),
        ))
    }

    /// Writes the Lease again with a new renew time, and recreates it when something deleted it,
    /// since the run is still going.
    pub async fn renew(&self) -> Result<Renewal> {
        let mut state = self.state.lock().await;
        let gap = lapse(state.written, Timestamp::now());
        let deleted = !self.exists().await?;
        self.write(&mut state).await?;
        if state.exclusive.is_some() && gap.is_some() {
            state.lapsed = gap;
        }
        state.deleted |= deleted;
        Ok(Renewal { gap, deleted })
    }

    /// Whether this run's Lease is on the cluster. Listed by the run's label rather than read by
    /// name, so that a Lease that is gone is an answer and not an error.
    async fn exists(&self) -> Result<bool> {
        let selector = format!("{}run={}", stamp::PREFIX, self.run_id);
        let leases = self
            .reactor
            .list(NAMESPACE, API_VERSION, KIND, Some(&selector))
            .await
            .with_context(|| {
                format!(
                    "failed to read the Lease {NAMESPACE}/{}",
                    lease_name(&self.run_id)
                )
            })?;
        let name = lease_name(&self.run_id);
        Ok(leases.iter().any(|lease| {
            lease
                .get("metadata")
                .and_then(|m| m.get("name"))
                .and_then(Value::as_str)
                == Some(name.as_str())
        }))
    }

    /// Renews every [`RENEW_EVERY`] until the returned task is aborted, printing a warning for a
    /// renewal that fails, and for one that succeeds after the Lease had expired.
    pub fn keep_renewed(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let lease = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(RENEW_EVERY);
            // The first tick is immediate, and the Lease was just written.
            ticks.tick().await;
            loop {
                ticks.tick().await;
                match lease.renew().await {
                    Ok(Renewal {
                        gap: None,
                        deleted: false,
                    }) => {}
                    Ok(Renewal { deleted: true, .. }) => errln!(
                        "warning: the Lease {NAMESPACE}/{} had been deleted and was written again. \
                         Another run may have shared the cluster with this one since, so the run \
                         stops once the case running now has ended",
                        lease_name(&lease.run_id),
                    ),
                    Ok(Renewal { gap: Some(gap), .. }) => errln!(
                        "warning: the Lease {NAMESPACE}/{} went {}s without a renewal, so another \
                         run may have taken it over and shared the cluster with this one since",
                        lease_name(&lease.run_id),
                        gap.as_secs()
                    ),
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

    /// Deletes this run's Lease, unless it keeps the operators of a failed case. A failure is
    /// printed rather than returned: the Lease expires by itself after [`LEASE_DURATION`].
    pub async fn release(&self) {
        if !self.state.lock().await.kept_operators.is_empty() {
            return;
        }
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

    /// Writes `state` as the Lease, with a new renew time, and records when.
    async fn write(&self, state: &mut LeaseState) -> Result<()> {
        let mut annotations = serde_json::Map::new();
        if let Some(case) = &state.exclusive {
            annotations.insert(EXCLUSIVE_KEY.to_string(), case.as_str().into());
        }
        if !state.kept_operators.is_empty() {
            annotations.insert(
                OPERATORS_KEY.to_string(),
                state.kept_operators.join(",").into(),
            );
        }
        if !state.operator_versions.is_empty() {
            annotations.insert(
                VERSIONS_KEY.to_string(),
                crate::suite_operators::format_versions(&state.operator_versions).into(),
            );
        }
        let now = Timestamp::now();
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
                "renewTime": micro_time(now),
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
            })?;
        state.written = now;
        Ok(())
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
            // A kept Lease is not renewed, and stands until `jig cleanup` deletes it.
            if !other.kept_operators.is_empty() || !expired(lease, now) {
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

/// How long a Lease last written at `written` has gone without a renewal at `now`, when that is
/// long enough for another run to have taken it over.
pub fn lapse(written: Timestamp, now: Timestamp) -> Option<SignedDuration> {
    let gap = now.duration_since(written);
    (gap >= SignedDuration::from_secs(LEASE_DURATION.as_secs().cast_signed())).then_some(gap)
}
