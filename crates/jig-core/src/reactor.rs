//! The seam between jig's logic and Kubernetes.
//!
//! [`Reactor`] is every cluster call jig makes, so the executor can be tested against
//! [`MockReactor`]. Anything added here is something the mock must imitate faithfully, or the
//! tests start lying.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use async_trait::async_trait;
use yaml_serde::Value;

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// What a command run by `run_command` reads on stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stdin {
    /// Nothing: the first read sees end of file.
    Closed,
    /// Written in full, then closed.
    Text(String),
    /// A pipe nothing is written to, held until the command exits or jig lets go of it. A read
    /// blocks until then, so end of file tells the command that jig has stopped waiting for it.
    HeldOpen,
}

/// How long a command has between SIGTERM at its deadline and SIGKILL, for an EXIT trap to clean
/// up. Under the signal handler's exit grace, so a teardown command's grace cannot be cut off.
pub const TERM_GRACE: Duration = Duration::from_secs(5);

/// The API server answered an apply or a patch with a failure `Status`: schema validation, a CEL
/// rule, an admission webhook, or a webhook it could not call.
///
/// Distinct from a request that got no answer, so a `rejected:` step can tell the API server's
/// verdict from a failure to ask it.
#[derive(Debug, Clone)]
pub struct Refused {
    /// What was being done, such as `failed to apply KafkaTopic/orders`.
    pub request: String,
    pub code: u16,
    pub reason: String,
    pub message: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.message.is_empty() {
            write!(f, "{}: {}", self.request, self.message)
        } else if !self.reason.is_empty() {
            write!(f, "{}: {}", self.request, self.reason)
        } else {
            write!(f, "{}: HTTP {}", self.request, self.code)
        }
    }
}

impl std::error::Error for Refused {}

/// Whether `error`, or any error it wraps, is the API server answering 403: this identity may not
/// make the request.
pub fn is_forbidden(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<Refused>()
            .is_some_and(|r| r.code == 403)
    })
}

/// A command `run_command` ended at its deadline, before it exited.
///
/// Its whole process group is terminated by then. `stdout` and `stderr` are what it had written
/// when it was ended, including during [`TERM_GRACE`]. `ran_for` stops at the deadline.
#[derive(Debug, Clone)]
pub struct CommandCutOff {
    pub ran_for: Duration,
    pub stdout: String,
    pub stderr: String,
    /// It was still running [`TERM_GRACE`] after SIGTERM, and SIGKILL ended it.
    pub killed: bool,
}

impl std::fmt::Display for CommandCutOff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "was still running at the deadline, which ended it after {:.1}s",
            self.ran_for.as_secs_f64()
        )?;
        if self.killed {
            write!(
                f,
                "; it ignored SIGTERM and was killed {}s later",
                TERM_GRACE.as_secs()
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for CommandCutOff {}

/// A resource kind, without a specific object.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KindRef {
    pub api_version: String,
    pub kind: String,
}

impl KindRef {
    pub fn new(api_version: &str, kind: &str) -> Self {
        Self {
            api_version: api_version.to_string(),
            kind: kind.to_string(),
        }
    }
}

impl std::fmt::Display for KindRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.api_version, self.kind)
    }
}

/// A specific object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceRef {
    pub kind: KindRef,
    pub name: String,
}

impl std::fmt::Display for ResourceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.kind.kind, self.name)
    }
}

/// A Kubernetes Event, reduced to what is worth printing when something failed.
///
/// Captured before teardown, because deleting the namespace destroys them.
/// Wraps an argument so a space or a quote in a value cannot become shell syntax.
///
/// Every interpolation into a `run_command` line must go through here.
pub(crate) fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterEvent {
    /// `Warning` or `Normal`.
    pub event_type: String,
    /// e.g. `Failed`, `BackOff`, `FailedScheduling`.
    pub reason: String,
    /// `Kind/name` of the object the event is about.
    pub object: String,
    pub message: String,
    /// How many times this event has repeated. Kubernetes coalesces, so a count of 40 is a signal in
    /// itself.
    pub count: i32,
    /// How long ago this last occurred. `None` when the event carries no usable timestamp at all,
    /// which is treated as stale — an undatable complaint cannot be shown to be current.
    pub age: Option<Duration>,
}

