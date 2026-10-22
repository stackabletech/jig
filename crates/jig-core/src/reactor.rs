//! The seam between jig's logic and Kubernetes.
//!
//! [`Reactor`] is every cluster call jig makes, so the executor can be tested against
//! [`MockReactor`]. Keep it narrow: anything added here is something the mock must imitate
//! faithfully or the tests start lying.
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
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

/// A command `run_command` ended at its deadline, before it exited.
///
/// Its whole process group is terminated by then. `stdout` and `stderr` are what it had written
/// when it was ended.
#[derive(Debug, Clone)]
pub struct CommandCutOff {
    pub ran_for: Duration,
    pub stdout: String,
    pub stderr: String,
}

impl std::fmt::Display for CommandCutOff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "was still running at the deadline, which ended it after {:.1}s",
            self.ran_for.as_secs_f64()
        )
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

/// A pod that is not Ready, and the container status that says why.
///
/// The counterpart to `ClusterEvent`: an event is history and goes stale, this is state and does
/// not. A pod wedged in ImagePullBackOff stops producing events but still appears here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodTrouble {
    pub pod: String,
    pub container: String,
    /// e.g. `ImagePullBackOff`, `CrashLoopBackOff`, `CreateContainerConfigError`, or `Pending` for a
    /// pod that was never scheduled.
    pub reason: String,
    pub message: String,
}

impl std::fmt::Display for PodTrouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pod/{} ({}) {}", self.pod, self.container, self.reason)?;
        if !self.message.is_empty() {
            write!(f, ": {}", self.message)?;
        }
        Ok(())
    }
}

impl std::fmt::Display for ClusterEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}: {}", self.object, self.reason, self.message)?;
        if self.count > 1 {
            write!(f, " (x{})", self.count)?;
        }
        Ok(())
    }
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

    /// Every object of a kind in the namespace, whole, as `get` returns one. `label_selector` is
    /// equality only, `key=value` joined by commas.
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
    /// interleaves with.
    async fn uninstall_release(&self, namespace: &str, release: &str) -> Result<()>;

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

    /// Pods in the namespace that are not Ready, and why. Current state rather than history, so
    /// unlike `warning_events` this cannot go stale while the problem persists.
    async fn unready_pods(&self, namespace: &str) -> Result<Vec<PodTrouble>>;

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

    /// Writes the namespace's state under `dir`, creating it: the namespace object, every event,
    /// every object except the values in Secrets, and container logs. See [`crate::dump`].
    ///
    /// Returns what could not be written, since one part failing does not stop the rest. Fails
    /// only when `dir` cannot be created. Each part is on disk once it has been fetched, so a caller
    /// that drops the future at a deadline keeps what was written up to then.
    async fn dump_namespace(&self, namespace: &str, dir: &Path) -> Result<Vec<String>>;
}

// -- Mock Reactor for testing --

pub struct MockReactor {
    applied: Arc<Mutex<Vec<Value>>>,
    patched: Arc<Mutex<Vec<Value>>>,
    resources: Arc<Mutex<HashMap<String, Value>>>,
    command_results: Arc<Mutex<HashMap<String, CommandOutput>>>,
    /// Results for any command starting with the key, for a command that embeds the generated
    /// namespace. An exact result wins.
    prefix_results: Arc<Mutex<Vec<(String, CommandOutput)>>>,
    /// As `prefix_results`, for the end of the command.
    suffix_results: Arc<Mutex<Vec<(String, CommandOutput)>>>,
    namespaces_created: Arc<Mutex<Vec<String>>>,
    namespace_labels: Arc<Mutex<Vec<(String, String)>>>,
    namespaces_deleted: Arc<Mutex<Vec<String>>>,
    namespace_deletion_error: Arc<Mutex<Option<String>>>,
    /// Releases whose uninstall fails, with the error it fails with.
    release_uninstall_errors: Arc<Mutex<HashMap<String, String>>>,
    command_failures: Arc<Mutex<HashMap<String, usize>>>,
    command_successes: Arc<Mutex<HashMap<String, usize>>>,
    /// Command to the attempt number from which it stops returning.
    hanging_commands: Arc<Mutex<HashMap<String, usize>>>,
    hanging_output: Arc<Mutex<HashMap<String, (String, String)>>>,
    interrupting_commands: Arc<Mutex<HashSet<String>>>,
    /// `Kind/name` of objects whose `get` sets the interrupt flag.
    interrupting_gets: Arc<Mutex<HashSet<String>>>,
    unknown_commands_pass: Arc<Mutex<bool>>,
    command_attempts: Arc<Mutex<HashMap<String, usize>>>,
    /// Stdin each command was given, in call order. A `helm:` step's rendered values arrive this
    /// way, so this is how a test reads them back.
    command_stdins: Arc<Mutex<Vec<Stdin>>>,
    /// Working directory each command was given, in call order. Recorded rather than acted on: the
    /// mock spawns nothing, so this is the only way to test that the executor anchors a `run:` step
    /// to the case directory.
    command_dirs: Arc<Mutex<Vec<std::path::PathBuf>>>,
    delayed_resources: Arc<Mutex<HashMap<String, (Instant, Value)>>>,
    /// Resources that *change* at a point in time — the opposite of `delayed_resources`, which
    /// models something appearing. This models something that was true going wrong, which is the
    /// only way to test a `remains:` window without a cluster.
    changing_resources: Arc<Mutex<HashMap<String, (Instant, Value)>>>,
    /// What comes back, and after how long, once `delete` removes the resource under the key.
    recreations: Arc<Mutex<HashMap<String, (Duration, Value)>>>,
    /// Live objects per kind: (name, labels). Teardown deletes from here.
    objects: Arc<Mutex<HashMap<KindRef, Vec<MockObject>>>>,
    discoverable_kinds: Arc<Mutex<Vec<KindRef>>>,
    namespace_live: Arc<Mutex<bool>>,
    teardown_log: Arc<Mutex<Vec<String>>>,
    undeletable_kinds: Arc<Mutex<HashSet<KindRef>>>,
    namespace_stuck: Arc<Mutex<bool>>,
    /// Existence checks after the delete that still find the namespace.
    namespace_lingering: Arc<Mutex<usize>>,
    namespace_conditions: Arc<Mutex<Vec<NamespaceCondition>>>,
    /// Status checks left that report `namespace_conditions`; `None` reports them on every one.
    namespace_conditions_checks: Arc<Mutex<Option<usize>>>,
    warning_events: Arc<Mutex<Vec<ClusterEvent>>>,
    unready_pods: Arc<Mutex<Vec<PodTrouble>>>,
    list_keys: Arc<Mutex<crate::assertion::ListKeys>>,
    api_groups: Arc<Mutex<Vec<String>>>,
    /// Kinds `scope_of` reports as cluster-scoped. Everything else is namespaced, which is the common
    /// case a test does not have to set up.
    cluster_scoped_kinds: Arc<Mutex<HashSet<String>>>,
    /// Kinds `scope_of` and `serves` fail to resolve, as discovery does when it is refused.
    scope_unresolvable_kinds: Arc<Mutex<HashSet<String>>>,
    /// Kinds the cluster does not serve: `serves` answers false and `scope_of` fails.
    unserved_kinds: Arc<Mutex<HashSet<String>>>,
    /// Kinds `serves` answers false for until it has been asked the given number of times, as for a
    /// CRD that is not Established yet.
    served_after: Arc<Mutex<HashMap<String, usize>>>,
    /// The API server does not answer: `check_reachable` and `create_namespace` fail.
    unreachable: Arc<Mutex<bool>>,
    namespace_contents_error: Arc<Mutex<Option<String>>>,
    /// How long `dump_namespace` takes, and what it reports as not written.
    dump: Arc<Mutex<(Duration, Vec<String>)>>,
}

