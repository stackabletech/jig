//! An in-memory [`Reactor`] for tests: set up what the cluster holds and how commands answer, then
//! read back what jig did to it.
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use async_trait::async_trait;
use yaml_serde::Value;

use super::{
    ClusterEvent, CommandCutOff, CommandOutput, DeleteGrace, Instance, KindRef, LabelledObject,
    LabelledObjects, NamespaceCondition, PodStates, PodTrouble, ProbeFailure, ProbeFailureKind,
    Reactor, Remaining, RemainingObject, ResourceRef, ResourceScope, ServiceAccountClient, Stdin,
};
use crate::interrupt::OnInterrupt;

pub struct MockReactor {
    /// Shared with every reactor [`Reactor::as_service_account`] hands out, so a test reads what
    /// each identity did in one place.
    state: Arc<Mutex<MockState>>,
    /// `<namespace>/<name>` of the ServiceAccount this reactor acts as, `None` for jig's own.
    identity: Option<String>,
}

/// Behind one lock, so a method that reads two fields sees them consistent. A method holding it
/// must not call another that takes it, and must let go of it before an `.await`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is an independent switch a test flips, not a state of one machine"
)]
struct MockState {
    applied: Vec<Value>,
    patched: Vec<Value>,
    resources: HashMap<String, Value>,
    command_results: HashMap<String, CommandOutput>,
    /// Results for any command starting with the key, for a command that embeds the generated
    /// namespace. An exact result wins.
    prefix_results: Vec<(String, CommandOutput)>,
    /// As `prefix_results`, for the end of the command.
    suffix_results: Vec<(String, CommandOutput)>,
    namespaces_created: Vec<String>,
    namespace_labels: Vec<(String, String)>,
    namespaces_deleted: Vec<String>,
    namespace_deletion_error: Option<String>,
    /// Releases whose uninstall fails, with the error it fails with.
    release_uninstall_errors: HashMap<String, String>,
    /// Releases whose uninstall never finishes on its own, as with a pre-delete hook that hangs.
    hanging_uninstalls: HashSet<String>,
    command_failures: HashMap<String, usize>,
    /// As `command_failures`, for any command starting with the prefix.
    prefix_failures: Vec<(String, usize)>,
    command_successes: HashMap<String, usize>,
    /// Command to the attempt number from which it stops returning.
    hanging_commands: HashMap<String, usize>,
    hanging_output: HashMap<String, (String, String)>,
    /// As `hanging_commands`, for any command starting with the prefix.
    hanging_prefixes: Vec<(String, usize)>,
    /// `patch` never returns.
    patch_hangs: bool,
    /// `Kind/name` of objects whose apply and patch the API server refuses, with its answer.
    refusals: HashMap<String, (u16, String)>,
    /// Kinds whose `list` is answered with 403.
    forbidden_lists: Vec<String>,
    /// `Kind/name` of objects whose `get` and `resource_exists` are answered with 403.
    forbidden_gets: Vec<String>,
    /// `pods` and `warning_events` never return.
    cluster_reads_hang: bool,
    /// How many of the next `create_namespace` calls panic.
    panicking_namespace_creations: usize,
    interrupting_commands: HashSet<String>,
    /// `Kind/name` of objects whose `get` sets the interrupt flag.
    interrupting_gets: HashSet<String>,
    unknown_commands_pass: bool,
    command_attempts: HashMap<String, usize>,
    /// Stdin each command was given, in call order. A `helm:` step's rendered values arrive this
    /// way, so this is how a test reads them back.
    command_stdins: Vec<Stdin>,
    /// Each command run, in call order.
    command_log: Vec<String>,
    /// `apply`, `patch` and `delete` calls in order, as `<call> <Kind>/<name> in <namespace>`, and
    /// what a ServiceAccount's reactor did, each ending in `as <namespace>/<name>`.
    requests: Vec<String>,
    /// Each token requested, as `<namespace>/<name>`, with its lifetime.
    token_requests: Vec<(String, Duration)>,
    /// Ends of `<namespace>/<name>`: the token request of an account whose name ends so fails.
    token_failures: Vec<String>,
    /// What every token is issued for, as an API server capping its expiration does, instead of
    /// the lifetime asked for.
    token_cap: Option<Duration>,
    /// `(end of <namespace>/<name>, Kind/name, message)`: an account's apply and patch of the
    /// object are answered with 403 and the message.
    forbidden_as: Vec<(String, String, String)>,
    /// Each `get`, as `<Kind>/<name> in <namespace>`.
    reads: Vec<String>,
    /// Working directory each command was given, in call order. Recorded rather than acted on: the
    /// mock spawns nothing, so this is the only way to test that the executor anchors a `run:` step
    /// to the case directory.
    command_dirs: Vec<std::path::PathBuf>,
    delayed_resources: HashMap<String, (Instant, Value)>,
    /// Resources that *change* at a point in time: the opposite of `delayed_resources`, which
    /// models something appearing. This models something that was true going wrong, which is the
    /// only way to test a `remains:` window without a cluster.
    changing_resources: HashMap<String, (Instant, Value)>,
    /// What comes back, and after how long, once `delete` removes the resource under the key.
    recreations: HashMap<String, (Duration, Value)>,
    /// Live objects per kind: (name, labels). Teardown deletes from here.
    objects: HashMap<KindRef, Vec<MockObject>>,
    discoverable_kinds: Vec<KindRef>,
    namespace_live: bool,
    teardown_log: Vec<String>,
    undeletable_kinds: HashSet<KindRef>,
    namespace_stuck: bool,
    /// Existence checks after the delete that still find the namespace.
    namespace_lingering: usize,
    namespace_conditions: Vec<NamespaceCondition>,
    /// Status checks left that report `namespace_conditions`. `None` reports them on every one.
    namespace_conditions_checks: Option<usize>,
    warning_events: Vec<ClusterEvent>,
    /// Warning Events of the namespaces whose name ends in the first field only.
    warning_events_in: Vec<(String, ClusterEvent)>,
    pods: PodStates,
    /// By pod and container, whichever instance is asked for. A container not in here has no log.
    logs: HashMap<(String, String), String>,
    /// As `logs`, served in place of it once the instant has passed, as for a container writing
    /// another line.
    later_logs: HashMap<(String, String), (Instant, String)>,
    list_keys: crate::assertion::ListKeys,
    api_groups: Vec<String>,
    /// Kinds `scope_of` reports as cluster-scoped. Everything else is namespaced, which is the common
    /// case a test does not have to set up.
    cluster_scoped_kinds: HashSet<String>,
    cluster_list_problems: Vec<String>,
    /// Kinds `scope_of` and `serves` fail to resolve, as discovery does when it is refused.
    scope_unresolvable_kinds: HashSet<String>,
    /// Kinds the cluster does not serve: `serves` answers false and `scope_of` fails.
    unserved_kinds: HashSet<String>,
    /// Kinds `serves` answers false for until it has been asked the given number of times, as for a
    /// CRD that is not Established yet.
    served_after: HashMap<String, usize>,
    /// The API server does not answer: `check_reachable` and `create_namespace` fail.
    unreachable: bool,
    namespace_contents_error: Option<String>,
    /// What `remaining_objects` answers instead of the objects added with `add_object`, after how
    /// long. An `Err` makes the call fail.
    remaining: Option<(Duration, std::result::Result<Remaining, String>)>,
    /// How long `dump_namespace` takes, and what it reports as not written.
    dump: (Duration, Vec<String>),
    dump_files: Vec<(String, Vec<u8>)>,
    /// Commands containing the text get each answer in turn, then the last one again. The first
    /// text a command contains decides.
    containing_results: Vec<(String, std::collections::VecDeque<CommandOutput>)>,
    /// Command to the number of invocations after which it gets the result, or fails to run with
    /// the error.
    later_command_results: HashMap<String, (usize, std::result::Result<CommandOutput, String>)>,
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
            identity: None,
            state: Arc::new(Mutex::new(MockState {
                applied: Vec::new(),
                patched: Vec::new(),
                resources: HashMap::new(),
                command_results: HashMap::new(),
                prefix_results: Vec::new(),
                suffix_results: Vec::new(),
                namespaces_created: Vec::new(),
                namespace_labels: Vec::new(),
                namespaces_deleted: Vec::new(),
                namespace_deletion_error: None,
                release_uninstall_errors: HashMap::new(),
                hanging_uninstalls: HashSet::new(),
                command_failures: HashMap::new(),
                prefix_failures: Vec::new(),
                command_successes: HashMap::new(),
                hanging_commands: HashMap::new(),
                hanging_output: HashMap::new(),
                hanging_prefixes: Vec::new(),
                patch_hangs: false,
                refusals: HashMap::new(),
                forbidden_lists: Vec::new(),
                forbidden_gets: Vec::new(),
                cluster_reads_hang: false,
                panicking_namespace_creations: 0,
                interrupting_commands: HashSet::new(),
                interrupting_gets: HashSet::new(),
                unknown_commands_pass: false,
                command_attempts: HashMap::new(),
                command_dirs: Vec::new(),
                command_stdins: Vec::new(),
                command_log: Vec::new(),
                requests: Vec::new(),
                token_requests: Vec::new(),
                token_failures: Vec::new(),
                token_cap: None,
                forbidden_as: Vec::new(),
                reads: Vec::new(),
                delayed_resources: HashMap::new(),
                changing_resources: HashMap::new(),
                recreations: HashMap::new(),
                objects: HashMap::new(),
                discoverable_kinds: Vec::new(),
                namespace_live: true,
                teardown_log: Vec::new(),
                undeletable_kinds: HashSet::new(),
                namespace_stuck: false,
                namespace_lingering: 0,
                namespace_conditions: Vec::new(),
                namespace_conditions_checks: None,
                warning_events: Vec::new(),
                warning_events_in: Vec::new(),
                pods: PodStates::default(),
                logs: HashMap::new(),
                later_logs: HashMap::new(),
                list_keys: HashMap::default(),
                api_groups: Vec::new(),
                cluster_scoped_kinds: HashSet::new(),
                cluster_list_problems: Vec::new(),
                scope_unresolvable_kinds: HashSet::new(),
                unserved_kinds: HashSet::new(),
                served_after: HashMap::new(),
                unreachable: false,
                namespace_contents_error: None,
                remaining: None,
                dump: (Duration::ZERO, Vec::new()),
                dump_files: Vec::new(),
                containing_results: Vec::new(),
                later_command_results: HashMap::new(),
            })),
        }
    }

    /// Make the token request fail for every ServiceAccount whose `<namespace>/<name>` ends in
    /// `account`, as for one that does not exist. An end, since the namespace is generated.
    pub fn fail_token_request(&self, account: &str) {
        self.state().token_failures.push(account.to_string());
    }

    /// Issue every token valid for `cap`, whatever the lifetime asked for.
    pub fn cap_tokens(&self, cap: Duration) {
        self.state().token_cap = Some(cap);
    }

    /// Each token requested, as `<namespace>/<name>`, with the lifetime asked for.
    pub fn token_requests(&self) -> Vec<(String, Duration)> {
        self.state().token_requests.clone()
    }

    /// Make the API server answer with 403 and `message` the apply and patch of `Kind/name` by
    /// every ServiceAccount whose `<namespace>/<name>` ends in `account`, as RBAC refuses it.
    pub fn forbid_as(&self, account: &str, kind: &str, name: &str, message: &str) {
        self.state().forbidden_as.push((
            account.to_string(),
            format!("{kind}/{name}"),
            message.to_string(),
        ));
    }

    /// ` as <namespace>/<name>` for a ServiceAccount's reactor, empty for jig's own.
    fn acting_as(&self) -> String {
        self.identity
            .as_ref()
            .map_or_default(|identity| format!(" as {identity}"))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.state.lock().expect("the lock must not be poisoned")
    }

    /// Make `dump_namespace` take `delay` and then report `problems`.
    pub fn set_dump(&self, delay: Duration, problems: &[&str]) {
        self.state().dump = (delay, problems.iter().map(ToString::to_string).collect());
    }

    /// Make `dump_namespace` write `contents` to `path` under the dump directory, as a pod log
    /// would be.
    pub fn set_dump_file(&self, path: &str, contents: &[u8]) {
        self.state()
            .dump_files
            .push((path.to_string(), contents.to_vec()));
    }

    /// Make the API server stop answering, from the next call on.
    pub fn make_unreachable(&self) {
        self.state().unreachable = true;
    }

    fn is_unreachable(&self) -> bool {
        self.state().unreachable
    }

    /// Make `remaining_objects` take `delay` and then answer `remaining`, or fail with the error.
    pub fn set_remaining(&self, delay: Duration, remaining: std::result::Result<Remaining, &str>) {
        self.state().remaining = Some((delay, remaining.map_err(ToString::to_string)));
    }

    /// Make `namespace_contents` fail, as it does when a kind cannot be listed.
    pub fn fail_namespace_contents(&self, error: &str) {
        self.state().namespace_contents_error = Some(error.to_string());
    }

    /// Make `scope_of` report `kind` as cluster-scoped.
    pub fn mark_cluster_scoped(&self, kind: &str) {
        self.state().cluster_scoped_kinds.insert(kind.to_string());
    }

    /// What `labelled_cluster_objects` reports as not listed.
    pub fn set_cluster_list_problems(&self, problems: &[&str]) {
        self.state().cluster_list_problems = problems.iter().map(ToString::to_string).collect();
    }

    /// Make `scope_of` and `serves` fail for `kind`, as discovery does when it is refused.
    pub fn mark_scope_unresolvable(&self, kind: &str) {
        self.state()
            .scope_unresolvable_kinds
            .insert(kind.to_string());
    }

    /// Make the cluster not serve `kind`, as for a CRD that is not installed.
    pub fn mark_not_served(&self, kind: &str) {
        self.state().unserved_kinds.insert(kind.to_string());
    }

    /// The cluster serves `kind` only from the `checks + 1`th time `serves` or `scope_of` asks.
    pub fn serve_after(&self, kind: &str, checks: usize) {
        self.state().served_after.insert(kind.to_string(), checks);
    }

    /// What the cluster claims to serve, for tests of fact detection.
    pub fn set_api_groups(&self, groups: &[&str]) {
        self.state().api_groups = groups
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
    }

    /// Which lists this mock claims are identified by key, for tests of by-key matching.
    pub fn set_list_keys(&self, keys: crate::assertion::ListKeys) {
        self.state().list_keys = keys;
    }

    /// What the cluster would report as going wrong, for tests that check diagnostics are reported.
    pub fn set_warning_events(&self, events: &[ClusterEvent]) {
        self.state().warning_events = events.to_vec();
    }

    /// Warning Events only the namespaces whose name ends in `suffix` report, such as
    /// `-tenant` for a case's `namespaces: [tenant]`.
    pub fn set_warning_events_in(&self, suffix: &str, events: &[ClusterEvent]) {
        self.state().warning_events_in.extend(
            events
                .iter()
                .map(|event| (suffix.to_string(), event.clone())),
        );
    }

    pub fn set_unready_pods(&self, pods: &[PodTrouble]) {
        self.state().pods.unready = pods.to_vec();
    }

    /// Each pod with how long ago it became Ready.
    pub fn set_ready_pods(&self, pods: &[(&str, Duration)]) {
        self.state().pods.ready_for = pods
            .iter()
            .map(|(pod, ago)| ((*pod).to_string(), *ago))
            .collect();
    }

    /// Each image a pod's container runs, with the `imageID` its status reports.
    pub fn set_pod_images(&self, images: &[(&str, &str)]) {
        let mut pods =
            std::collections::BTreeMap::<String, std::collections::BTreeSet<String>>::new();
        for (image, id) in images {
            pods.entry((*image).to_string())
                .or_default()
                .insert((*id).to_string());
        }
        self.state().pods.images = pods;
    }

    /// Returned whole by `log_tail`, whatever number of lines is asked for.
    pub fn set_log(&self, pod: &str, container: &str, log: &str) {
        self.state()
            .logs
            .insert((pod.to_string(), container.to_string()), log.to_string());
    }

    /// The log `log_head` serves once `delay` has passed, in place of what `set_log` gave.
    pub fn set_log_after(&self, pod: &str, container: &str, delay: Duration, log: &str) {
        self.state().later_logs.insert(
            (pod.to_string(), container.to_string()),
            (Instant::now() + delay, log.to_string()),
        );
    }

    /// Objects of these kinds survive deletion, like a pod wedged on a CSI mount.
    pub fn set_undeletable_kinds(&self, kinds: &[KindRef]) {
        self.state().undeletable_kinds = kinds.iter().cloned().collect();
    }

    /// The namespace accepts the delete but never actually goes away.
    pub fn keep_namespace_terminating(&self) {
        self.state().namespace_stuck = true;
    }

    /// The namespace accepts the delete and goes away after `checks` more existence checks.
    pub fn keep_namespace_terminating_for(&self, checks: usize) {
        self.state().namespace_lingering = checks;
    }

    /// The conditions `namespace_status` reports for as long as the namespace is there.
    pub fn set_namespace_conditions(&self, conditions: &[(&str, &str)]) {
        self.state().namespace_conditions = conditions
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
        self.state().namespace_conditions_checks = Some(checks);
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
        self.state()
            .objects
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
        self.state().discoverable_kinds = kinds.to_vec();
    }

    pub fn live_objects(&self, kind: &KindRef) -> Vec<String> {
        self.state()
            .objects
            .get(kind)
            .map_or_default(|objects| objects.iter().map(|o| o.name.clone()).collect())
    }

    /// Ordered record of the teardown operations performed, for asserting sequence.
    pub fn teardown_log(&self) -> Vec<String> {
        self.state().teardown_log.clone()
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
        self.state()
            .delayed_resources
            .insert(key, (Instant::now() + delay, value));
    }

    /// Serve the resource as set until `delay` has passed, then serve `value` instead. Models an
    /// operator acting when it should not have: the failure a `remains:` window exists to catch.
    pub fn change_resource_after(
        &self,
        api_version: &str,
        kind: &str,
        name: &str,
        delay: Duration,
        value: Value,
    ) {
        let key = format!("{api_version}/{kind}/{name}");
        self.state()
            .changing_resources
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
        self.state().recreations.insert(key, (delay, value));
    }

    /// Let `command` exit 0 for its first `successes` invocations, then exit 1 for good. The
    /// mirror of `fail_command_times`, for the same reason `change_resource_after` mirrors
    /// `set_resource_after`.
    pub fn fail_command_after(&self, command: &str, successes: usize) {
        self.state()
            .command_successes
            .insert(command.to_string(), successes);
    }

    /// Make `command` exit 1 for its first `times` invocations, then behave normally. Models a
    /// check that is legitimately false right after a deploy and becomes true shortly after.
    pub fn fail_command_times(&self, command: &str, times: usize) {
        self.state()
            .command_failures
            .insert(command.to_string(), times);
    }

    /// [`Self::fail_command_times`] for every command starting with `prefix`, counted together, for
    /// a command that embeds the generated namespace.
    pub fn fail_commands_starting_with_times(&self, prefix: &str, times: usize) {
        self.state()
            .prefix_failures
            .push((prefix.to_string(), times));
    }

    /// Make `command` never exit: it fails with [`CommandCutOff`] at the caller's deadline, and
    /// without one it never returns.
    pub fn hang_command(&self, command: &str) {
        self.hang_command_after(command, 0);
    }

    /// [`Self::hang_command`], with `stdout` and `stderr` as what it wrote before the deadline.
    pub fn hang_command_printing(&self, command: &str, stdout: &str, stderr: &str) {
        self.hang_command(command);
        self.state().hanging_output.insert(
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
        self.state()
            .hanging_commands
            .insert(command.to_string(), attempts + 1);
    }

    /// [`Self::hang_command`] for every command starting with `prefix`, such as one that embeds
    /// the generated namespace.
    pub fn hang_commands_starting_with(&self, prefix: &str) {
        self.hang_commands_starting_with_after(prefix, 0);
    }

    /// [`Self::hang_command_after`] for every command starting with `prefix`.
    pub fn hang_commands_starting_with_after(&self, prefix: &str, attempts: usize) {
        self.state()
            .hanging_prefixes
            .push((prefix.to_string(), attempts + 1));
    }

    /// Make the next `create_namespace` panic, as a bug anywhere under a combination would.
    pub fn panic_on_next_namespace_creation(&self) {
        self.state().panicking_namespace_creations += 1;
    }

    /// Make the API server refuse every apply and patch of `Kind/name` with `code` and `message`,
    /// as a CRD's validation or an admission webhook would. A refused apply creates nothing.
    pub fn refuse(&self, kind: &str, name: &str, code: u16, message: &str) {
        self.state()
            .refusals
            .insert(format!("{kind}/{name}"), (code, message.to_string()));
    }

    /// The rest of `patch` and `patch_status` once the request is recorded: a refusal set up for
    /// the object, or the patch merged into a resource set with `set_resource`.
    async fn take_patch(&self, resource: &Value) -> Result<()> {
        if let Some(refused) = self.refusal(resource, "patch") {
            return Err(refused);
        }
        let hangs = {
            let mut state = self.state();
            state.patched.push(resource.clone());
            // A resource set with `set_resource` takes the patch, so a later `get` sees it.
            let key = format!(
                "{}/{}/{}",
                resource
                    .get("apiVersion")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                resource
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                resource
                    .get("metadata")
                    .and_then(|m| m.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            );
            if let Some(stored) = state.resources.get_mut(&key) {
                merge_patch(stored, resource);
            }
            state.patch_hangs
        };
        if hangs {
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    fn record_request(&self, call: &str, namespace: &str, resource: &Value) {
        let field =
            |value: Option<&Value>| value.and_then(Value::as_str).unwrap_or("?").to_string();
        let kind = field(resource.get("kind"));
        let name = field(resource.get("metadata").and_then(|m| m.get("name")));
        let acting_as = self.acting_as();
        self.state()
            .requests
            .push(format!("{call} {kind}/{name} in {namespace}{acting_as}"));
    }

    /// The refusal set up with `refuse` for the object `resource` names, as the API server's error.
    fn refusal(&self, resource: &Value, request: &str) -> Option<anyhow::Error> {
        let kind = resource.get("kind")?.as_str()?;
        let name = resource.get("metadata")?.get("name")?.as_str()?;
        let object = format!("{kind}/{name}");
        if let Some(identity) = &self.identity
            && let Some(message) = self
                .state()
                .forbidden_as
                .iter()
                .find(|(account, forbidden, _)| {
                    identity.ends_with(account.as_str()) && *forbidden == object
                })
                .map(|(_, _, message)| message.clone())
        {
            return Some(anyhow::Error::new(super::Refused {
                request: format!("failed to {request} {kind}/{name}"),
                code: 403,
                reason: "Forbidden".to_string(),
                message,
            }));
        }
        let (code, message) = self
            .state()
            .refusals
            .get(&format!("{kind}/{name}"))?
            .clone();
        Some(anyhow::Error::new(super::Refused {
            request: format!("failed to {request} {kind}/{name}"),
            code,
            reason: "Invalid".to_string(),
            message,
        }))
    }

    /// Make every `list` of `kind` fail with 403, as for an identity RBAC does not let read it.
    pub fn forbid_list(&self, kind: &str) {
        self.state().forbidden_lists.push(kind.to_string());
    }

    /// Make `get` and `resource_exists` of `Kind/name` fail with 403, in every namespace, as for an
    /// identity RBAC does not let read it.
    pub fn forbid_get(&self, kind: &str, name: &str) {
        self.state().forbidden_gets.push(format!("{kind}/{name}"));
    }

    /// Make `patch` never return, as an API server that accepts a request and never answers.
    pub fn hang_patches(&self) {
        self.state().patch_hangs = true;
    }

    /// Make `pods` and `warning_events` never return, as an API server that stopped answering.
    pub fn hang_cluster_reads(&self) {
        self.state().cluster_reads_hang = true;
    }

    /// Make uninstalling `release` run until its deadline, then fail.
    pub fn hang_release_uninstall(&self, release: &str) {
        self.state().hanging_uninstalls.insert(release.to_string());
    }

    /// The working directory of each command run, in call order.
    pub fn command_dirs(&self) -> Vec<std::path::PathBuf> {
        self.state().command_dirs.clone()
    }

    /// The stdin of each command run, in call order.
    pub fn command_stdins(&self) -> Vec<Stdin> {
        self.state().command_stdins.clone()
    }

    /// Set the process-global interrupt flag while `command` runs, which still finishes normally.
    /// Models a signal that arrives during a step that then succeeds.
    pub fn interrupt_during_command(&self, command: &str) {
        self.state()
            .interrupting_commands
            .insert(command.to_string());
    }

    /// Set the process-global interrupt flag when the object `kind`/`name` is read, which still
    /// answers as it otherwise would.
    pub fn interrupt_during_get(&self, kind: &str, name: &str) {
        self.state()
            .interrupting_gets
            .insert(format!("{kind}/{name}"));
    }

    /// Let any command succeed, including one no test registered.
    ///
    /// The strict default catches a test asserting on a command jig never ran, but cannot be used
    /// when the command jig builds contains the generated namespace.
    pub fn pass_unknown_commands(&self) {
        self.state().unknown_commands_pass = true;
    }

    /// Every command the run tried, in no particular order.
    ///
    /// For asserting on a command jig builds, whose exact string the test cannot know in advance.
    /// Every command run, in call order, repeats included.
    pub fn command_log(&self) -> Vec<String> {
        self.state().command_log.clone()
    }

    /// Each `apply`, `patch` and `delete`, in call order, as `<call> <Kind>/<name> in <namespace>`.
    pub fn requests(&self) -> Vec<String> {
        self.state().requests.clone()
    }

    /// Each `get`, in call order, as `<Kind>/<name> in <namespace>`.
    pub fn reads(&self) -> Vec<String> {
        self.state().reads.clone()
    }

    pub fn commands(&self) -> Vec<String> {
        self.state().command_attempts.keys().cloned().collect()
    }

    pub fn command_attempts(&self, command: &str) -> usize {
        self.state()
            .command_attempts
            .get(command)
            .copied()
            .unwrap_or(0)
    }

    pub fn fail_release_uninstall(&self, release: &str, error: &str) {
        self.state()
            .release_uninstall_errors
            .insert(release.to_string(), error.to_string());
    }

    pub fn fail_namespace_deletion(&self, error: &str) {
        self.state().namespace_deletion_error = Some(error.to_string());
    }

    pub fn set_resource(&self, api_version: &str, kind: &str, name: &str, value: Value) {
        let key = format!("{api_version}/{kind}/{name}");
        self.state().resources.insert(key, value);
    }

    pub fn remove_resource(&self, api_version: &str, kind: &str, name: &str) {
        let key = format!("{api_version}/{kind}/{name}");
        self.state().resources.remove(&key);
    }

    pub fn set_command_result(&self, command: &str, exit_code: i32, stdout: &str, stderr: &str) {
        self.state().command_results.insert(
            command.to_string(),
            CommandOutput {
                exit_code,
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
            },
        );
    }

    /// Answer `command` as it otherwise would for its first `invocations` runs, and from then on
    /// with `later`: `(exit code, stdout, stderr)`, or the error running it fails with.
    pub fn change_command_result_after(
        &self,
        command: &str,
        invocations: usize,
        later: std::result::Result<(i32, &str, &str), &str>,
    ) {
        let later = later
            .map(|(exit_code, stdout, stderr)| CommandOutput {
                exit_code,
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
            })
            .map_err(str::to_string);
        self.state()
            .later_command_results
            .insert(command.to_string(), (invocations, later));
    }

    /// As `set_command_result`, for every command that starts with `prefix`.
    pub fn set_command_result_for_prefix(
        &self,
        prefix: &str,
        exit_code: i32,
        stdout: &str,
        stderr: &str,
    ) {
        self.state().prefix_results.push((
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
        self.state().suffix_results.push((
            suffix.to_string(),
            CommandOutput {
                exit_code,
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
            },
        ));
    }

    /// Answers every command containing `text` with each of `answers` in turn, `(exit code, stdout,
    /// stderr)`, and with the last one from then on. Checked after exact, prefix and suffix
    /// results.
    pub fn answer_commands_containing(&self, text: &str, answers: &[(i32, &str, &str)]) {
        let answers = answers
            .iter()
            .map(|(exit_code, stdout, stderr)| CommandOutput {
                exit_code: *exit_code,
                stdout: (*stdout).to_string(),
                stderr: (*stderr).to_string(),
            })
            .collect();
        self.state()
            .containing_results
            .push((text.to_string(), answers));
    }

    pub fn applied_resources(&self) -> Vec<Value> {
        self.state().applied.clone()
    }

    /// Kept apart from `applied_resources`: a patch is a partial object and asserting it applied in
    /// the same list as a whole one would not distinguish "patched the cluster" from "replaced it".
    pub fn patched_resources(&self) -> Vec<Value> {
        self.state().patched.clone()
    }

    pub fn created_namespaces(&self) -> Vec<String> {
        self.state().namespaces_created.clone()
    }

    /// The labels the namespace was created with, so a test can assert on the run's identity rather
    /// than only that a namespace happened.
    pub fn namespace_labels(&self) -> Vec<(String, String)> {
        self.state().namespace_labels.clone()
    }

    pub fn deleted_namespaces(&self) -> Vec<String> {
        self.state().namespaces_deleted.clone()
    }
}

impl Default for MockReactor {
    fn default() -> Self {
        Self::new()
    }
}

/// A JSON merge patch (RFC 7386): mappings merge, a null removes the key, anything else replaces.
fn merge_patch(target: &mut Value, patch: &Value) {
    let Some(patch) = patch.as_mapping() else {
        *target = patch.clone();
        return;
    };
    if !target.is_mapping() {
        *target = Value::Mapping(yaml_serde::Mapping::new());
    }
    let target = target.as_mapping_mut().expect("made a mapping above");
    for (key, value) in patch {
        if value.is_null() {
            target.remove(key);
        } else {
            merge_patch(target.entry(key.clone()).or_insert(Value::Null), value);
        }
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
        .map_or_default(|labels| {
            labels
                .iter()
                .filter_map(|(k, v)| Some((k.as_str()?.to_string(), v.as_str()?.to_string())))
                .collect()
        })
}

#[async_trait]
impl Reactor for MockReactor {
    async fn apply(&self, namespace: &str, resource: &Value) -> Result<()> {
        self.record_request("apply", namespace, resource);
        if let Some(refused) = self.refusal(resource, "apply") {
            return Err(refused);
        }
        let mut state = self.state();
        state.applied.push(resource.clone());
        // Only a Lease becomes readable: a run reads its Lease back, while a test of any other kind
        // sets up with `set_resource` what the cluster answers, which an apply must not overwrite.
        if let (Some("coordination.k8s.io/v1"), Some("Lease"), Some(name)) = (
            resource.get("apiVersion").and_then(Value::as_str),
            resource.get("kind").and_then(Value::as_str),
            resource
                .get("metadata")
                .and_then(|metadata| metadata.get("name"))
                .and_then(Value::as_str),
        ) {
            let key = format!("coordination.k8s.io/v1/Lease/{name}");
            state.resources.insert(key, resource.clone());
        }
        Ok(())
    }

    async fn patch(&self, namespace: &str, resource: &Value) -> Result<()> {
        self.record_request("patch", namespace, resource);
        self.take_patch(resource).await
    }

    async fn patch_status(&self, namespace: &str, resource: &Value) -> Result<()> {
        self.record_request("patch status of", namespace, resource);
        self.take_patch(resource).await
    }

    async fn get(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<Value> {
        let mut state = self.state();
        state.reads.push(format!("{kind}/{name} in {namespace}"));
        let key = format!("{api_version}/{kind}/{name}");
        if state.interrupting_gets.contains(&format!("{kind}/{name}")) {
            crate::interrupt::mark_interrupted();
        }
        if state.forbidden_gets.contains(&format!("{kind}/{name}")) {
            return Err(anyhow::Error::new(super::Refused {
                request: format!("failed to get {kind}/{name}"),
                code: 403,
                reason: "Forbidden".to_string(),
                message: format!("{kind} {name} is forbidden"),
            }));
        }

        if let Some((ready_at, value)) = state.delayed_resources.get(&key) {
            return if Instant::now() >= *ready_at {
                Ok(value.clone())
            } else {
                Err(anyhow::anyhow!("resource not ready yet: {key}"))
            };
        }

        if let Some((changes_at, value)) = state.changing_resources.get(&key)
            && Instant::now() >= *changes_at
        {
            return Ok(value.clone());
        }

        state
            .resources
            .get(&key)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("resource not found: {key}"))
    }

    async fn scope_of(&self, api_version: &str, kind: &str) -> Result<ResourceScope> {
        if !self.serves(api_version, kind).await? {
            anyhow::bail!("failed to discover API resource for {api_version}/{kind}");
        }
        if self.state().cluster_scoped_kinds.contains(kind) {
            Ok(ResourceScope::Cluster)
        } else {
            Ok(ResourceScope::Namespaced)
        }
    }

    async fn serves(&self, api_version: &str, kind: &str) -> Result<bool> {
        let mut state = self.state();
        if state.scope_unresolvable_kinds.contains(kind) {
            anyhow::bail!("failed to discover API resource for {api_version}/{kind}");
        }
        if let Some(remaining) = state.served_after.get_mut(kind)
            && *remaining > 0
        {
            *remaining -= 1;
            return Ok(false);
        }
        Ok(!state.unserved_kinds.contains(kind))
    }

    async fn create_namespace(&self, name: &str, labels: &[(String, String)]) -> Result<String> {
        // Outside the lock, or the panic poisons it for every combination after this one.
        let panics = {
            let mut state = self.state();
            let panics = state.panicking_namespace_creations > 0;
            state.panicking_namespace_creations =
                state.panicking_namespace_creations.saturating_sub(1);
            panics
        };
        assert!(!panics, "mock: creating namespace {name} panicked");
        let mut state = self.state();
        if state.unreachable {
            anyhow::bail!("failed to create namespace: {name}: mock: connection refused");
        }
        state.namespaces_created.push(name.to_string());
        state.namespace_labels.extend(labels.iter().cloned());
        // Stable per name, so a test asserting on the ownerReference knows what to expect.
        Ok(format!("uid-{name}"))
    }

    async fn as_service_account(
        &self,
        namespace: &str,
        name: &str,
        lifetime: Duration,
    ) -> Result<ServiceAccountClient> {
        let identity = format!("{namespace}/{name}");
        {
            let mut state = self.state();
            state.token_requests.push((identity.clone(), lifetime));
            if state
                .token_failures
                .iter()
                .any(|account| identity.ends_with(account.as_str()))
            {
                anyhow::bail!(
                    "failed to request a token for ServiceAccount {identity}: serviceaccounts \
                     \"{name}\" not found"
                );
            }
        }
        Ok(ServiceAccountClient {
            token: format!("mock-token-of-{name}-0123456789"),
            valid_for: self.state().token_cap.unwrap_or(lifetime),
            reactor: Arc::new(Self {
                state: self.state.clone(),
                identity: Some(identity),
            }),
        })
    }

    async fn delete_namespace(&self, name: &str) -> Result<()> {
        let mut state = self.state();
        if let Some(error) = state.namespace_deletion_error.clone() {
            return Err(anyhow::anyhow!(error));
        }
        state.namespaces_deleted.push(name.to_string());
        state.teardown_log.push("delete_namespace".to_string());
        let lingering = state.namespace_lingering;
        if !state.namespace_stuck && lingering == 0 {
            state.namespace_live = false;
        }
        Ok(())
    }

    async fn discover_kinds(&self, group_suffix: &str) -> Result<Vec<KindRef>> {
        Ok(self
            .state()
            .discoverable_kinds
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
        Ok(self.state().objects.get(kind).map_or_default(|objects| {
            objects
                .iter()
                .filter(|o| mock_selector_matches(label_selector, &o.labels))
                .map(|o| o.name.clone())
                .collect()
        }))
    }

    async fn unowned_names(&self, _namespace: &str, kind: &KindRef) -> Result<Vec<String>> {
        Ok(self.state().objects.get(kind).map_or_default(|objects| {
            objects
                .iter()
                .filter(|o| o.owned_by.is_none())
                .map(|o| o.name.clone())
                .collect()
        }))
    }

    async fn uninstall_release(
        &self,
        _namespace: &str,
        release: &str,
        deadline: Instant,
    ) -> Result<()> {
        let started = Instant::now();
        let hangs = {
            let mut state = self.state();
            state
                .teardown_log
                .push(format!("uninstall_release {release}"));
            if let Some(error) = state.release_uninstall_errors.get(release) {
                anyhow::bail!("helm uninstall {release} failed: {error}");
            }
            state.hanging_uninstalls.contains(release)
        };
        if hangs {
            tokio::time::sleep_until(deadline.into()).await;
            let cut_off = CommandCutOff {
                ran_for: started.elapsed(),
                stdout: String::new(),
                stderr: String::new(),
                killed: false,
            };
            anyhow::bail!("helm uninstall {release} {cut_off}");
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
        let state = self.state();
        // As discovery fails for the real client, so an unserved kind never lists as empty.
        if state.unserved_kinds.contains(kind) {
            anyhow::bail!("failed to discover API resource for {api_version}/{kind}");
        }
        if state
            .forbidden_lists
            .iter()
            .any(|forbidden| forbidden == kind)
        {
            return Err(anyhow::Error::new(super::Refused {
                request: format!("failed to list {kind}"),
                code: 403,
                reason: "Forbidden".to_string(),
                message: format!("{kind} is forbidden"),
            }));
        }
        let prefix = format!("{api_version}/{kind}/");
        // As `get` serves them, a changed resource in its changed form.
        let mut found: Vec<(String, Value)> = state
            .resources
            .iter()
            .filter(|(key, _)| key.starts_with(&prefix))
            .map(|(key, value)| match state.changing_resources.get(key) {
                Some((changes_at, changed)) if Instant::now() >= *changes_at => {
                    (key.clone(), changed.clone())
                }
                _ => (key.clone(), value.clone()),
            })
            .collect();
        found.extend(
            state
                .delayed_resources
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
        let mut state = self.state();
        state.teardown_log.push(format!(
            "delete_collection {kind} selector={} grace={grace:?}",
            label_selector.unwrap_or("-")
        ));

        if state.undeletable_kinds.contains(kind) {
            return Ok(());
        }

        let objects = &mut state.objects;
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
        cascade_delete(objects, removed);
        Ok(())
    }

    async fn resource_exists(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<bool> {
        match self.get(namespace, api_version, kind, name).await {
            Ok(_) => Ok(true),
            Err(e) if e.downcast_ref::<super::Refused>().is_some() => Err(e),
            Err(_) => Ok(false),
        }
    }

    async fn delete(&self, namespace: &str, resource: &ResourceRef) -> Result<()> {
        let mut state = self.state();
        state.teardown_log.push(format!("delete {resource}"));
        let acting_as = self.acting_as();
        state
            .requests
            .push(format!("delete {resource} in {namespace}{acting_as}"));

        let key = format!(
            "{}/{}/{}",
            resource.kind.api_version, resource.kind.kind, resource.name
        );
        let removed_resource = state.resources.remove(&key).is_some();
        let removed_delayed = state.delayed_resources.remove(&key).is_some();
        if (removed_resource || removed_delayed)
            && let Some((delay, value)) = state.recreations.remove(&key)
        {
            state
                .delayed_resources
                .insert(key, (Instant::now() + delay, value));
        }

        let objects = &mut state.objects;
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
        cascade_delete(objects, removed);
        Ok(())
    }

    async fn namespace_status(&self, _name: &str) -> Result<Option<Vec<NamespaceCondition>>> {
        let mut state = self.state();
        let conditions = match state.namespace_conditions_checks.as_mut() {
            Some(0) => Vec::new(),
            Some(left) => {
                *left -= 1;
                state.namespace_conditions.clone()
            }
            None => state.namespace_conditions.clone(),
        };
        let deleted = !state.namespaces_deleted.is_empty();
        if deleted && state.namespace_lingering > 0 {
            state.namespace_lingering -= 1;
            if state.namespace_lingering == 0 {
                state.namespace_live = false;
            }
            return Ok(Some(conditions));
        }
        Ok(state.namespace_live.then_some(conditions))
    }

    async fn pods(&self, _namespace: &str) -> Result<PodStates> {
        let (hangs, pods) = {
            let state = self.state();
            (state.cluster_reads_hang, state.pods.clone())
        };
        if hangs {
            std::future::pending::<()>().await;
        }
        Ok(pods)
    }

    async fn log_tail(
        &self,
        _namespace: &str,
        pod: &str,
        container: &str,
        _instance: Instance,
        lines: usize,
    ) -> Result<Vec<u8>> {
        let state = self.state();
        let log = state
            .logs
            .get(&(pod.to_string(), container.to_string()))
            .with_context(|| format!("no log for {pod}/{container}"))?;
        let all: Vec<&str> = log.split_inclusive('\n').collect();
        Ok(all[all.len().saturating_sub(lines)..].concat().into_bytes())
    }

    async fn warning_events(&self, namespace: &str) -> Result<Vec<ClusterEvent>> {
        let (hangs, events) = {
            let state = self.state();
            let mut events = state.warning_events.clone();
            events.extend(
                state
                    .warning_events_in
                    .iter()
                    .filter(|(suffix, _)| namespace.ends_with(suffix.as_str()))
                    .map(|(_, event)| event.clone()),
            );
            (state.cluster_reads_hang, events)
        };
        if hangs {
            std::future::pending::<()>().await;
        }
        Ok(events)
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

    /// The `CustomResourceDefinition` given to `set_resource` whose `spec.group` and
    /// `spec.names.kind` match.
    async fn custom_resource_definition(
        &self,
        api_version: &str,
        kind: &str,
    ) -> Result<Option<Value>> {
        let Some((group, _)) = api_version.split_once('/') else {
            return Ok(None);
        };
        let state = self.state();
        Ok(state
            .resources
            .iter()
            .filter(|(key, _)| key.starts_with("apiextensions.k8s.io/v1/CustomResourceDefinition/"))
            .map(|(_, crd)| crd)
            .find(|crd| {
                let spec = crd.get("spec");
                spec.and_then(|s| s.get("group")).and_then(Value::as_str) == Some(group)
                    && spec
                        .and_then(|s| s.get("names"))
                        .and_then(|n| n.get("kind"))
                        .and_then(Value::as_str)
                        == Some(kind)
            })
            .cloned())
    }

    /// The start of what `set_log` gave, or `set_log_after` once its time has come.
    async fn log_head(
        &self,
        _namespace: &str,
        pod: &str,
        container: &str,
        bytes: usize,
    ) -> Result<Vec<u8>> {
        let state = self.state();
        let key = (pod.to_string(), container.to_string());
        let later = state
            .later_logs
            .get(&key)
            .filter(|(at, _)| Instant::now() >= *at)
            .map(|(_, log)| log);
        let log = later
            .or_else(|| state.logs.get(&key))
            .with_context(|| format!("no log for {pod}/{container}"))?;
        Ok(log.as_bytes()[..bytes.min(log.len())].to_vec())
    }

    /// Records the call in the teardown log, beside `dump_namespace`.
    async fn dump_pod_logs(
        &self,
        namespace: &str,
        pods: &[String],
        dir: &Path,
    ) -> Result<Vec<String>> {
        std::fs::create_dir_all(dir)?;
        self.state().teardown_log.push(format!(
            "dump_pod_logs {namespace} {} {}",
            pods.join(","),
            dir.display()
        ));
        Ok(Vec::new())
    }

    /// Creates `dir` and writes nothing into it. Recorded in the teardown log as
    /// `dump_namespace <dir>`, so a test can check it ran before the teardown.
    async fn dump_namespace(&self, _namespace: &str, dir: &Path) -> Result<Vec<String>> {
        std::fs::create_dir_all(dir)?;
        let (delay, problems, files) = {
            let mut state = self.state();
            state
                .teardown_log
                .push(format!("dump_namespace {}", dir.display()));
            let (delay, problems) = state.dump.clone();
            (delay, problems, state.dump_files.clone())
        };
        tokio::time::sleep(delay).await;
        for (path, contents) in files {
            std::fs::write(dir.join(path), contents)?;
        }
        Ok(problems)
    }

    /// What `set_remaining` gave, or else the objects added with `add_object`, with no finalizers
    /// and not deleted.
    async fn remaining_objects(&self, _namespace: &str) -> Result<Remaining> {
        let configured = self.state().remaining.clone();
        if let Some((delay, remaining)) = configured {
            tokio::time::sleep(delay).await;
            return remaining.map_err(|error| anyhow::anyhow!(error));
        }
        let state = self.state();
        let mut objects: Vec<RemainingObject> = state
            .objects
            .iter()
            .flat_map(|(kind, objects)| {
                objects.iter().map(move |object| RemainingObject {
                    kind: kind.kind.clone(),
                    name: object.name.clone(),
                    finalizers: Vec::new(),
                    deletion_timestamp: None,
                })
            })
            .collect();
        objects.sort_by(|a, b| (&a.kind, &a.name).cmp(&(&b.kind, &b.name)));
        Ok(Remaining {
            total: objects.len(),
            objects,
            problems: Vec::new(),
        })
    }

    /// The objects added with `add_object` whose kind is `Namespace` or was marked cluster-scoped.
    async fn labelled_cluster_objects(&self, label_selector: &str) -> Result<LabelledObjects> {
        let state = self.state();
        let mut objects: Vec<LabelledObject> = state
            .objects
            .iter()
            .filter(|(kind, _)| {
                kind.kind == "Namespace" || state.cluster_scoped_kinds.contains(&kind.kind)
            })
            .flat_map(|(kind, objects)| {
                objects
                    .iter()
                    .filter(|o| mock_selector_matches(Some(label_selector), &o.labels))
                    .map(move |o| LabelledObject {
                        object: ResourceRef {
                            kind: kind.clone(),
                            name: o.name.clone(),
                        },
                        owned_by_namespace: o
                            .owned_by
                            .as_ref()
                            .is_some_and(|(owner, _)| owner.kind == "Namespace"),
                    })
            })
            .collect();
        objects.sort_by(|a, b| {
            (&a.object.kind.kind, &a.object.name).cmp(&(&b.object.kind.kind, &b.object.name))
        });
        Ok(LabelledObjects {
            objects,
            problems: state.cluster_list_problems.clone(),
        })
    }

    /// The objects added with `add_object`, of every kind. What `apply` received is not among
    /// them, so a test of an applied object being kept relies on the executor's own record.
    async fn namespace_contents(&self, _namespace: &str) -> Result<Vec<String>> {
        let state = self.state();
        if let Some(error) = state.namespace_contents_error.clone() {
            anyhow::bail!(error);
        }
        let mut contents: Vec<String> = state
            .objects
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
        Ok(self.state().api_groups.clone())
    }

    async fn list_keys(
        &self,
        _api_version: &str,
        _kind: &str,
    ) -> Result<crate::assertion::ListKeys> {
        Ok(self.state().list_keys.clone())
    }

    async fn run_command(
        &self,
        command: &str,
        cwd: &Path,
        stdin: Stdin,
        deadline: Option<Instant>,
    ) -> Result<CommandOutput> {
        self.run_mock_command(command, cwd, stdin, deadline, OnInterrupt::Terminate)
            .await
    }

    async fn run_teardown_command(
        &self,
        command: &str,
        deadline: Instant,
    ) -> Result<CommandOutput> {
        self.run_mock_command(
            command,
            Path::new("."),
            Stdin::Closed,
            Some(deadline),
            OnInterrupt::RunToDeadline,
        )
        .await
    }
}

impl MockReactor {
    /// The mock spawns nothing, so `cwd` and `stdin` are recorded rather than applied.
    ///
    /// A command run as a test's after the interrupt fails as the real one does, terminated as it
    /// starts.
    async fn run_mock_command(
        &self,
        command: &str,
        cwd: &Path,
        stdin: Stdin,
        deadline: Option<Instant>,
        on_interrupt: OnInterrupt,
    ) -> Result<CommandOutput> {
        let started = Instant::now();
        let hangs_with = {
            let acting_as = self.acting_as();
            let mut state = self.state();
            if !acting_as.is_empty() {
                state.requests.push(format!("run {command}{acting_as}"));
            }
            state.command_stdins.push(stdin);
            state.command_log.push(command.to_string());
            state.command_dirs.push(cwd.to_path_buf());
            *state
                .command_attempts
                .entry(command.to_string())
                .or_insert(0) += 1;
            if on_interrupt == OnInterrupt::Terminate && crate::interrupt::is_interrupted() {
                return Ok(CommandOutput {
                    exit_code: -1,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }

            let attempts = state.command_attempts.get(command).copied().unwrap_or(0);
            let hangs_from = state.hanging_commands.get(command).copied();
            let hangs = hangs_from.is_some_and(|from| attempts >= from)
                || state.hanging_prefixes.iter().any(|(prefix, from)| {
                    command.starts_with(prefix.as_str()) && attempts >= *from
                });
            hangs.then(|| {
                state
                    .hanging_output
                    .get(command)
                    .cloned()
                    .unwrap_or_default()
            })
        };
        if let Some((stdout, stderr)) = hangs_with {
            let Some(deadline) = deadline else {
                return std::future::pending().await;
            };
            tokio::time::sleep_until(deadline.into()).await;
            return Err(CommandCutOff {
                ran_for: started.elapsed(),
                stdout,
                stderr,
                killed: false,
            }
            .into());
        }

        let mut state = self.state();
        if state.interrupting_commands.contains(command) {
            crate::interrupt::mark_interrupted();
        }

        let attempts = state.command_attempts.get(command).copied().unwrap_or(0);
        if let Some((invocations, later)) = state.later_command_results.get(command)
            && attempts > *invocations
        {
            return later.clone().map_err(anyhow::Error::msg);
        }

        let remaining_failures = {
            let count = match state.command_failures.get_mut(command) {
                Some(count) => Some(count),
                None => state
                    .prefix_failures
                    .iter_mut()
                    .find(|(prefix, _)| command.starts_with(prefix.as_str()))
                    .map(|(_, count)| count),
            };
            match count {
                Some(count) if *count > 0 => {
                    *count -= 1;
                    true
                }
                _ => false,
            }
        };

        let exhausted_successes = {
            match state.command_successes.get_mut(command) {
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

        if let Some(result) = state.command_results.get(command).cloned() {
            return Ok(result);
        }

        if let Some((_, result)) = state
            .prefix_results
            .iter()
            .find(|(prefix, _)| command.starts_with(prefix.as_str()))
        {
            return Ok(result.clone());
        }

        if let Some((_, result)) = state
            .suffix_results
            .iter()
            .find(|(suffix, _)| command.ends_with(suffix.as_str()))
        {
            return Ok(result.clone());
        }

        if let Some((_, answers)) = state
            .containing_results
            .iter_mut()
            .find(|(text, _)| command.contains(text.as_str()))
        {
            let answer = if answers.len() > 1 {
                answers.pop_front()
            } else {
                answers.front().cloned()
            };
            if let Some(answer) = answer {
                return Ok(answer);
            }
        }

        if state.unknown_commands_pass {
            return Ok(CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            });
        }

        anyhow::bail!("no mock result for command: {command}")
    }
}