/// A condition the namespace controller reports as true on a namespace it is deleting.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NamespaceCondition {
    /// e.g. `NamespaceDeletionDiscoveryFailure`, `NamespaceFinalizersRemaining`.
    pub condition: String,
    pub message: String,
}

/// An object still in a namespace that is being deleted.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RemainingObject {
    pub kind: String,
    pub name: String,
    /// What has to be removed before the object goes. A finalizer nobody removes holds the
    /// namespace for good.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub finalizers: Vec<String>,
    /// RFC 3339. `None` when nothing has deleted the object yet, which in a terminating namespace
    /// means the namespace controller stopped before it reached it.
    pub deletion_timestamp: Option<String>,
}

/// What is left in a namespace that is being deleted, as far as it could be listed.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Remaining {
    /// Those with finalizers first, then by kind and name. May be cut short of `total`.
    pub objects: Vec<RemainingObject>,
    /// How many objects were found, including those cut from `objects`.
    pub total: usize,
    /// What could not be listed, such as a kind whose API group fails. Something of that kind may
    /// be left too.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

/// What [`Reactor::labelled_cluster_objects`] found, sorted by kind and name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelledObjects {
    pub objects: Vec<LabelledObject>,
    /// What could not be listed. Something matching the selector may be there too.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelledObject {
    pub object: ResourceRef,
    /// Whether a Namespace is among its ownerReferences, as on every cluster-scoped object a run
    /// owns.
    pub owned_by_namespace: bool,
}

/// The pods in a namespace, from one list, so the two views cannot disagree about a pod.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PodStates {
    /// Pods that are not Ready, and why.
    pub unready: Vec<PodTrouble>,
    /// How long ago each Ready pod became Ready, by pod name, read off its `Ready` condition's
    /// `lastTransitionTime`. A pod without that timestamp is left out.
    pub ready_for: HashMap<String, Duration>,
    /// Each image a container or init container runs, as its status names it, to the `imageID`s
    /// the kubelet resolved it to. More than one means a tag moved while the pods were started. A
    /// container that has not pulled its image has no `imageID` and is left out.
    pub images: BTreeMap<String, BTreeSet<String>>,
}

/// A pod that is not Ready, and the container status that says why.
///
/// The counterpart to `ClusterEvent`: an event is history and goes stale, this is state and does
/// not. A pod wedged in ImagePullBackOff stops producing events but still appears here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodTrouble {
    pub pod: String,
    pub container: String,
    /// e.g. `ImagePullBackOff`, `CrashLoopBackOff`, `CreateContainerConfigError`, `Running` for a
    /// container that has restarted and is not ready, or for a pod that was never scheduled, the
    /// scheduler's reason such as `Unschedulable`, else the phase.
    pub reason: String,
    pub message: String,
    /// The instance whose log says why the container stopped: the current one when it has
    /// terminated, else the one before it when that has. `None` for a container that has never
    /// stopped.
    pub exited: Option<Instance>,
}

/// One instance of a container, for reading its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instance {
    Current,
    /// The one before the current, which the kubelet keeps only while the current one is running
    /// or waiting.
    Previous,
}

impl PodTrouble {
    /// Whether the registry answered that this container's image does not exist.
    ///
    /// containerd says `not found` with the gRPC code `NotFound`, CRI-O says `manifest unknown`.
    /// A refused credential, a rate limit, an unresolvable host or a dropped connection is the
    /// registry or the network not answering, which says nothing about the image and often clears
    /// within a minute, so none of them counts.
    pub fn image_does_not_exist(&self) -> bool {
        matches!(self.reason.as_str(), "ErrImagePull" | "ImagePullBackOff")
            && (self.message.contains("code = NotFound")
                || self.message.contains(": not found")
                || self.message.contains("manifest unknown"))
    }
}