#[derive(Debug, Clone)]
struct MockObject {
    name: String,
    labels: HashMap<String, String>,
    /// Owner reference. Deleting the owner deletes this too, as Kubernetes GC would.
    owned_by: Option<(KindRef, String)>,
}

impl MockReactor {
    pub fn new() -> Self {
        Self {
            applied: Arc::new(Mutex::new(Vec::new())),
            patched: Arc::new(Mutex::new(Vec::new())),
            resources: Arc::new(Mutex::new(HashMap::new())),
            command_results: Arc::new(Mutex::new(HashMap::new())),
            prefix_results: Arc::new(Mutex::new(Vec::new())),
            suffix_results: Arc::new(Mutex::new(Vec::new())),
            namespaces_created: Arc::new(Mutex::new(Vec::new())),
            namespace_labels: Arc::new(Mutex::new(Vec::new())),
            namespaces_deleted: Arc::new(Mutex::new(Vec::new())),
            namespace_deletion_error: Arc::new(Mutex::new(None)),
            release_uninstall_errors: Arc::new(Mutex::new(HashMap::new())),
            command_failures: Arc::new(Mutex::new(HashMap::new())),
            command_successes: Arc::new(Mutex::new(HashMap::new())),
            hanging_commands: Arc::new(Mutex::new(HashMap::new())),
            hanging_output: Arc::new(Mutex::new(HashMap::new())),
            interrupting_commands: Arc::new(Mutex::new(HashSet::new())),
            interrupting_gets: Arc::new(Mutex::new(HashSet::new())),
            unknown_commands_pass: Arc::new(Mutex::new(false)),
            command_attempts: Arc::new(Mutex::new(HashMap::new())),
            command_dirs: Arc::new(Mutex::new(Vec::new())),
            command_stdins: Arc::new(Mutex::new(Vec::new())),
            delayed_resources: Arc::new(Mutex::new(HashMap::new())),
            changing_resources: Arc::new(Mutex::new(HashMap::new())),
            recreations: Arc::new(Mutex::new(HashMap::new())),
            objects: Arc::new(Mutex::new(HashMap::new())),
            discoverable_kinds: Arc::new(Mutex::new(Vec::new())),
            namespace_live: Arc::new(Mutex::new(true)),
            teardown_log: Arc::new(Mutex::new(Vec::new())),
            undeletable_kinds: Arc::new(Mutex::new(HashSet::new())),
            namespace_stuck: Arc::new(Mutex::new(false)),
            namespace_lingering: Arc::new(Mutex::new(0)),
            namespace_conditions: Arc::new(Mutex::new(Vec::new())),
            namespace_conditions_checks: Arc::new(Mutex::new(None)),
            warning_events: Arc::new(Mutex::new(Vec::new())),
            unready_pods: Arc::new(Mutex::new(Vec::new())),
            list_keys: Arc::new(Mutex::new(HashMap::default())),
            api_groups: Arc::new(Mutex::new(Vec::new())),
            cluster_scoped_kinds: Arc::new(Mutex::new(HashSet::new())),
            scope_unresolvable_kinds: Arc::new(Mutex::new(HashSet::new())),
            unserved_kinds: Arc::new(Mutex::new(HashSet::new())),
            served_after: Arc::new(Mutex::new(HashMap::new())),
            unreachable: Arc::new(Mutex::new(false)),
            namespace_contents_error: Arc::new(Mutex::new(None)),
            dump: Arc::new(Mutex::new((Duration::ZERO, Vec::new()))),
        }
    }

