//! The seam between jig's logic and Kubernetes.
//!
//! [`Reactor`] is every cluster call jig makes, which is what lets the executor be tested against
//! [`MockReactor`] rather than a cluster. Keeping it narrow is deliberate: anything that grows here
//! becomes something the mock has to imitate faithfully or the tests start lying.
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use async_trait::async_trait;
use serde_yaml::Value;

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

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
/// Events are the one general diagnostic in Kubernetes: every controller writes them against the
/// object it is complaining about, so reporting them needs no per-kind knowledge. They are also the
/// only record of *why* a namespace never converged, and on a test runner that deletes its namespace
/// afterwards, anything jig does not capture is gone for good.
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

/// A pod that is not Ready, and the container status that says why.
///
/// The counterpart to `ClusterEvent` and the reason both exist: an event is *history* and goes
/// stale, this is *state* and cannot. A pod wedged in ImagePullBackOff for ten minutes stops
/// producing events once the kubelet's backoff caps out, and still shows up here.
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

#[async_trait]
pub trait Reactor: Send + Sync {
    /// Create or update one object, as `kubectl apply` would.
    ///
    /// The object carries its own kind, so nothing here is compiled in: a test asserts on kinds this
    /// crate has never heard of.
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

    /// Create the test namespace, carrying the labels that identify the run it belongs to.
    ///
    /// The labels are passed in rather than built here: which run and which combination this is are
    /// facts the executor holds, and a reactor that invented them could not agree with the ones on
    /// every other object.
    async fn create_namespace(&self, name: &str, labels: &[(String, String)]) -> Result<()>;
    /// Delete the namespace. A namespace that is already gone is success, not an error — teardown
    /// runs after a failure that may have removed it.
    async fn delete_namespace(&self, name: &str) -> Result<()>;

    /// Run a shell command with `cwd` as its working directory.
    ///
    /// The directory is a parameter rather than inherited from jig's own process, so a `run:` step
    /// resolves `./check.sh` against the case directory the way `manifests:` and `program:` already
    /// do. Inheriting it made a case's paths depend on where jig was started.
    ///
    /// `stdin` is what a `helm:` step feeds its rendered values through, so nothing is written to
    /// disk. `None` leaves the child's stdin closed.
    async fn run_command(
        &self,
        command: &str,
        cwd: &Path,
        stdin: Option<&str>,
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
    /// A method rather than a `run_command` in `teardown.rs` because teardown is where *order*
    /// matters, and a semantic call is what lets the mock record it next to the deletes it has to
    /// interleave with.
    async fn uninstall_release(&self, namespace: &str, release: &str) -> Result<()>;

    /// Delete one object. Absent objects are not an error — teardown races GC by design.
    async fn delete(&self, namespace: &str, resource: &ResourceRef) -> Result<()>;

    /// Whether the namespace is still there, which is how teardown knows it has finished.
    async fn namespace_exists(&self, name: &str) -> Result<bool>;

    /// Every API group/version the cluster serves, e.g. `apps/v1`, `route.openshift.io/v1`.
    ///
    /// Raw data on purpose: what those groups *mean* is `facts::ClusterFacts::detect`, which is pure
    /// and therefore testable without a cluster.
    async fn api_groups(&self) -> Result<Vec<String>>;

    /// Which fields identify the elements of each list in this kind, read from the API's own schema.
    ///
    /// Empty is always a valid answer and means "match every list positionally", so a cluster that
    /// cannot serve its schema degrades to the old behaviour instead of failing assertions.
    async fn list_keys(&self, api_version: &str, kind: &str) -> Result<crate::assertion::ListKeys>;

    /// Warning events in a namespace, newest last.
    ///
    /// Diagnostic only, so a failure here must never mask the failure being diagnosed — callers
    /// report what they got and carry on.
    async fn warning_events(&self, namespace: &str) -> Result<Vec<ClusterEvent>>;

    /// Pods in the namespace that are not Ready, and why. Current state rather than history, so
    /// unlike `warning_events` this cannot go stale while the problem persists.
    async fn unready_pods(&self, namespace: &str) -> Result<Vec<PodTrouble>>;
}

// -- Mock Reactor for testing --

pub struct MockReactor {
    applied: Arc<Mutex<Vec<Value>>>,
    patched: Arc<Mutex<Vec<Value>>>,
    resources: Arc<Mutex<HashMap<String, Value>>>,
    command_results: Arc<Mutex<HashMap<String, CommandOutput>>>,
    namespaces_created: Arc<Mutex<Vec<String>>>,
    namespace_labels: Arc<Mutex<Vec<(String, String)>>>,
    namespaces_deleted: Arc<Mutex<Vec<String>>>,
    namespace_deletion_error: Arc<Mutex<Option<String>>>,
    command_failures: Arc<Mutex<HashMap<String, usize>>>,
    command_successes: Arc<Mutex<HashMap<String, usize>>>,
    /// Command to the attempt number from which it stops returning.
    hanging_commands: Arc<Mutex<HashMap<String, usize>>>,
    unknown_commands_pass: Arc<Mutex<bool>>,
    command_attempts: Arc<Mutex<HashMap<String, usize>>>,
    /// Stdin each command was given, in call order. A `helm:` step's rendered values arrive this
    /// way, so this is how a test reads them back.
    command_stdins: Arc<Mutex<Vec<Option<String>>>>,
    /// Working directory each command was given, in call order. Recorded rather than acted on: the
    /// mock spawns nothing, so this is the only way to test that the executor anchors a `run:` step
    /// to the case directory.
    command_dirs: Arc<Mutex<Vec<std::path::PathBuf>>>,
    delayed_resources: Arc<Mutex<HashMap<String, (Instant, Value)>>>,
    /// Resources that *change* at a point in time — the opposite of `delayed_resources`, which
    /// models something appearing. This models something that was true going wrong, which is the
    /// only way to test a `remains:` window without a cluster.
    changing_resources: Arc<Mutex<HashMap<String, (Instant, Value)>>>,
    /// Live objects per kind: (name, labels). Teardown deletes from here.
    objects: Arc<Mutex<HashMap<KindRef, Vec<MockObject>>>>,
    discoverable_kinds: Arc<Mutex<Vec<KindRef>>>,
    namespace_live: Arc<Mutex<bool>>,
    teardown_log: Arc<Mutex<Vec<String>>>,
    undeletable_kinds: Arc<Mutex<HashSet<KindRef>>>,
    namespace_stuck: Arc<Mutex<bool>>,
    warning_events: Arc<Mutex<Vec<ClusterEvent>>>,
    unready_pods: Arc<Mutex<Vec<PodTrouble>>>,
    list_keys: Arc<Mutex<crate::assertion::ListKeys>>,
    api_groups: Arc<Mutex<Vec<String>>>,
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
            namespaces_created: Arc::new(Mutex::new(Vec::new())),
            namespace_labels: Arc::new(Mutex::new(Vec::new())),
            namespaces_deleted: Arc::new(Mutex::new(Vec::new())),
            namespace_deletion_error: Arc::new(Mutex::new(None)),
            command_failures: Arc::new(Mutex::new(HashMap::new())),
            command_successes: Arc::new(Mutex::new(HashMap::new())),
            hanging_commands: Arc::new(Mutex::new(HashMap::new())),
            unknown_commands_pass: Arc::new(Mutex::new(false)),
            command_attempts: Arc::new(Mutex::new(HashMap::new())),
            command_dirs: Arc::new(Mutex::new(Vec::new())),
            command_stdins: Arc::new(Mutex::new(Vec::new())),
            delayed_resources: Arc::new(Mutex::new(HashMap::new())),
            changing_resources: Arc::new(Mutex::new(HashMap::new())),
            objects: Arc::new(Mutex::new(HashMap::new())),
            discoverable_kinds: Arc::new(Mutex::new(Vec::new())),
            namespace_live: Arc::new(Mutex::new(true)),
            teardown_log: Arc::new(Mutex::new(Vec::new())),
            undeletable_kinds: Arc::new(Mutex::new(HashSet::new())),
            namespace_stuck: Arc::new(Mutex::new(false)),
            warning_events: Arc::new(Mutex::new(Vec::new())),
            unready_pods: Arc::new(Mutex::new(Vec::new())),
            list_keys: Arc::new(Mutex::new(HashMap::default())),
            api_groups: Arc::new(Mutex::new(Vec::new())),
        }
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