impl std::fmt::Display for PodTrouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pod/{} ({}) {}", self.pod, self.container, self.reason)?;
        if !self.message.is_empty() {
            write!(f, ": {}", one_line(&self.message))?;
        }
        Ok(())
    }
}

/// `message` with its lines joined by ` / `. A readiness probe's message is its command's output,
/// which spans lines, and a line break would leave the rest at column 0 under an indented block.
fn one_line(message: &str) -> String {
    message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}

impl std::fmt::Display for ClusterEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {}: {}",
            self.object,
            self.reason,
            one_line(&self.message)
        )?;
        if self.count > 1 {
            write!(f, " (x{})", self.count)?;
        }
        Ok(())
    }
}

/// What [`Reactor::as_service_account`] hands back. No `Debug`, which would print the token.
pub struct ServiceAccountClient {
    /// Never printed: whoever holds it acts as the ServiceAccount until it expires.
    pub token: String,
    /// How long the token is valid from now, which the API server may have made shorter than
    /// asked for.
    pub valid_for: Duration,
    /// Makes every request with `token`, and gives every command it runs a kubeconfig holding the
    /// token as `KUBECONFIG`, which exists for as long as this reactor does.
    pub reactor: Arc<dyn Reactor>,
}

/// Whether to wait out an object's termination grace period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteGrace {
    Default,
    /// `--grace-period=0 --force`. Only safe once nothing can recreate the object.
    Force,
}

/// Whether a kind lives in a namespace or cluster-wide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceScope {
    Namespaced,
    Cluster,
}

/// Why the API server did not serve `/version`.
#[derive(Debug)]
pub struct ProbeFailure {
    pub kind: ProbeFailureKind,
    /// Names the server and the cause.
    pub error: anyhow::Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFailureKind {
    /// No connection, or no response in time: the one kind a retry can fix.
    NoAnswer,
    /// It answered 401 or 403.
    CredentialRejected,
    /// No request was sent, because the kubeconfig's exec plugin or token file did not produce a
    /// credential.
    CredentialUnavailable,
    /// The TLS handshake failed on the server's certificate: an unknown CA, expired, or not valid
    /// for the server's name.
    CertificateNotTrusted,
}

#[async_trait]
pub trait Reactor: Send + Sync {
    /// Create or update one object, as `kubectl apply` would.
    ///
    /// The object carries its own kind, so no kind is compiled in.
    async fn apply(&self, namespace: &str, resource: &Value) -> Result<()>;

    /// Send `resource` as a JSON merge patch to the object it names. Fails if that object does not
    /// exist — a patch changes something, and creating it instead would hide a typo in the name.
    async fn patch(&self, namespace: &str, resource: &Value) -> Result<()>;
    /// `patch` sent to the status subresource, which writes `status` and drops every other field.
    /// Fails as `patch` does, and when the kind has no status subresource.
    async fn patch_status(&self, namespace: &str, resource: &Value) -> Result<()>;