    /// Make `dump_namespace` take `delay` and then report `problems`.
    pub fn set_dump(&self, delay: Duration, problems: &[&str]) {
        *self.dump.lock().expect("the lock must not be poisoned") =
            (delay, problems.iter().map(ToString::to_string).collect());
    }

    /// Make the API server stop answering, from the next call on.
    pub fn make_unreachable(&self) {
        *self
            .unreachable
            .lock()
            .expect("the lock must not be poisoned") = true;
    }

    fn is_unreachable(&self) -> bool {
        *self
            .unreachable
            .lock()
            .expect("the lock must not be poisoned")
    }

    /// Make `namespace_contents` fail, as it does when a kind cannot be listed.
    pub fn fail_namespace_contents(&self, error: &str) {
        *self
            .namespace_contents_error
            .lock()
            .expect("the lock must not be poisoned") = Some(error.to_string());
    }

    /// Make `scope_of` report `kind` as cluster-scoped.
    pub fn mark_cluster_scoped(&self, kind: &str) {
        self.cluster_scoped_kinds
            .lock()
            .expect("the lock must not be poisoned")
            .insert(kind.to_string());
    }

    /// Make `scope_of` and `serves` fail for `kind`, as discovery does when it is refused.
    pub fn mark_scope_unresolvable(&self, kind: &str) {
        self.scope_unresolvable_kinds
            .lock()
            .expect("the lock must not be poisoned")
            .insert(kind.to_string());
    }

    /// Make the cluster not serve `kind`, as for a CRD that is not installed.
    pub fn mark_not_served(&self, kind: &str) {
        self.unserved_kinds
            .lock()
            .expect("the lock must not be poisoned")
            .insert(kind.to_string());
    }

    /// The cluster serves `kind` only from the `checks + 1`th time `serves` or `scope_of` asks.
    pub fn serve_after(&self, kind: &str, checks: usize) {
        self.served_after
            .lock()
            .expect("the lock must not be poisoned")
            .insert(kind.to_string(), checks);
    }

    /// What the cluster claims to serve, for tests of fact detection.
    pub fn set_api_groups(&self, groups: &[&str]) {
        *self
            .api_groups
            .lock()
            .expect("the lock must not be poisoned") = groups
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
    }

    /// Which lists this mock claims are identified by key, for tests of by-key matching.
    pub fn set_list_keys(&self, keys: crate::assertion::ListKeys) {
        *self
            .list_keys
            .lock()
            .expect("the lock must not be poisoned") = keys;
    }

    /// What the cluster would report as going wrong, for tests that check diagnostics are reported.
    pub fn set_warning_events(&self, events: &[ClusterEvent]) {
        *self
            .warning_events
            .lock()
            .expect("the lock must not be poisoned") = events.to_vec();
    }

    pub fn set_unready_pods(&self, pods: &[PodTrouble]) {
        *self
            .unready_pods
            .lock()
            .expect("the lock must not be poisoned") = pods.to_vec();
    }

    /// Objects of these kinds survive deletion, like a pod wedged on a CSI mount.
    pub fn set_undeletable_kinds(&self, kinds: &[KindRef]) {
        *self
            .undeletable_kinds
            .lock()
            .expect("the lock must not be poisoned") = kinds.iter().cloned().collect();
    }

    /// The namespace accepts the delete but never actually goes away.
    pub fn keep_namespace_terminating(&self) {
        *self
            .namespace_stuck
            .lock()
            .expect("the lock must not be poisoned") = true;
    }

    /// The namespace accepts the delete and goes away after `checks` more existence checks.
    pub fn keep_namespace_terminating_for(&self, checks: usize) {
        *self
            .namespace_lingering
            .lock()
            .expect("the lock must not be poisoned") = checks;
    }

    /// The conditions `namespace_status` reports for as long as the namespace is there.
    pub fn set_namespace_conditions(&self, conditions: &[(&str, &str)]) {
        *self
            .namespace_conditions
            .lock()
            .expect("the lock must not be poisoned") = conditions
            .iter()
            .map(|(condition, message)| NamespaceCondition {
                condition: (*condition).to_string(),
                message: (*message).to_string(),
            })
            .collect();
    }

    /// `set_namespace_conditions`, reported by the next `checks` status checks only.
    pub fn set_namespace_conditions_for(&self, checks: usize, conditions: &[(&str, &str)]) {
        self.set_namespace_conditions(conditions);
        *self
            .namespace_conditions_checks
            .lock()
            .expect("the lock must not be poisoned") = Some(checks);
    }

    /// Add a live object that teardown can find and delete.
    pub fn add_object(&self, kind: &KindRef, name: &str, labels: &[(&str, &str)]) {
        self.insert_object(kind, name, labels, None);
    }