    /// Make `command` never return.
    pub fn hang_command(&self, command: &str) {
        self.hang_command_after(command, 0);
    }

    /// Make `command` return normally `attempts` times and then never return again.
    ///
    /// What a `remains:` hold needs: the hold is only entered once the assertion has succeeded, so
    /// a command that hangs from the first call never gets there.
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
    pub fn command_stdins(&self) -> Vec<Option<String>> {
        self.command_stdins
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }

    /// Let any command succeed, including one no test registered.
    ///
    /// The strict default — erroring on an unregistered command — is what catches a test asserting
    /// on a command jig never ran. It cannot be used when the command jig *builds* contains the
    /// generated namespace, since the test has no way to know it in advance.
    pub fn pass_unknown_commands(&self) {
        *self
            .unknown_commands_pass
            .lock()
            .expect("the lock must not be poisoned") = true;
    }

    /// Every command the run tried, in no particular order.
    ///
    /// For asserting on a command jig *builds* rather than one a case wrote — where the point is
    /// the exact string, and the test cannot know it in advance because it contains an absolute
    /// path.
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

/// Understands only the two selector forms teardown uses: `key=value` and `key notin (value)`.
fn mock_selector_matches(selector: Option<&str>, labels: &HashMap<String, String>) -> bool {
    let Some(selector) = selector else {
        return true;
    };

    if let Some((key, value)) = selector.split_once(" notin (") {
        let value = value.trim_end_matches(')');
        return labels.get(key.trim()).map(String::as_str) != Some(value);
    }

    match selector.split_once('=') {
        Some((key, value)) => labels.get(key.trim()).map(String::as_str) == Some(value.trim()),
        None => true,
    }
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

    async fn create_namespace(&self, name: &str, labels: &[(String, String)]) -> Result<()> {
        self.namespaces_created
            .lock()
            .expect("the lock must not be poisoned")
            .push(name.to_string());
        self.namespace_labels
            .lock()
            .expect("the lock must not be poisoned")
            .extend(labels.iter().cloned());
        Ok(())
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
        if !*self
            .namespace_stuck
            .lock()
            .expect("the lock must not be poisoned")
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
        Ok(())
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

    async fn namespace_exists(&self, _name: &str) -> Result<bool> {
        Ok(*self
            .namespace_live
            .lock()
            .expect("the lock must not be poisoned"))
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
        stdin: Option<&str>,
    ) -> Result<CommandOutput> {
        self.command_stdins
            .lock()
            .expect("the lock must not be poisoned")
            .push(stdin.map(str::to_string));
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
            std::future::pending::<()>().await;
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