    async fn get(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<Value>;

    /// Whether a kind is namespaced or cluster-scoped, from the cluster's own discovery.
    ///
    /// Fails when the cluster does not serve the kind.
    async fn scope_of(&self, api_version: &str, kind: &str) -> Result<ResourceScope>;

    /// Whether the cluster serves this kind at this apiVersion at all.
    ///
    /// `false` only when discovery answers that the group/version or the kind does not exist. Any
    /// other failure, such as a refused or unanswered discovery request, is an error, because it says
    /// nothing about whether the CRD is installed.
    async fn serves(&self, api_version: &str, kind: &str) -> Result<bool>;

    /// Create the test namespace, carrying the labels that identify the run it belongs to, and
    /// return its UID.
    ///
    /// The labels are passed in, not built here, so they agree with the ones on every other
    /// object. The UID is what a cluster-scoped object's ownerReference points back to, so the
    /// object is collected when the namespace is deleted.
    async fn create_namespace(&self, name: &str, labels: &[(String, String)]) -> Result<String>;
    /// Delete the namespace. A namespace that is already gone is success, not an error — teardown
    /// runs after a failure that may have removed it.
    async fn delete_namespace(&self, name: &str) -> Result<()>;

    /// A token for the ServiceAccount `name` in `namespace` from the TokenRequest API, and a
    /// reactor acting with it on the same cluster.
    ///
    /// The token is valid for `lifetime`, unless the API server shortens it. Fails when the
    /// ServiceAccount does not exist or this identity may not create tokens for it.
    async fn as_service_account(
        &self,
        namespace: &str,
        name: &str,
        lifetime: Duration,
    ) -> Result<ServiceAccountClient>;

    /// Run a shell command with `cwd` as its working directory.
    ///
    /// `cwd` is a parameter and never inherited from jig's own process, so `./check.sh` resolves
    /// against the case directory.
    ///
    /// A command still running at `deadline` is ended and fails with [`CommandCutOff`]. With no
    /// deadline it runs until it exits, unless the caller drops the future, which ends it too but
    /// loses its output.
    async fn run_command(
        &self,
        command: &str,
        cwd: &Path,
        stdin: Stdin,
        deadline: Option<Instant>,
    ) -> Result<CommandOutput>;

    /// [`Self::run_command`] for teardown, in `.` with stdin closed. The first Ctrl+C leaves it
    /// running until `deadline`, where it ends a test's command at once, and teardown runs after
    /// that Ctrl+C.
    async fn run_teardown_command(&self, command: &str, deadline: Instant)
    -> Result<CommandOutput>;

    /// Deletable, namespaced kinds whose API group ends with `group_suffix`. Lets teardown find
    /// every Stackable CR without hardcoding product names.
    async fn discover_kinds(&self, group_suffix: &str) -> Result<Vec<KindRef>>;

    /// Names of objects of `kind` in the namespace, optionally filtered by a label selector.
    async fn list_names(
        &self,
        namespace: &str,
        kind: &KindRef,
        label_selector: Option<&str>,
    ) -> Result<Vec<String>>;

    /// Names of objects of `kind` in the namespace that carry no `ownerReferences`, so nothing
    /// recreates them once they are deleted and no garbage collection removes them.
    async fn unowned_names(&self, namespace: &str, kind: &KindRef) -> Result<Vec<String>>;

    /// Every object of a kind in the namespace, whole, as `get` returns one. `label_selector` is
    /// `key=value` or a bare `key` for its presence, joined by commas. An empty namespace lists every
    /// namespace.
    async fn list(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        label_selector: Option<&str>,
    ) -> Result<Vec<Value>>;

    /// Delete every object of `kind` in the namespace, optionally filtered by a label selector.
    async fn delete_collection(
        &self,
        namespace: &str,
        kind: &KindRef,
        label_selector: Option<&str>,
        grace: DeleteGrace,
    ) -> Result<()>;

    /// Whether a resource exists. Distinct from `get` so an absent assertion cannot mistake an API
    /// failure for "it is gone".
    async fn resource_exists(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<bool>;

    /// Uninstall a helm release. Absent releases are not an error, for the same reason `delete` is
    /// forgiving: teardown races whatever else is removing things.
    ///
    /// A method and not a `run_command`, so the mock records it in order beside the deletes it
    /// interleaves with. Fails when helm is still running at `deadline`, which ends it.
    async fn uninstall_release(
        &self,
        namespace: &str,
        release: &str,
        deadline: Instant,
    ) -> Result<()>;

    /// Delete one object. Absent objects are not an error — teardown races GC by design.
    async fn delete(&self, namespace: &str, resource: &ResourceRef) -> Result<()>;

    /// `None` once the namespace is gone, which is how teardown knows it has finished. Otherwise
    /// the conditions that are `True` on it, which is empty for a namespace that is not being
    /// deleted or whose deletion has hit nothing.
    async fn namespace_status(&self, name: &str) -> Result<Option<Vec<NamespaceCondition>>>;

    /// Every API group/version the cluster serves, e.g. `apps/v1`, `route.openshift.io/v1`.
    ///
    /// Raw data. What the groups mean is `facts::ClusterFacts::detect`, which stays pure.
    async fn api_groups(&self) -> Result<Vec<String>>;

    /// Which fields identify the elements of each list in this kind, read from the API's own schema.
    ///
    /// Empty is a valid answer and means "match every list positionally", so a cluster that cannot
    /// serve its schema does not fail assertions.
    async fn list_keys(&self, api_version: &str, kind: &str) -> Result<crate::assertion::ListKeys>;

    /// Warning events in a namespace, newest last.
    ///
    /// Diagnostic only: callers report what they got and carry on, so this cannot mask the failure
    /// being diagnosed.
    async fn warning_events(&self, namespace: &str) -> Result<Vec<ClusterEvent>>;

    /// The pods in the namespace, Ready and not. Current state rather than history, so unlike
    /// `warning_events` this cannot go stale while a problem persists.
    async fn pods(&self, namespace: &str) -> Result<PodStates>;

    /// The newest `lines` lines of the log of one instance of `container`, as the container wrote
    /// them.
    ///
    /// Fails when there is no such log: the container has not started or restarted, the kubelet
    /// has discarded that instance, or the pod is gone.
    async fn log_tail(
        &self,
        namespace: &str,
        pod: &str,
        container: &str,
        instance: Instance,
        lines: usize,
    ) -> Result<Vec<u8>>;

    /// The CustomResourceDefinition serving `kind` at `api_version`, read by name. `None` when the
    /// cluster serves the kind some other way, or not at all.
    async fn custom_resource_definition(
        &self,
        api_version: &str,
        kind: &str,
    ) -> Result<Option<Value>>;

    /// The oldest `bytes` bytes of the current log of `container`, where a process logs how it was
    /// built.
    async fn log_head(
        &self,
        namespace: &str,
        pod: &str,
        container: &str,
        bytes: usize,
    ) -> Result<Vec<u8>>;

    /// Writes the logs of the named pods in `namespace` under `dir`, laid out and bounded as
    /// [`Reactor::dump_namespace`] lays out and bounds its logs. Returns what could not be written.
    async fn dump_pod_logs(
        &self,
        namespace: &str,
        pods: &[String],
        dir: &Path,
    ) -> Result<Vec<String>>;

    /// Fails when the API server does not answer a request every identity may make.
    ///
    /// Bounded in time, so an address that drops packets fails rather than hanging the caller.
    async fn check_reachable(&self) -> Result<(), ProbeFailure>;

    /// Every object in the namespace as `Kind/name`, leaving out what Kubernetes puts in every
    /// namespace: Events, the `default` ServiceAccount and the `kube-root-ca.crt` ConfigMap.
    ///
    /// Fails when any namespaced kind cannot be listed, because a kind that was not read cannot be
    /// shown to be empty.
    async fn namespace_contents(&self, namespace: &str) -> Result<Vec<String>>;

    /// Every object in a namespace, with its finalizers and when its delete was requested, for a
    /// namespace that will not finish terminating. Events are left out.
    ///
    /// A kind that cannot be listed goes into `problems` rather than failing the call, since the
    /// API group a stuck namespace waits for is often one that fails. `total` equals the number of
    /// objects returned; the caller cuts the list.
    async fn remaining_objects(&self, namespace: &str) -> Result<Remaining>;

    /// Every object of a cluster-scoped kind that matches `label_selector`, namespaces included,
    /// across every cluster-scoped kind this identity may list and delete.
    ///
    /// A kind that cannot be listed, or does not answer in time, goes into `problems` rather than
    /// failing the call, so one API group that does not answer does not hide what the others hold.
    async fn labelled_cluster_objects(&self, label_selector: &str) -> Result<LabelledObjects>;

    /// Writes the namespace's state under `dir`, creating it: the namespace object, every event,
    /// every object except the values in Secrets, and container logs. See [`crate::dump`].
    ///
    /// Returns what could not be written, since one part failing does not stop the rest. Fails
    /// only when `dir` cannot be created. Each part is on disk once it has been fetched, so a caller
    /// that drops the future at a deadline keeps what was written up to then.
    async fn dump_namespace(&self, namespace: &str, dir: &Path) -> Result<Vec<String>>;
}

mod mock;

pub use mock::MockReactor;