    /// Add a live object owned by another, so deleting the owner cascades to it the way
    /// owner-reference GC does.
    pub fn add_owned_object(
        &self,
        kind: &KindRef,
        name: &str,
        labels: &[(&str, &str)],
        owner: (&KindRef, &str),
    ) {
        self.insert_object(
            kind,
            name,
            labels,
            Some((owner.0.clone(), owner.1.to_string())),
        );
    }

    fn insert_object(
        &self,
        kind: &KindRef,
        name: &str,
        labels: &[(&str, &str)],
        owned_by: Option<(KindRef, String)>,
    ) {
        self.objects
            .lock()
            .expect("the lock must not be poisoned")
            .entry(kind.clone())
            .or_default()
            .push(MockObject {
                name: name.to_string(),
                labels: labels
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                owned_by,
            });
    }

    /// Kinds returned by `discover_kinds` for a matching group suffix.
    pub fn set_discoverable_kinds(&self, kinds: &[KindRef]) {
        *self
            .discoverable_kinds
            .lock()
            .expect("the lock must not be poisoned") = kinds.to_vec();
    }

    pub fn live_objects(&self, kind: &KindRef) -> Vec<String> {
        self.objects
            .lock()
            .expect("the lock must not be poisoned")
            .get(kind)
            .map(|objects| objects.iter().map(|o| o.name.clone()).collect())
            .unwrap_or_default()
    }

    /// Ordered record of the teardown operations performed, for asserting sequence.
    pub fn teardown_log(&self) -> Vec<String> {
        self.teardown_log
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }

    /// Make a resource appear only after `delay`, modelling something that takes time to become
    /// ready. Until then `get` reports it as missing, so assertions keep polling.
    pub fn set_resource_after(
        &self,
        api_version: &str,
        kind: &str,
        name: &str,
        delay: Duration,
        value: Value,
    ) {
        let key = format!("{api_version}/{kind}/{name}");
        self.delayed_resources
            .lock()
            .expect("the lock must not be poisoned")
            .insert(key, (Instant::now() + delay, value));
    }

    /// Serve the resource as set until `delay` has passed, then serve `value` instead. Models an
    /// operator acting when it should not have — the failure a `remains:` window exists to catch.
    pub fn change_resource_after(
        &self,
        api_version: &str,
        kind: &str,
        name: &str,
        delay: Duration,
        value: Value,
    ) {
        let key = format!("{api_version}/{kind}/{name}");
        self.changing_resources
            .lock()
            .expect("the lock must not be poisoned")
            .insert(key, (Instant::now() + delay, value));
    }

    /// Once `delete` removes the resource, serve `value` in its place after `delay`, as an operator
    /// recreating what it owns would. Without this a deleted resource stays gone.
    pub fn recreate_after_delete(
        &self,
        api_version: &str,
        kind: &str,
        name: &str,
        delay: Duration,
        value: Value,
    ) {
        let key = format!("{api_version}/{kind}/{name}");
        self.recreations
            .lock()
            .expect("the lock must not be poisoned")
            .insert(key, (delay, value));
    }

    /// Let `command` exit 0 for its first `successes` invocations, then exit 1 for good. The
    /// mirror of `fail_command_times`, for the same reason `change_resource_after` mirrors
    /// `set_resource_after`.
    pub fn fail_command_after(&self, command: &str, successes: usize) {
        self.command_successes
            .lock()
            .expect("the lock must not be poisoned")
            .insert(command.to_string(), successes);
    }

    /// Make `command` exit 1 for its first `times` invocations, then behave normally. Models a
    /// check that is legitimately false right after a deploy and becomes true shortly after.
    pub fn fail_command_times(&self, command: &str, times: usize) {
        self.command_failures
            .lock()
            .expect("the lock must not be poisoned")
            .insert(command.to_string(), times);
    }

    /// Make `command` never exit: it fails with [`CommandCutOff`] at the caller's deadline, and
    /// without one it never returns.
    pub fn hang_command(&self, command: &str) {
        self.hang_command_after(command, 0);
    }

    /// [`Self::hang_command`], with `stdout` and `stderr` as what it wrote before the deadline.
    pub fn hang_command_printing(&self, command: &str, stdout: &str, stderr: &str) {
        self.hang_command(command);
        self.hanging_output
            .lock()
            .expect("the lock must not be poisoned")
            .insert(
                command.to_string(),
                (stdout.to_string(), stderr.to_string()),
            );
    }

    /// Make `command` return normally `attempts` times and then hang as [`Self::hang_command`]
    /// does.
    ///
    /// A `remains:` hold is only entered once the assertion has succeeded, so a command that hangs
    /// from the first call never reaches one.
    pub fn hang_command_after(&self, command: &str, attempts: usize) {
        self.hanging_commands
            .lock()
            .expect("the lock must not be poisoned")
            .insert(command.to_string(), attempts + 1);
    }

    /// The working directory of each command run, in call order.
    pub fn command_dirs(&self) -> Vec<std::path::PathBuf> {
        self.command_dirs
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }

    /// The stdin of each command run, in call order.
    pub fn command_stdins(&self) -> Vec<Stdin> {
        self.command_stdins
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }

    /// Set the process-global interrupt flag while `command` runs, which still finishes normally.
    /// Models a signal that arrives during a step that then succeeds.
    pub fn interrupt_during_command(&self, command: &str) {
        self.interrupting_commands
            .lock()
            .expect("the lock must not be poisoned")
            .insert(command.to_string());
    }

    /// Set the process-global interrupt flag when the object `kind`/`name` is read, which still
    /// answers as it otherwise would.
    pub fn interrupt_during_get(&self, kind: &str, name: &str) {
        self.interrupting_gets
            .lock()
            .expect("the lock must not be poisoned")
            .insert(format!("{kind}/{name}"));
    }

    /// Let any command succeed, including one no test registered.
    ///
    /// The strict default catches a test asserting on a command jig never ran, but cannot be used
    /// when the command jig builds contains the generated namespace.
    pub fn pass_unknown_commands(&self) {
        *self
            .unknown_commands_pass
            .lock()
            .expect("the lock must not be poisoned") = true;
    }

    /// Every command the run tried, in no particular order.
    ///
    /// For asserting on a command jig builds, whose exact string the test cannot know in advance.
    pub fn commands(&self) -> Vec<String> {
        self.command_attempts
            .lock()
            .expect("the lock must not be poisoned")
            .keys()
            .cloned()
            .collect()
    }

    pub fn command_attempts(&self, command: &str) -> usize {
        self.command_attempts
            .lock()
            .expect("the lock must not be poisoned")
            .get(command)
            .copied()
            .unwrap_or(0)
    }

    pub fn fail_release_uninstall(&self, release: &str, error: &str) {
        self.release_uninstall_errors
            .lock()
            .expect("the lock must not be poisoned")
            .insert(release.to_string(), error.to_string());
    }

    pub fn fail_namespace_deletion(&self, error: &str) {
        *self
            .namespace_deletion_error
            .lock()
            .expect("the lock must not be poisoned") = Some(error.to_string());
    }

    pub fn set_resource(&self, api_version: &str, kind: &str, name: &str, value: Value) {
        let key = format!("{api_version}/{kind}/{name}");
        self.resources
            .lock()
            .expect("the lock must not be poisoned")
            .insert(key, value);
    }

    pub fn set_command_result(&self, command: &str, exit_code: i32, stdout: &str, stderr: &str) {
        self.command_results
            .lock()
            .expect("the lock must not be poisoned")
            .insert(
                command.to_string(),
                CommandOutput {
                    exit_code,
                    stdout: stdout.to_string(),
                    stderr: stderr.to_string(),
                },
            );
    }

    /// As `set_command_result`, for every command that starts with `prefix`.
    pub fn set_command_result_for_prefix(
        &self,
        prefix: &str,
        exit_code: i32,
        stdout: &str,
        stderr: &str,
    ) {
        self.prefix_results
            .lock()
            .expect("the lock must not be poisoned")
            .push((
                prefix.to_string(),
                CommandOutput {
                    exit_code,
                    stdout: stdout.to_string(),
                    stderr: stderr.to_string(),
                },
            ));
    }

    /// As `set_command_result`, for every command that ends with `suffix`.
    pub fn set_command_result_for_suffix(
        &self,
        suffix: &str,
        exit_code: i32,
        stdout: &str,
        stderr: &str,
    ) {
        self.suffix_results
            .lock()
            .expect("the lock must not be poisoned")
            .push((
                suffix.to_string(),
                CommandOutput {
                    exit_code,
                    stdout: stdout.to_string(),
                    stderr: stderr.to_string(),
                },
            ));
    }

    pub fn applied_resources(&self) -> Vec<Value> {
        self.applied
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }

    /// Kept apart from `applied_resources`: a patch is a partial object and asserting it applied in
    /// the same list as a whole one would not distinguish "patched the cluster" from "replaced it".
    pub fn patched_resources(&self) -> Vec<Value> {
        self.patched
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }

    pub fn created_namespaces(&self) -> Vec<String> {
        self.namespaces_created
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }

    /// The labels the namespace was created with, so a test can assert on the run's identity rather
    /// than only that a namespace happened.
    pub fn namespace_labels(&self) -> Vec<(String, String)> {
        self.namespace_labels
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }

    pub fn deleted_namespaces(&self) -> Vec<String> {
        self.namespaces_deleted
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }
}

impl Default for MockReactor {
    fn default() -> Self {
        Self::new()
    }
}

/// Remove everything transitively owned by the deleted objects, as Kubernetes GC would.
fn cascade_delete(
    objects: &mut HashMap<KindRef, Vec<MockObject>>,
    deleted: Vec<(KindRef, String)>,
) {
    let mut queue = deleted;
    while let Some(owner) = queue.pop() {
        let mut orphaned = Vec::new();
        for (kind, list) in objects.iter_mut() {
            list.retain(|o| {
                let owned = o.owned_by.as_ref() == Some(&owner);
                if owned {
                    orphaned.push((kind.clone(), o.name.clone()));
                }
                !owned
            });
        }
        queue.extend(orphaned);
    }
}

/// Understands only the selector forms jig sends: `key=value` joined by commas, and a lone
/// `key notin (value)`.
fn mock_selector_matches(selector: Option<&str>, labels: &HashMap<String, String>) -> bool {
    let Some(selector) = selector else {
        return true;
    };

    if let Some((key, value)) = selector.split_once(" notin (") {
        let value = value.trim_end_matches(')');
        return labels.get(key.trim()).map(String::as_str) != Some(value);
    }

    selector
        .split(',')
        .all(|requirement| match requirement.split_once('=') {
            Some((key, value)) => labels.get(key.trim()).map(String::as_str) == Some(value.trim()),
            None => true,
        })
}

/// `metadata.labels` of a mock resource, as the selector matcher takes them.
fn labels_of(value: &Value) -> HashMap<String, String> {
    value
        .get("metadata")
        .and_then(|metadata| metadata.get("labels"))
        .and_then(Value::as_mapping)
        .map(|labels| {
            labels
                .iter()
                .filter_map(|(k, v)| Some((k.as_str()?.to_string(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

#[async_trait]
impl Reactor for MockReactor {
    async fn apply(&self, _namespace: &str, resource: &Value) -> Result<()> {
        self.applied
            .lock()
            .expect("the lock must not be poisoned")
            .push(resource.clone());
        Ok(())
    }

    async fn patch(&self, _namespace: &str, resource: &Value) -> Result<()> {
        self.patched
            .lock()
            .expect("the lock must not be poisoned")
            .push(resource.clone());
        Ok(())
    }

    async fn get(
        &self,
        _namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<Value> {
        let key = format!("{api_version}/{kind}/{name}");
        if self
            .interrupting_gets
            .lock()
            .expect("the lock must not be poisoned")
            .contains(&format!("{kind}/{name}"))
        {
            crate::interrupt::mark_interrupted();
        }

        if let Some((ready_at, value)) = self
            .delayed_resources
            .lock()
            .expect("the lock must not be poisoned")
            .get(&key)
        {
            return if Instant::now() >= *ready_at {
                Ok(value.clone())
            } else {
                Err(anyhow::anyhow!("resource not ready yet: {key}"))
            };
        }

        if let Some((changes_at, value)) = self
            .changing_resources
            .lock()
            .expect("the lock must not be poisoned")
            .get(&key)
            && Instant::now() >= *changes_at
        {
            return Ok(value.clone());
        }

        self.resources
            .lock()
            .expect("the lock must not be poisoned")
            .get(&key)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("resource not found: {key}"))
    }

    async fn scope_of(&self, api_version: &str, kind: &str) -> Result<ResourceScope> {
        if !self.serves(api_version, kind).await? {
            anyhow::bail!("failed to discover API resource for {api_version}/{kind}");
        }
        if self
            .cluster_scoped_kinds
            .lock()
            .expect("the lock must not be poisoned")
            .contains(kind)
        {
            Ok(ResourceScope::Cluster)
        } else {
            Ok(ResourceScope::Namespaced)
        }
    }

    async fn serves(&self, api_version: &str, kind: &str) -> Result<bool> {
        if self
            .scope_unresolvable_kinds
            .lock()
            .expect("the lock must not be poisoned")
            .contains(kind)
        {
            anyhow::bail!("failed to discover API resource for {api_version}/{kind}");
        }
        if let Some(remaining) = self
            .served_after
            .lock()
            .expect("the lock must not be poisoned")
            .get_mut(kind)
            && *remaining > 0
        {
            *remaining -= 1;
            return Ok(false);
        }
        Ok(!self
            .unserved_kinds
            .lock()
            .expect("the lock must not be poisoned")
            .contains(kind))
    }

    async fn create_namespace(&self, name: &str, labels: &[(String, String)]) -> Result<String> {
        if self.is_unreachable() {
            anyhow::bail!("failed to create namespace: {name}: mock: connection refused");
        }
        self.namespaces_created
            .lock()
            .expect("the lock must not be poisoned")
            .push(name.to_string());
        self.namespace_labels
            .lock()
            .expect("the lock must not be poisoned")
            .extend(labels.iter().cloned());
        // Stable per name, so a test asserting on the ownerReference knows what to expect.
        Ok(format!("uid-{name}"))
    }

    async fn delete_namespace(&self, name: &str) -> Result<()> {
        if let Some(error) = self
            .namespace_deletion_error
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
        {
            return Err(anyhow::anyhow!(error));
        }
        self.namespaces_deleted
            .lock()
            .expect("the lock must not be poisoned")
            .push(name.to_string());
        self.teardown_log
            .lock()
            .expect("the lock must not be poisoned")
            .push("delete_namespace".to_string());
        let lingering = *self
            .namespace_lingering
            .lock()
            .expect("the lock must not be poisoned");
        if !*self
            .namespace_stuck
            .lock()
            .expect("the lock must not be poisoned")
            && lingering == 0
        {
            *self
                .namespace_live
                .lock()
                .expect("the lock must not be poisoned") = false;
        }
        Ok(())
    }

    async fn discover_kinds(&self, group_suffix: &str) -> Result<Vec<KindRef>> {
        Ok(self
            .discoverable_kinds
            .lock()
            .expect("the lock must not be poisoned")
            .iter()
            .filter(|kind| {
                kind.api_version
                    .split('/')
                    .next()
                    .is_some_and(|group| group.ends_with(group_suffix))
            })
            .cloned()
            .collect())
    }

    async fn list_names(
        &self,
        _namespace: &str,
        kind: &KindRef,
        label_selector: Option<&str>,
    ) -> Result<Vec<String>> {
        Ok(self
            .objects
            .lock()
            .expect("the lock must not be poisoned")
            .get(kind)
            .map(|objects| {
                objects
                    .iter()
                    .filter(|o| mock_selector_matches(label_selector, &o.labels))
                    .map(|o| o.name.clone())
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn uninstall_release(&self, _namespace: &str, release: &str) -> Result<()> {
        self.teardown_log
            .lock()
            .expect("the lock must not be poisoned")
            .push(format!("uninstall_release {release}"));
        if let Some(error) = self
            .release_uninstall_errors
            .lock()
            .expect("the lock must not be poisoned")
            .get(release)
        {
            anyhow::bail!("helm uninstall {release} failed: {error}");
        }
        Ok(())
    }

    /// What `set_resource` and a ready `set_resource_after` hold under the kind, in name order.
    async fn list(
        &self,
        _namespace: &str,
        api_version: &str,
        kind: &str,
        label_selector: Option<&str>,
    ) -> Result<Vec<Value>> {
        let prefix = format!("{api_version}/{kind}/");
        let mut found: Vec<(String, Value)> = self
            .resources
            .lock()
            .expect("the lock must not be poisoned")
            .iter()
            .filter(|(key, _)| key.starts_with(&prefix))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        found.extend(
            self.delayed_resources
                .lock()
                .expect("the lock must not be poisoned")
                .iter()
                .filter(|(key, (ready_at, _))| {
                    key.starts_with(&prefix) && Instant::now() >= *ready_at
                })
                .map(|(key, (_, value))| (key.clone(), value.clone())),
        );
        found.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(found
            .into_iter()
            .map(|(_, value)| value)
            .filter(|value| mock_selector_matches(label_selector, &labels_of(value)))
            .collect())
    }

    async fn delete_collection(
        &self,
        _namespace: &str,
        kind: &KindRef,
        label_selector: Option<&str>,
        grace: DeleteGrace,
    ) -> Result<()> {
        self.teardown_log
            .lock()
            .expect("the lock must not be poisoned")
            .push(format!(
                "delete_collection {kind} selector={} grace={grace:?}",
                label_selector.unwrap_or("-")
            ));

        if self
            .undeletable_kinds
            .lock()
            .expect("the lock must not be poisoned")
            .contains(kind)
        {
            return Ok(());
        }

        let mut objects = self.objects.lock().expect("the lock must not be poisoned");
        let mut removed = Vec::new();
        if let Some(list) = objects.get_mut(kind) {
            list.retain(|o| {
                let matched = mock_selector_matches(label_selector, &o.labels);
                if matched {
                    removed.push((kind.clone(), o.name.clone()));
                }
                !matched
            });
        }
        cascade_delete(&mut objects, removed);
        Ok(())
    }

    async fn resource_exists(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<bool> {
        Ok(self.get(namespace, api_version, kind, name).await.is_ok())
    }

    async fn delete(&self, _namespace: &str, resource: &ResourceRef) -> Result<()> {
        self.teardown_log
            .lock()
            .expect("the lock must not be poisoned")
            .push(format!("delete {resource}"));

        let key = format!(
            "{}/{}/{}",
            resource.kind.api_version, resource.kind.kind, resource.name
        );
        let removed_resource = self
            .resources
            .lock()
            .expect("the lock must not be poisoned")
            .remove(&key)
            .is_some();
        let removed_delayed = self
            .delayed_resources
            .lock()
            .expect("the lock must not be poisoned")
            .remove(&key)
            .is_some();
        if (removed_resource || removed_delayed)
            && let Some((delay, value)) = self
                .recreations
                .lock()
                .expect("the lock must not be poisoned")
                .remove(&key)
        {
            self.delayed_resources
                .lock()
                .expect("the lock must not be poisoned")
                .insert(key, (Instant::now() + delay, value));
        }

        let mut objects = self.objects.lock().expect("the lock must not be poisoned");
        let mut removed = Vec::new();
        if let Some(list) = objects.get_mut(&resource.kind) {
            list.retain(|o| {
                let matched = o.name == resource.name;
                if matched {
                    removed.push((resource.kind.clone(), o.name.clone()));
                }
                !matched
            });
        }
        cascade_delete(&mut objects, removed);
        Ok(())
    }

    async fn namespace_status(&self, _name: &str) -> Result<Option<Vec<NamespaceCondition>>> {
        let mut checks = self
            .namespace_conditions_checks
            .lock()
            .expect("the lock must not be poisoned");
        let conditions = match checks.as_mut() {
            Some(0) => Vec::new(),
            Some(left) => {
                *left -= 1;
                self.namespace_conditions
                    .lock()
                    .expect("the lock must not be poisoned")
                    .clone()
            }
            None => self
                .namespace_conditions
                .lock()
                .expect("the lock must not be poisoned")
                .clone(),
        };
        drop(checks);
        let deleted = !self
            .namespaces_deleted
            .lock()
            .expect("the lock must not be poisoned")
            .is_empty();
        let mut lingering = self
            .namespace_lingering
            .lock()
            .expect("the lock must not be poisoned");
        if deleted && *lingering > 0 {
            *lingering -= 1;
            if *lingering == 0 {
                *self
                    .namespace_live
                    .lock()
                    .expect("the lock must not be poisoned") = false;
            }
            return Ok(Some(conditions));
        }
        drop(lingering);
        let live = *self
            .namespace_live
            .lock()
            .expect("the lock must not be poisoned");
        Ok(live.then_some(conditions))
    }

    async fn unready_pods(&self, _namespace: &str) -> Result<Vec<PodTrouble>> {
        Ok(self
            .unready_pods
            .lock()
            .expect("the lock must not be poisoned")
            .clone())
    }

    async fn warning_events(&self, _namespace: &str) -> Result<Vec<ClusterEvent>> {
        Ok(self
            .warning_events
            .lock()
            .expect("the lock must not be poisoned")
            .clone())
    }

    async fn check_reachable(&self) -> Result<(), ProbeFailure> {
        if self.is_unreachable() {
            return Err(ProbeFailure {
                kind: ProbeFailureKind::NoAnswer,
                error: anyhow::anyhow!(
                    "the Kubernetes API server at mock does not answer: connection refused"
                ),
            });
        }
        Ok(())
    }

    /// Creates `dir` and writes nothing into it. Recorded in the teardown log as
    /// `dump_namespace <dir>`, so a test can check it ran before the teardown.
    async fn dump_namespace(&self, _namespace: &str, dir: &Path) -> Result<Vec<String>> {
        std::fs::create_dir_all(dir)?;
        self.teardown_log
            .lock()
            .expect("the lock must not be poisoned")
            .push(format!("dump_namespace {}", dir.display()));
        let (delay, problems) = self
            .dump
            .lock()
            .expect("the lock must not be poisoned")
            .clone();
        tokio::time::sleep(delay).await;
        Ok(problems)
    }

    /// The objects added with `add_object`, of every kind. What `apply` received is not among
    /// them, so a test of an applied object being kept relies on the executor's own record.
    async fn namespace_contents(&self, _namespace: &str) -> Result<Vec<String>> {
        if let Some(error) = self
            .namespace_contents_error
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
        {
            anyhow::bail!(error);
        }
        let mut contents: Vec<String> = self
            .objects
            .lock()
            .expect("the lock must not be poisoned")
            .iter()
            .flat_map(|(kind, objects)| {
                objects
                    .iter()
                    .map(move |object| format!("{}/{}", kind.kind, object.name))
            })
            .collect();
        contents.sort();
        Ok(contents)
    }

    async fn api_groups(&self) -> Result<Vec<String>> {
        Ok(self
            .api_groups
            .lock()
            .expect("the lock must not be poisoned")
            .clone())
    }

    async fn list_keys(
        &self,
        _api_version: &str,
        _kind: &str,
    ) -> Result<crate::assertion::ListKeys> {
        Ok(self
            .list_keys
            .lock()
            .expect("the lock must not be poisoned")
            .clone())
    }

    /// The mock spawns nothing, so `cwd` and `stdin` are recorded rather than applied.
    async fn run_command(
        &self,
        command: &str,
        cwd: &Path,
        stdin: Stdin,
        deadline: Option<Instant>,
    ) -> Result<CommandOutput> {
        let started = Instant::now();
        self.command_stdins
            .lock()
            .expect("the lock must not be poisoned")
            .push(stdin);
        self.command_dirs
            .lock()
            .expect("the lock must not be poisoned")
            .push(cwd.to_path_buf());
        *self
            .command_attempts
            .lock()
            .expect("the lock must not be poisoned")
            .entry(command.to_string())
            .or_insert(0) += 1;

        let attempts = self
            .command_attempts
            .lock()
            .expect("the lock must not be poisoned")
            .get(command)
            .copied()
            .unwrap_or(0);
        let hangs_from = self
            .hanging_commands
            .lock()
            .expect("the lock must not be poisoned")
            .get(command)
            .copied();
        if hangs_from.is_some_and(|from| attempts >= from) {
            let Some(deadline) = deadline else {
                return std::future::pending().await;
            };
            tokio::time::sleep_until(deadline.into()).await;
            let (stdout, stderr) = self
                .hanging_output
                .lock()
                .expect("the lock must not be poisoned")
                .get(command)
                .cloned()
                .unwrap_or_default();
            return Err(CommandCutOff {
                ran_for: started.elapsed(),
                stdout,
                stderr,
            }
            .into());
        }
        if self
            .interrupting_commands
            .lock()
            .expect("the lock must not be poisoned")
            .contains(command)
        {
            crate::interrupt::mark_interrupted();
        }

        let remaining_failures = {
            let mut failures = self
                .command_failures
                .lock()
                .expect("the lock must not be poisoned");
            match failures.get_mut(command) {
                Some(count) if *count > 0 => {
                    *count -= 1;
                    true
                }
                _ => false,
            }
        };

        let exhausted_successes = {
            let mut successes = self
                .command_successes
                .lock()
                .expect("the lock must not be poisoned");
            match successes.get_mut(command) {
                Some(0) => true,
                Some(count) => {
                    *count -= 1;
                    false
                }
                None => false,
            }
        };

        if exhausted_successes {
            return Ok(CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("mock: {command} stopped passing"),
            });
        }

        if remaining_failures {
            return Ok(CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("mock: {command} not ready yet"),
            });
        }

        if let Some(result) = self
            .command_results
            .lock()
            .expect("the lock must not be poisoned")
            .get(command)
            .cloned()
        {
            return Ok(result);
        }

        if let Some((_, result)) = self
            .prefix_results
            .lock()
            .expect("the lock must not be poisoned")
            .iter()
            .find(|(prefix, _)| command.starts_with(prefix.as_str()))
        {
            return Ok(result.clone());
        }

        if let Some((_, result)) = self
            .suffix_results
            .lock()
            .expect("the lock must not be poisoned")
            .iter()
            .find(|(suffix, _)| command.ends_with(suffix.as_str()))
        {
            return Ok(result.clone());
        }

        if *self
            .unknown_commands_pass
            .lock()
            .expect("the lock must not be poisoned")
        {
            return Ok(CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            });
        }

        anyhow::bail!("no mock result for command: {command}")
    }
}
