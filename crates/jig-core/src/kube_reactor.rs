//! The [`crate::reactor::Reactor`] that talks to a real cluster.
//!
//! Dynamic throughout: objects are `DynamicObject` and every kind is resolved against the cluster's
//! own discovery, since a test asserts on kinds this crate has never heard of.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use async_trait::async_trait;
use k8s_openapi::{
    api::{
        authentication::v1::{TokenRequest, TokenRequestSpec},
        core::v1::{Event, Namespace, Pod, ServiceAccount},
    },
    apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition,
};
use kube::{
    Client, Resource,
    api::{
        Api, ApiResource, DeleteParams, DynamicObject, ListParams, LogParams, Patch, PatchParams,
        PostParams, TypeMeta,
    },
    client::{ClientBuilder, retry::RetryPolicy},
    discovery::{self, Discovery, Scope, verbs},
};
use tokio::sync::Semaphore;
use tower::{buffer::BufferLayer, retry::RetryLayer};
use yaml_serde::Value;

use crate::{
    assertion::ListKeys,
    dump,
    interrupt::OnInterrupt,
    manifest::{ObjectId, object_id},
    reactor::{
        ClusterEvent, CommandCutOff, CommandOutput, DeleteGrace, Instance, KindRef, LabelledObject,
        LabelledObjects, NamespaceCondition, PodStates, PodTrouble, ProbeFailure, ProbeFailureKind,
        Reactor, Refused, Remaining, RemainingObject, ResourceRef, ResourceScope,
        ServiceAccountClient, Stdin,
    },
};

pub struct KubeReactor {
    client: Client,
    /// What the client was built from, for a client acting as a ServiceAccount.
    config: kube::Config,
    /// Set on a reactor acting as a ServiceAccount: every command it runs gets this file as
    /// `KUBECONFIG`.
    kubeconfig: Option<KubeconfigFile>,
    cluster: String,
    /// One OpenAPI document per api_version. ~640KB each, and every assertion would otherwise refetch.
    schema_cache: std::sync::Mutex<std::collections::HashMap<String, serde_json::Value>>,
    /// Discovery per `(api_version, kind)`.
    ///
    /// Successes only: a kind that does not resolve yet may resolve later in the same run, once a
    /// task installs the operator that owns it.
    discovery_cache: std::sync::Mutex<
        std::collections::HashMap<
            (String, String),
            (kube::api::ApiResource, kube::discovery::ApiCapabilities),
        >,
    >,
}

impl KubeReactor {
    pub async fn new() -> Result<Self> {
        let config = match kube::Config::infer().await {
            Ok(config) => config,
            Err(error) => {
                // kube-rs names a missing file three times, its path quoted twice, beside the
                // in-cluster attempt nobody running jig by hand meant.
                if let Some(missing) = missing_kubeconfig() {
                    anyhow::bail!("KUBECONFIG names {missing}, which does not exist");
                }
                return Err(error).context("failed to read Kubernetes configuration");
            }
        };
        Self::from_config(config)
    }

    /// Needs a tokio runtime, because the client's buffer spawns its worker.
    pub fn from_config(mut config: kube::Config) -> Result<Self> {
        let cluster = describe_cluster(&config);
        // kube's own retry makes 15 attempts with a backoff growing to 1000s, which holds a request
        // to an APIService whose backend is gone, answering 503 at once, for minutes. Three
        // retries take about two seconds, longer only when the server's Retry-After asks for it,
        // as API priority and fairness does with a 429.
        config.default_retry = false;
        let retry = RetryPolicy::new(Duration::from_millis(250), Duration::from_secs(1), 3, true)
            .context("invalid retry policy")?;
        let client = ClientBuilder::try_from(config.clone())
            .context("failed to create Kubernetes client")?
            // `Retry` clones the service it wraps, and kube's boxed one is not `Clone`.
            .with_layer(&BufferLayer::new(1024))
            .with_layer(&RetryLayer::new(retry))
            .build();
        Ok(Self {
            client,
            config,
            kubeconfig: None,
            cluster,
            schema_cache: std::sync::Mutex::new(std::collections::HashMap::new()),
            discovery_cache: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    /// Which cluster this run is pointed at, for the startup line.
    pub fn cluster(&self) -> &str {
        &self.cluster
    }

    /// Every kind a namespace can hold that can be listed, except Events, which are read on their
    /// own.
    async fn namespaced_kinds(&self) -> Result<Vec<ApiResource>> {
        let discovery = self.full_discovery().await?;
        let mut kinds = Vec::new();
        for group in discovery.groups() {
            for (ar, caps) in group.recommended_resources() {
                if caps.scope == Scope::Namespaced
                    && caps.supports_operation(verbs::LIST)
                    && ar.kind != "Event"
                {
                    kinds.push(ar);
                }
            }
        }
        Ok(kinds)
    }

    /// Every cluster-scoped kind that can be both listed and deleted.
    async fn cluster_kinds(&self) -> Result<Vec<ApiResource>> {
        let discovery = self.full_discovery().await?;
        let mut kinds = Vec::new();
        for group in discovery.groups() {
            for (ar, caps) in group.recommended_resources() {
                if caps.scope == Scope::Cluster
                    && caps.supports_operation(verbs::LIST)
                    && caps.supports_operation(verbs::DELETE)
                {
                    kinds.push(ar);
                }
            }
        }
        Ok(kinds)
    }

    async fn full_discovery(&self) -> Result<Discovery> {
        // Aggregated discovery is two requests where the classic walk is one per group/version,
        // about five seconds on k3d. Servers older than 1.26 only have the walk.
        match Discovery::new(self.client.clone()).run_aggregated().await {
            Ok(discovery) => Ok(discovery),
            Err(_) => Discovery::new(self.client.clone())
                .run()
                .await
                .map_err(|e| readable(e, "failed to run API discovery".to_string())),
        }
    }

    async fn dump_namespace_object(&self, namespace: &str, dir: &Path) -> Result<()> {
        let api: Api<Namespace> = Api::all(self.client.clone());
        let object = api
            .get(namespace)
            .await
            .map_err(|e| readable(e, format!("failed to read namespace {namespace}")))?;
        let mut value = serde_json::to_value(&object)?;
        dump::redact(&mut value);
        write_yaml(&dir.join("namespace.yaml"), &[value]).await
    }

    async fn dump_events(&self, namespace: &str, dir: &Path) -> Result<()> {
        let api: Api<Event> = Api::namespaced(self.client.clone(), namespace);
        let events = api
            .list(&ListParams::default())
            .await
            .map_err(|e| readable(e, format!("failed to list events in {namespace}")))?;
        let mut lines: Vec<_> = events.iter().map(dump::event_line).collect();
        lines.sort();
        let text: String = lines.into_iter().map(|(_, line)| line + "\n").collect();
        let path = dir.join("events.txt");
        tokio::fs::write(&path, text)
            .await
            .with_context(|| format!("failed to write {}", path.display()))
    }

    /// Returns what could not be written. A kind with no objects gets no file.
    async fn dump_resources(
        &self,
        namespace: &str,
        dir: &Path,
        permits: &Arc<Semaphore>,
    ) -> Vec<String> {
        let kinds = match self.namespaced_kinds().await {
            Ok(kinds) => kinds,
            Err(e) => return vec![format!("{e:#}")],
        };
        let resources = dir.join("resources");
        if let Err(e) = tokio::fs::create_dir_all(&resources).await {
            return vec![format!("failed to create {}: {e}", resources.display())];
        }

        let mut lists = tokio::task::JoinSet::new();
        for ar in kinds {
            let api: Api<DynamicObject> = Api::namespaced_with(self.client.clone(), namespace, &ar);
            let path = resources.join(dump::resource_file(&ar.group, &ar.kind));
            let namespace = namespace.to_string();
            let permits = permits.clone();
            lists.spawn(async move {
                let _permit = permits.acquire_owned().await?;
                let list = api.list(&ListParams::default()).await.map_err(|e| {
                    readable(e, format!("failed to list {} in {namespace}", ar.kind))
                })?;
                if list.items.is_empty() {
                    return Ok(());
                }
                let mut objects = Vec::new();
                for item in list.items {
                    let mut value = serde_json::to_value(&item)?;
                    // A list of a built-in kind leaves the type off each item, and a document
                    // without one cannot be read back or applied.
                    value["apiVersion"] = serde_json::Value::String(ar.api_version.clone());
                    value["kind"] = serde_json::Value::String(ar.kind.clone());
                    dump::redact(&mut value);
                    objects.push(value);
                }
                objects.sort_by(|a, b| {
                    a["metadata"]["name"]
                        .as_str()
                        .cmp(&b["metadata"]["name"].as_str())
                });
                write_yaml(&path, &objects).await
            });
        }

        let mut problems = Vec::new();
        while let Some(joined) = lists.join_next().await {
            match joined {
                Ok(Ok(())) => {}
                Ok(Err(e)) => problems.push(format!("{e:#}")),
                Err(e) => problems.push(format!("listing a kind panicked: {e}")),
            }
        }
        problems
    }

    /// Returns what could not be written, and every log cut short by [`dump::LOG_LIMIT_BYTES`].
    /// `only` limits it to the pods named, otherwise every pod in the namespace.
    async fn dump_logs(
        &self,
        namespace: &str,
        only: Option<&[String]>,
        dir: &Path,
        permits: &Arc<Semaphore>,
    ) -> Vec<String> {
        let api: Api<Pod> = Api::namespaced(self.client.clone(), namespace);
        let pods = match api.list(&ListParams::default()).await {
            Ok(pods) => pods,
            Err(e) => {
                return vec![format!(
                    "{:#}",
                    readable(e, format!("failed to list pods in {namespace}"))
                )];
            }
        };

        let mut fetches = tokio::task::JoinSet::new();
        for pod in pods {
            let name = pod.metadata.name.clone().unwrap_or_default();
            if only.is_some_and(|only| !only.contains(&name)) {
                continue;
            }
            for target in dump::log_targets(&pod) {
                let path = dir.join(dump::log_file(&name, &target));
                let client = self.client.clone();
                let namespace = namespace.to_string();
                let name = name.clone();
                let permits = permits.clone();
                fetches.spawn(async move {
                    let _permit = permits.acquire_owned().await?;
                    let which = if target.previous {
                        "previous log"
                    } else {
                        "log"
                    };
                    let params = LogParams {
                        container: Some(target.container.clone()),
                        previous: target.previous,
                        tail_lines: Some(dump::LOG_TAIL_LINES),
                        limit_bytes: Some(dump::LOG_LIMIT_BYTES),
                        ..LogParams::default()
                    };
                    let log = container_log(&client, &namespace, &name, &params)
                        .await
                        .with_context(|| {
                            format!("failed to read the {which} of {name}/{}", target.container)
                        })?;
                    if let Some(parent) = path.parent() {
                        tokio::fs::create_dir_all(parent).await?;
                    }
                    let cut_short = i64::try_from(log.len()).is_ok_and(|len| len >= dump::LOG_LIMIT_BYTES);
                    tokio::fs::write(&path, log)
                        .await
                        .with_context(|| format!("failed to write {}", path.display()))?;
                    Ok::<_, anyhow::Error>(cut_short.then(|| {
                        format!(
                            "the {which} of {name}/{} stops at {} MiB, so its newest lines are missing",
                            target.container,
                            dump::LOG_LIMIT_BYTES / 1024 / 1024
                        )
                    }))
                });
            }
        }

        let mut problems = Vec::new();
        while let Some(joined) = fetches.join_next().await {
            match joined {
                Ok(Ok(None)) => {}
                Ok(Ok(Some(cut_short))) => problems.push(cut_short),
                Ok(Err(e)) => problems.push(format!("{e:#}")),
                Err(e) => problems.push(format!("reading a log panicked: {e}")),
            }
        }
        problems
    }
}

/// Multi-document YAML, one document per object.
async fn write_yaml(path: &Path, objects: &[serde_json::Value]) -> Result<()> {
    let mut text = String::new();
    for object in objects {
        if !text.is_empty() {
            text.push_str("---\n");
        }
        text.push_str(&yaml_serde::to_string(object)?);
    }
    tokio::fs::write(path, text)
        .await
        .with_context(|| format!("failed to write {}", path.display()))
}

/// The raw bytes, because a log is whatever the container wrote and `Api::logs` refuses one that
/// is not UTF-8.
async fn container_log(
    client: &Client,
    namespace: &str,
    pod: &str,
    params: &LogParams,
) -> Result<Vec<u8>> {
    let request =
        kube::core::Request::new(Pod::url_path(&(), Some(namespace))).logs(pod, params)?;
    let response = client.send(request.map(kube::client::Body::from)).await?;
    let status = response.status();
    let body = response.into_body().collect_bytes().await?;
    if !status.is_success() {
        // A refusal is a `Status` object, whose message says why, such as "container is waiting
        // to start".
        let message = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|status| status.get("message")?.as_str().map(str::to_string))
            .unwrap_or_else(|| status.to_string());
        anyhow::bail!(message);
    }
    if let Some(refusal) = dump::kubelet_refusal(&body) {
        anyhow::bail!(refusal);
    }
    Ok(body.to_vec())
}

/// The context name is what a human recognises; the URL is what jig actually talks to, and the two
/// disagree the moment somebody edits a kubeconfig. In-cluster there is no context, only the URL.
fn describe_cluster(config: &kube::Config) -> String {
    let url = config.cluster_url.to_string();
    match kube::config::Kubeconfig::read()
        .ok()
        .and_then(|kubeconfig| kubeconfig.current_context)
    {
        Some(context) => format!("{context} ({url})"),
        None => url,
    }
}

/// A failure report shows a few lines of a log, so a container that writes one huge line
/// before it exits is cut here rather than downloaded whole.
const LOG_TAIL_LIMIT_BYTES: i64 = 64 * 1024;

/// How long a finished command's pipes are read once it has exited.
const PIPE_GRACE: Duration = Duration::from_secs(1);

/// How long one kind's list may take in [`Reactor::labelled_cluster_objects`]. Under
/// [`crate::cleanup::FIND_TIME_LIMIT`], so discovery and the slowest kind both fit in it.
const LABELLED_LIST_TIME_LIMIT: Duration = Duration::from_secs(15);

#[async_trait]
impl Reactor for KubeReactor {
    async fn apply(&self, namespace: &str, resource: &Value) -> Result<()> {
        let json_value: serde_json::Value =
            yaml_serde::from_value(resource.clone()).context("failed to convert YAML to JSON")?;

        let ObjectId {
            api_version,
            kind,
            name,
        } = object_id(resource, "resource")?;

        let (ar, caps) = self.discover(api_version, kind).await?;
        let api = api_for(&self.client, &ar, &caps, namespace);

        let patch_params = PatchParams::apply("jig").force();
        let _: DynamicObject = api
            .patch(name, &patch_params, &Patch::Apply(&json_value))
            .await
            .map_err(|e| refused(e, format!("failed to apply {kind}/{name}")))?;

        Ok(())
    }

    async fn patch(&self, namespace: &str, resource: &Value) -> Result<()> {
        let json_value: serde_json::Value =
            yaml_serde::from_value(resource.clone()).context("failed to convert YAML to JSON")?;

        let ObjectId {
            api_version,
            kind,
            name,
        } = object_id(resource, "patch")?;

        let (ar, caps) = self.discover(api_version, kind).await?;
        let api = api_for(&self.client, &ar, &caps, namespace);

        // `Patch::Merge`, not the `Patch::Apply` that `apply` uses. Server-side apply owns every
        // field it sends and removes the ones it stops sending, so patching `stopped: true` under
        // jig's field manager would claim the object and strip the spec the manifest step put
        // there.
        let patched: Result<DynamicObject, _> = api
            .patch(name, &PatchParams::default(), &Patch::Merge(&json_value))
            .await;

        match patched {
            Ok(_) => Ok(()),
            // A patch changes something. Naming an object that is not there is a typo in the test,
            // and the short message says that without the Debug of ErrorResponse the raw kube error
            // carries — see `get`, which has the same problem for the same reason.
            Err(kube::Error::Api(e)) if e.code == 404 => {
                anyhow::bail!("{kind}/{name} not found, so there is nothing to patch")
            }
            Err(e) => Err(refused(e, format!("failed to patch {kind}/{name}"))),
        }
    }

    async fn get(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<Value> {
        let (ar, caps) = self.discover(api_version, kind).await?;
        let api = api_for(&self.client, &ar, &caps, namespace);

        // "Not found" is the normal state while an assertion polls, so it gets a short message.
        // The raw kube error carries the message three times over plus a Debug of ErrorResponse,
        // which is unreadable in a failure report.
        let obj: DynamicObject = match api.get(name).await {
            Ok(obj) => obj,
            Err(kube::Error::Api(e)) if e.is_not_found() => {
                anyhow::bail!("{kind}/{name} not found")
            }
            Err(kube::Error::Api(e)) if e.code == 404 => {
                self.rediscover(api_version, kind).await?;
                return Err(readable(
                    kube::Error::Api(e),
                    format!("failed to get {kind}/{name}"),
                ));
            }
            Err(e) => return Err(readable(e, format!("failed to get {kind}/{name}"))),
        };

        let json = serde_json::to_value(&obj).context("failed to serialize resource to JSON")?;
        let yaml: Value = yaml_serde::from_value(
            serde_json::from_value(json).context("JSON to YAML conversion")?,
        )?;
        Ok(yaml)
    }

    async fn scope_of(&self, api_version: &str, kind: &str) -> Result<ResourceScope> {
        let (_, caps) = self.discover(api_version, kind).await?;
        Ok(if caps.scope == Scope::Namespaced {
            ResourceScope::Namespaced
        } else {
            ResourceScope::Cluster
        })
    }

    async fn serves(&self, api_version: &str, kind: &str) -> Result<bool> {
        let Err(e) = self.discover(api_version, kind).await else {
            return Ok(true);
        };
        match e.downcast_ref::<kube::Error>() {
            // An unknown group/version is a 404 on its resource list, not a `NotFound` status.
            Some(kube::Error::Api(status)) if status.code == 404 => Ok(false),
            Some(kube::Error::Discovery(kube::error::DiscoveryError::MissingKind(_))) => Ok(false),
            _ => Err(e),
        }
    }

    async fn create_namespace(&self, name: &str, labels: &[(String, String)]) -> Result<String> {
        let ns_api: Api<Namespace> = Api::all(self.client.clone());
        let labels: serde_json::Map<String, serde_json::Value> = labels
            .iter()
            .map(|(key, value)| (key.clone(), serde_json::Value::String(value.clone())))
            .collect();
        let ns = serde_json::from_value(serde_json::json!({
            "apiVersion": "v1",
            "kind": "Namespace",
            "metadata": {
                "name": name,
                "labels": labels
            }
        }))
        .context("failed to build namespace object")?;

        let created: Namespace = ns_api
            .create(&PostParams::default(), &ns)
            .await
            .map_err(|e| readable(e, format!("failed to create namespace: {name}")))?;

        created.metadata.uid.with_context(|| {
            format!("namespace {name} came back from the API server without a uid")
        })
    }

    async fn delete_namespace(&self, name: &str) -> Result<()> {
        let ns_api: Api<Namespace> = Api::all(self.client.clone());

        // Already gone is success.
        match ns_api.delete(name, &DeleteParams::default()).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
            Err(e) => Err(readable(e, format!("failed to delete namespace: {name}"))),
        }
    }

    async fn as_service_account(
        &self,
        namespace: &str,
        name: &str,
        lifetime: Duration,
    ) -> Result<ServiceAccountClient> {
        let api: Api<ServiceAccount> = Api::namespaced(self.client.clone(), namespace);
        let request = TokenRequest {
            spec: Some(TokenRequestSpec {
                expiration_seconds: Some(i64::try_from(lifetime.as_secs()).unwrap_or(i64::MAX)),
                ..TokenRequestSpec::default()
            }),
            ..TokenRequest::default()
        };
        let answer = api
            .create_token_request(name, &PostParams::default(), &request)
            .await
            .map_err(|e| {
                readable(
                    e,
                    format!("failed to request a token for ServiceAccount {namespace}/{name}"),
                )
            })?;
        let status = answer.status.unwrap_or_default();
        let token = status
            .token
            .filter(|token| !token.is_empty())
            .with_context(|| {
                format!("the token request for ServiceAccount {namespace}/{name} returned no token")
            })?;
        // The API server shortens a token to `--service-account-max-token-expiration`.
        let valid_for = status.expiration_timestamp.map_or(lifetime, |expires| {
            let left = expires
                .0
                .duration_since(k8s_openapi::jiff::Timestamp::now());
            Duration::try_from(left).unwrap_or(Duration::ZERO)
        });

        let mut config = self.config.clone();
        // Only the token: a client certificate or an exec plugin beside it would authenticate as
        // jig's own identity first.
        config.auth_info = serde_json::from_value(serde_json::json!({ "token": token }))
            .context("failed to build the ServiceAccount's credentials")?;
        config.default_namespace = namespace.to_string();
        let kubeconfig = KubeconfigFile::write(&kubeconfig_for(&self.config, namespace, &token)?)?;
        let mut reactor = Self::from_config(config)?;
        reactor.kubeconfig = Some(kubeconfig);
        Ok(ServiceAccountClient {
            token,
            valid_for,
            reactor: Arc::new(reactor),
        })
    }

    async fn run_command(
        &self,
        command: &str,
        cwd: &std::path::Path,
        stdin: Stdin,
        deadline: Option<std::time::Instant>,
    ) -> Result<CommandOutput> {
        self.run_in_group(command, cwd, stdin, deadline, OnInterrupt::Terminate)
            .await
    }

    async fn uninstall_release(
        &self,
        namespace: &str,
        release: &str,
        deadline: std::time::Instant,
    ) -> Result<()> {
        // `--ignore-not-found` so a release that never installed, or that went with something else,
        // is not reported as a teardown failure.
        let command = helm_uninstall_command(release, namespace);
        let output = match self
            .run_in_group(
                &command,
                std::path::Path::new("."),
                Stdin::Closed,
                Some(deadline),
                OnInterrupt::RunToDeadline,
            )
            .await
        {
            Ok(output) => output,
            Err(e) => match e.downcast_ref::<CommandCutOff>() {
                Some(cut_off) => anyhow::bail!("helm uninstall {release} {cut_off}"),
                None => return Err(e),
            },
        };
        if output.exit_code != 0 {
            anyhow::bail!("helm uninstall {release} failed: {}", output.stderr.trim());
        }
        Ok(())
    }

    async fn discover_kinds(&self, group_suffix: &str) -> Result<Vec<KindRef>> {
        // Only the matching groups are asked for their kinds, so one aggregated API that does not
        // answer elsewhere on the cluster does not fail the sweep.
        let names: Vec<String> = self
            .client
            .list_api_groups()
            .await
            .map_err(|e| readable(e, "failed to list the API groups".to_string()))?
            .groups
            .into_iter()
            .map(|group| group.name)
            .filter(|name| name.ends_with(group_suffix))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let discovery = Discovery::new(self.client.clone())
            .filter(&names)
            .run()
            .await
            .map_err(|e| readable(e, "failed to run API discovery".to_string()))?;

        let mut kinds = Vec::new();
        for group in discovery.groups() {
            if !group.name().ends_with(group_suffix) {
                continue;
            }
            for (ar, caps) in group.recommended_resources() {
                if caps.scope != Scope::Namespaced || !caps.supports_operation(verbs::DELETE) {
                    continue;
                }
                kinds.push(KindRef {
                    api_version: ar.api_version.clone(),
                    kind: ar.kind.clone(),
                });
            }
        }
        Ok(kinds)
    }

    async fn list_names(
        &self,
        namespace: &str,
        kind: &KindRef,
        label_selector: Option<&str>,
    ) -> Result<Vec<String>> {
        let (ar, _) = self.discover(&kind.api_version, &kind.kind).await?;
        let api: Api<DynamicObject> = Api::namespaced_with(self.client.clone(), namespace, &ar);

        let mut params = ListParams::default();
        if let Some(selector) = label_selector {
            params = params.labels(selector);
        }

        let list = api
            .list(&params)
            .await
            .map_err(|e| readable(e, format!("failed to list {kind} in {namespace}")))?;

        Ok(list
            .items
            .into_iter()
            .filter_map(|obj| obj.metadata.name)
            .collect())
    }

    async fn unowned_names(&self, namespace: &str, kind: &KindRef) -> Result<Vec<String>> {
        let (ar, _) = self.discover(&kind.api_version, &kind.kind).await?;
        let api: Api<DynamicObject> = Api::namespaced_with(self.client.clone(), namespace, &ar);

        let list = api
            .list(&ListParams::default())
            .await
            .map_err(|e| readable(e, format!("failed to list {kind} in {namespace}")))?;

        Ok(list
            .items
            .into_iter()
            .filter(|obj| {
                obj.metadata
                    .owner_references
                    .as_ref()
                    .is_none_or(Vec::is_empty)
            })
            .filter_map(|obj| obj.metadata.name)
            .collect())
    }

    async fn list(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        label_selector: Option<&str>,
    ) -> Result<Vec<Value>> {
        let (ar, caps) = self.discover(api_version, kind).await?;
        let api = if namespace.is_empty() {
            Api::all_with(self.client.clone(), &ar)
        } else {
            api_for(&self.client, &ar, &caps, namespace)
        };

        let mut params = ListParams::default();
        if let Some(selector) = label_selector {
            params = params.labels(selector);
        }
        let list = api
            .list(&params)
            .await
            .map_err(|e| refused(e, format!("failed to list {kind} in {namespace}")))?;

        let mut objects = Vec::new();
        for mut item in list.items {
            // Items arrive without apiVersion and kind, which the API server sets on the list only,
            // and an assertion matches both.
            item.types = Some(TypeMeta {
                api_version: ar.api_version.clone(),
                kind: ar.kind.clone(),
            });
            let json =
                serde_json::to_value(&item).context("failed to serialize resource to JSON")?;
            objects.push(yaml_serde::from_value(
                serde_json::from_value(json).context("JSON to YAML conversion")?,
            )?);
        }
        Ok(objects)
    }

    async fn delete_collection(
        &self,
        namespace: &str,
        kind: &KindRef,
        label_selector: Option<&str>,
        grace: DeleteGrace,
    ) -> Result<()> {
        let (ar, _) = self.discover(&kind.api_version, &kind.kind).await?;
        let api: Api<DynamicObject> = Api::namespaced_with(self.client.clone(), namespace, &ar);

        let delete_params = match grace {
            DeleteGrace::Default => DeleteParams::default(),
            DeleteGrace::Force => DeleteParams::default().grace_period(0),
        };

        let mut params = ListParams::default();
        if let Some(selector) = label_selector {
            params = params.labels(selector);
        }

        api.delete_collection(&delete_params, &params)
            .await
            .map(|_| ())
            .map_err(|e| readable(e, format!("failed to delete {kind} in {namespace}")))
    }

    async fn resource_exists(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<bool> {
        let (ar, caps) = self.discover(api_version, kind).await?;
        let api = api_for(&self.client, &ar, &caps, namespace);

        // get_opt distinguishes "not found" from a transport or permission failure, which a bare
        // get cannot: an absent assertion must not pass because the API server was unreachable.
        api.get_opt(name)
            .await
            .map(|found| found.is_some())
            .map_err(|e| readable(e, format!("failed to check whether {kind}/{name} exists")))
    }

    async fn delete(&self, namespace: &str, resource: &ResourceRef) -> Result<()> {
        let (ar, caps) = self
            .discover(&resource.kind.api_version, &resource.kind.kind)
            .await?;
        let api = api_for(&self.client, &ar, &caps, namespace);

        // Already gone is the expected case: owner-reference GC runs concurrently with teardown.
        match api.delete(&resource.name, &DeleteParams::default()).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(e)) if e.is_not_found() => Ok(()),
            Err(kube::Error::Api(e)) if e.code == 404 => {
                self.rediscover(&resource.kind.api_version, &resource.kind.kind)
                    .await
                    .with_context(|| format!("failed to delete {resource}"))?;
                Err(readable(
                    kube::Error::Api(e),
                    format!("failed to delete {resource}"),
                ))
            }
            Err(e) => Err(readable(e, format!("failed to delete {resource}"))),
        }
    }

    // `/api` and `/apis` only. `Discovery::run` also asks every group for its resources, and fails
    // when one aggregated API does not answer, such as metrics-server being down.
    async fn api_groups(&self) -> Result<Vec<String>> {
        let core = self
            .client
            .list_core_api_versions()
            .await
            .map_err(|e| readable(e, "failed to list the core API versions".to_string()))?;
        let groups = self
            .client
            .list_api_groups()
            .await
            .map_err(|e| readable(e, "failed to list the API groups".to_string()))?;

        Ok(core
            .versions
            .into_iter()
            .chain(
                groups
                    .groups
                    .into_iter()
                    .flat_map(|group| group.versions.into_iter().map(|v| v.group_version)),
            )
            .collect())
    }

    /// Reads `x-kubernetes-list-map-keys` out of the API's own OpenAPI v3 schema, so which field
    /// identifies a list element is looked up instead of guessed. Cached per api_version, because the
    /// document is ~640KB for apps/v1 and every assertion on the same kind would otherwise refetch.
    ///
    /// Never fails a run. A cluster that will not serve its schema, or a CRD carrying no markers as
    /// Stackable's do not, yields an empty map and so positional matching.
    async fn list_keys(&self, api_version: &str, kind: &str) -> Result<ListKeys> {
        if let Some(cached) = self
            .schema_cache
            .lock()
            .expect("the lock must not be poisoned")
            .get(api_version)
        {
            return Ok(keys_for_kind(cached, api_version, kind));
        }

        // Core is /openapi/v3/api/v1; everything else /openapi/v3/apis/<group>/<version>.
        let path = match api_version.split_once('/') {
            Some((group, version)) => format!("/openapi/v3/apis/{group}/{version}"),
            None => format!("/openapi/v3/api/{api_version}"),
        };

        let request = http::Request::get(&path)
            .body(Vec::new())
            .context("failed to build the schema request")?;
        let document: serde_json::Value = match self.client.request(request).await {
            Ok(document) => document,
            Err(error) => {
                // Cached even so, or every assertion under this api_version refetches. Without a
                // schema, lists match whole by position instead of by key, which changes the element
                // an assertion is compared with and fails one declaring only some elements.
                tracing::warn!(
                    api_version,
                    %error,
                    "no OpenAPI schema; lists under this api_version will match whole by position, not by key"
                );
                serde_json::Value::Null
            }
        };

        self.schema_cache
            .lock()
            .expect("the lock must not be poisoned")
            .insert(api_version.to_string(), document.clone());
        Ok(keys_for_kind(&document, api_version, kind))
    }

    /// Newest last, because that is the order you read a log in and the last line is usually the one
    /// that matters. `Normal` events are dropped: a converging namespace produces dozens of them and
    /// they bury the one line that explains the failure.
    async fn warning_events(&self, namespace: &str) -> Result<Vec<ClusterEvent>> {
        let api: Api<Event> = Api::namespaced(self.client.clone(), namespace);
        let events = api
            .list(&ListParams::default().fields("type=Warning"))
            .await
            .map_err(|e| readable(e, format!("failed to list events in {namespace}")))?;

        let now = k8s_openapi::jiff::Timestamp::now();
        let mut collected: Vec<_> = events
            .iter()
            .map(|event| (dump::last_seen(event), cluster_event(event, now)))
            .collect();

        // The API does not promise an order, and an unordered list of complaints is much harder to
        // read than a timeline.
        collected.sort_by_key(|(when, _)| *when);
        Ok(collected.into_iter().map(|(_, event)| event).collect())
    }

    /// `/version`, which the `system:public-info-viewer` role grants to every identity, so a
    /// failure is the server's or the credential's, never a permission a test lacked.
    ///
    /// Three attempts, 2s and then 4s apart, so a blip or a server busy under `--parallel` is not
    /// taken for one that is gone.
    async fn check_reachable(&self) -> Result<(), ProbeFailure> {
        const PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);
        const BACKOFF: [std::time::Duration; 2] = [
            std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(4),
        ];
        let server = format!("the Kubernetes API server at {}", self.cluster);
        let mut attempt = 0;
        loop {
            let failure =
                match tokio::time::timeout(PATIENCE, self.client.apiserver_version()).await {
                    Ok(Ok(_)) => return Ok(()),
                    Ok(Err(e)) => {
                        let kind = probe_failure_kind(&e);
                        let context = match kind {
                            ProbeFailureKind::NoAnswer => format!("{server} does not answer"),
                            ProbeFailureKind::CredentialRejected => {
                                format!("{server} rejected the credential in the kubeconfig")
                            }
                            ProbeFailureKind::CredentialUnavailable => format!(
                                "could not get a credential from the kubeconfig for {}",
                                self.cluster
                            ),
                            ProbeFailureKind::CertificateNotTrusted => format!(
                                "{server} presented a certificate the kubeconfig does not accept"
                            ),
                        };
                        ProbeFailure {
                            kind,
                            error: readable(e, context),
                        }
                    }
                    Err(_) => ProbeFailure {
                        kind: ProbeFailureKind::NoAnswer,
                        error: anyhow::anyhow!(
                            "{server} does not answer: no response within {}s",
                            PATIENCE.as_secs()
                        ),
                    },
                };
            let Some(wait) = BACKOFF.get(attempt) else {
                return Err(failure);
            };
            tokio::time::sleep(*wait).await;
            attempt += 1;
        }
    }

    async fn namespace_contents(&self, namespace: &str) -> Result<Vec<String>> {
        // One list per kind, all at once, since a cluster with operators installed has dozens.
        let mut lists = tokio::task::JoinSet::new();
        for ar in self.namespaced_kinds().await? {
            let api: Api<DynamicObject> = Api::namespaced_with(self.client.clone(), namespace, &ar);
            let namespace = namespace.to_string();
            lists.spawn(async move {
                let list = api
                    .list_metadata(&ListParams::default())
                    .await
                    .map_err(|e| {
                        readable(e, format!("failed to list {} in {namespace}", ar.kind))
                    })?;
                Ok::<_, anyhow::Error>((ar, list.items))
            });
        }

        let mut contents = Vec::new();
        while let Some(joined) = lists.join_next().await {
            let (ar, items) = joined.context("listing a kind panicked")??;
            for object in items {
                let name = object.metadata.name.unwrap_or_default();
                let everywhere = matches!(
                    (ar.group.as_str(), ar.kind.as_str(), name.as_str()),
                    ("", "ServiceAccount", "default") | ("", "ConfigMap", "kube-root-ca.crt")
                );
                if !everywhere {
                    contents.push(format!("{}/{name}", ar.kind));
                }
            }
        }
        contents.sort();
        Ok(contents)
    }

    async fn remaining_objects(&self, namespace: &str) -> Result<Remaining> {
        let mut lists = tokio::task::JoinSet::new();
        for ar in self.namespaced_kinds().await? {
            let api: Api<DynamicObject> = Api::namespaced_with(self.client.clone(), namespace, &ar);
            lists.spawn(async move {
                let list = api.list_metadata(&ListParams::default()).await;
                (ar, list)
            });
        }

        let mut remaining = Remaining::default();
        while let Some(joined) = lists.join_next().await {
            let (ar, list) = joined.context("listing a kind panicked")?;
            let items = match list {
                Ok(list) => list.items,
                Err(e) => {
                    remaining.problems.push(format!(
                        "{:#}",
                        readable(e, format!("failed to list {} in {namespace}", ar.kind))
                    ));
                    continue;
                }
            };
            for object in items {
                remaining.objects.push(RemainingObject {
                    kind: ar.kind.clone(),
                    name: object.metadata.name.unwrap_or_default(),
                    finalizers: object.metadata.finalizers.unwrap_or_default(),
                    deletion_timestamp: object
                        .metadata
                        .deletion_timestamp
                        .map(|time| time.0.to_string()),
                });
            }
        }
        remaining.objects.sort_by(|a, b| {
            (a.finalizers.is_empty(), &a.kind, &a.name).cmp(&(
                b.finalizers.is_empty(),
                &b.kind,
                &b.name,
            ))
        });
        remaining.problems.sort();
        remaining.total = remaining.objects.len();
        Ok(remaining)
    }

    async fn labelled_cluster_objects(&self, label_selector: &str) -> Result<LabelledObjects> {
        let mut lists = tokio::task::JoinSet::new();
        for ar in self.cluster_kinds().await? {
            let api: Api<DynamicObject> = Api::all_with(self.client.clone(), &ar);
            let params = ListParams::default().labels(label_selector);
            // An aggregated API whose backend hangs would otherwise hold up every other kind's
            // answer until the caller gives up on all of them.
            lists.spawn(async move {
                let list =
                    tokio::time::timeout(LABELLED_LIST_TIME_LIMIT, api.list_metadata(&params))
                        .await;
                (ar, list)
            });
        }

        let mut found = LabelledObjects::default();
        while let Some(joined) = lists.join_next().await {
            let (ar, list) = joined.context("listing a kind panicked")?;
            match list {
                Ok(Ok(list)) => {
                    for object in list.items {
                        let owned_by_namespace = object
                            .metadata
                            .owner_references
                            .iter()
                            .flatten()
                            .any(|owner| owner.api_version == "v1" && owner.kind == "Namespace");
                        found.objects.push(LabelledObject {
                            object: ResourceRef {
                                kind: KindRef {
                                    api_version: ar.api_version.clone(),
                                    kind: ar.kind.clone(),
                                },
                                name: object.metadata.name.unwrap_or_default(),
                            },
                            owned_by_namespace,
                        });
                    }
                }
                Ok(Err(e)) => found.problems.push(format!(
                    "{:#}",
                    readable(e, format!("failed to list {}", ar.kind))
                )),
                Err(_) => found.problems.push(format!(
                    "failed to list {}: no answer within {}s",
                    ar.kind,
                    LABELLED_LIST_TIME_LIMIT.as_secs()
                )),
            }
        }
        found.objects.sort_by(|a, b| {
            (&a.object.kind.kind, &a.object.name).cmp(&(&b.object.kind.kind, &b.object.name))
        });
        found.problems.sort();
        Ok(found)
    }

    /// Read straight off each pod's status rather than from events, so a problem that has stopped
    /// producing events still shows up.
    async fn pods(&self, namespace: &str) -> Result<PodStates> {
        let api: Api<Pod> = Api::namespaced(self.client.clone(), namespace);
        let pods = api
            .list(&ListParams::default())
            .await
            .map_err(|e| readable(e, format!("failed to list pods in {namespace}")))?;
        let unready = pods.iter().flat_map(pod_troubles).collect();
        let now = k8s_openapi::jiff::Timestamp::now();
        let ready_for = pods
            .iter()
            .filter_map(|pod| {
                let became_ready = pod
                    .status
                    .as_ref()?
                    .conditions
                    .iter()
                    .flatten()
                    .find(|c| c.type_ == "Ready" && c.status == "True")?
                    .last_transition_time
                    .as_ref()?
                    .0;
                let ago = Duration::try_from(now.duration_since(became_ready)).ok()?;
                Some((pod.metadata.name.clone()?, ago))
            })
            .collect();
        let mut images: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for pod in &pods {
            let (Some(spec), Some(status)) = (&pod.spec, &pod.status) else {
                continue;
            };
            let statuses = status
                .init_container_statuses
                .iter()
                .flatten()
                .chain(status.container_statuses.iter().flatten());
            for status in statuses.filter(|status| !status.image_id.is_empty()) {
                // Keyed by the spec's image, because the status names whichever tag the node has
                // for the digest: a container started from `repo@sha256:…` reports `repo:tag`.
                let image = spec
                    .init_containers
                    .iter()
                    .flatten()
                    .chain(&spec.containers)
                    .find(|container| container.name == status.name)
                    .and_then(|container| container.image.clone())
                    .unwrap_or_else(|| status.image.clone());
                images
                    .entry(image)
                    .or_default()
                    .insert(status.image_id.clone());
            }
        }
        Ok(PodStates {
            unready,
            ready_for,
            images,
        })
    }

    async fn log_tail(
        &self,
        namespace: &str,
        pod: &str,
        container: &str,
        instance: Instance,
        lines: usize,
    ) -> Result<Vec<u8>> {
        let params = LogParams {
            container: Some(container.to_string()),
            previous: instance == Instance::Previous,
            tail_lines: i64::try_from(lines).ok(),
            limit_bytes: Some(LOG_TAIL_LIMIT_BYTES),
            ..LogParams::default()
        };
        container_log(&self.client, namespace, pod, &params)
            .await
            .with_context(|| format!("failed to read the log of {pod}/{container}"))
    }

    async fn custom_resource_definition(
        &self,
        api_version: &str,
        kind: &str,
    ) -> Result<Option<Value>> {
        if !self.serves(api_version, kind).await? {
            return Ok(None);
        }
        // A CRD's name is `<plural>.<group>`, and the plural comes from the cached discovery.
        let (ar, _) = self.discover(api_version, kind).await?;
        let name = format!("{}.{}", ar.plural, ar.group);
        let api: Api<CustomResourceDefinition> = Api::all(self.client.clone());
        let Some(crd) = api
            .get_opt(&name)
            .await
            .map_err(|e| readable(e, format!("failed to get CustomResourceDefinition {name}")))?
        else {
            return Ok(None);
        };
        let json = serde_json::to_value(&crd).context("failed to serialize resource to JSON")?;
        Ok(Some(yaml_serde::from_value(
            serde_json::from_value(json).context("JSON to YAML conversion")?,
        )?))
    }

    async fn log_head(
        &self,
        namespace: &str,
        pod: &str,
        container: &str,
        bytes: usize,
    ) -> Result<Vec<u8>> {
        // Without `tail_lines`, `limit_bytes` counts from the start of the log.
        let params = LogParams {
            container: Some(container.to_string()),
            limit_bytes: i64::try_from(bytes).ok(),
            ..LogParams::default()
        };
        container_log(&self.client, namespace, pod, &params)
            .await
            .with_context(|| format!("failed to read the log of {pod}/{container}"))
    }

    async fn dump_pod_logs(
        &self,
        namespace: &str,
        pods: &[String],
        dir: &Path,
    ) -> Result<Vec<String>> {
        tokio::fs::create_dir_all(dir)
            .await
            .with_context(|| format!("failed to create {}", dir.display()))?;
        let permits = Arc::new(Semaphore::new(dump::CONCURRENT_REQUESTS));
        Ok(self.dump_logs(namespace, Some(pods), dir, &permits).await)
    }

    /// Cheapest and most telling first, so a dump stopped by its time limit still has them.
    async fn dump_namespace(&self, namespace: &str, dir: &Path) -> Result<Vec<String>> {
        tokio::fs::create_dir_all(dir)
            .await
            .with_context(|| format!("failed to create {}", dir.display()))?;
        let mut problems = Vec::new();
        if let Err(e) = self.dump_namespace_object(namespace, dir).await {
            problems.push(format!("{e:#}"));
        }
        if let Err(e) = self.dump_events(namespace, dir).await {
            problems.push(format!("{e:#}"));
        }
        let permits = Arc::new(Semaphore::new(dump::CONCURRENT_REQUESTS));
        problems.extend(self.dump_resources(namespace, dir, &permits).await);
        problems.extend(self.dump_logs(namespace, None, dir, &permits).await);
        Ok(problems)
    }

    async fn namespace_status(&self, name: &str) -> Result<Option<Vec<NamespaceCondition>>> {
        let ns_api: Api<Namespace> = Api::all(self.client.clone());
        let namespace = ns_api
            .get_opt(name)
            .await
            .map_err(|e| readable(e, format!("failed to check namespace: {name}")))?;
        Ok(namespace.map(|namespace| {
            namespace
                .status
                .and_then(|status| status.conditions)
                .unwrap_or_default()
                .into_iter()
                .filter(|condition| condition.status == "True")
                .map(|condition| NamespaceCondition {
                    condition: condition.type_,
                    message: condition.message.unwrap_or_default(),
                })
                .collect()
        }))
    }
}

/// What is keeping `pod` from being ready, one entry per container with something to say.
///
/// `containerStatuses` is empty on a pod that was never scheduled, so such a pod gets one entry
/// with container `-`: the scheduler's reason and message where its `PodScheduled` condition is
/// `False`, the pod phase otherwise.
pub fn pod_troubles(pod: &Pod) -> Vec<PodTrouble> {
    /// The scheduler's message runs on into what preemption would have done, which never matters
    /// to a test and pushes the reason off the end of a terminal line.
    const MAX_SCHEDULER_MESSAGE: usize = 200;

    let name = pod.metadata.name.clone().unwrap_or_default();
    let Some(status) = &pod.status else {
        return Vec::new();
    };

    let ready = status
        .conditions
        .iter()
        .flatten()
        .any(|c| c.type_ == "Ready" && c.status == "True");
    if ready {
        return Vec::new();
    }

    let mut troubled = Vec::new();
    // Counted apart from what is reported: a finished Job's only container status is the
    // `Completed` skipped below, and that is no reason to fall back to the never-scheduled entry.
    let observed = status.init_container_statuses.iter().flatten().count()
        + status.container_statuses.iter().flatten().count();
    // Deleting a pod stops every container, and one that exits 0 on SIGTERM reads `Completed`
    // until the pod is gone. `deletionTimestamp` is the delete request plus the grace period, in
    // seconds like `finishedAt`.
    let delete_requested = pod
        .metadata
        .deletion_timestamp
        .as_ref()
        .map(|at| at.0.as_second() - pod.metadata.deletion_grace_period_seconds.unwrap_or(0));
    // Whether a main container is started again after it exits 0, which makes its `Completed` a
    // crash. A wrapper script that waits for the server and then exits 0 reports every crash of
    // the server that way.
    let restarts_completed = pod
        .spec
        .as_ref()
        .and_then(|spec| spec.restart_policy.as_deref())
        .is_none_or(|policy| policy == "Always");
    // A native sidecar, an init container with `restartPolicy: Always`, is started again whatever
    // the pod's own policy says, so its `Completed` is a crash as well.
    let sidecar = |name: &str| {
        pod.spec.as_ref().is_some_and(|spec| {
            spec.init_containers
                .iter()
                .flatten()
                .any(|init| init.name == name && init.restart_policy.as_deref() == Some("Always"))
        })
    };
    let containers = status
        .init_container_statuses
        .iter()
        .flatten()
        .map(|container| (container, sidecar(&container.name)))
        .chain(
            status
                .container_statuses
                .iter()
                .flatten()
                .map(|container| (container, restarts_completed)),
        );
    for (container, restarted) in containers {
        let state = container.state.as_ref();
        let waiting = state.and_then(|state| state.waiting.as_ref());
        let terminated = state.and_then(|state| state.terminated.as_ref());
        // An exit from before the delete request is still the crash it was.
        let stopped_by_delete = delete_requested.is_some_and(|requested| {
            terminated
                .and_then(|terminated| terminated.finished_at.as_ref())
                .is_none_or(|finished| finished.0.as_second() >= requested)
        });
        let restarts_completed = restarted && !stopped_by_delete;
        let running = state.is_some_and(|state| state.running.is_some());
        let last_terminated = container
            .last_state
            .as_ref()
            .and_then(|last| last.terminated.as_ref());
        let times = if container.restart_count == 1 {
            "time"
        } else {
            "times"
        };
        let (reason, message) = if let Some(waiting) = waiting {
            (waiting.reason.clone(), waiting.message.clone())
        } else if let Some(terminated) = terminated {
            let message = terminated.message.clone().or_else(|| {
                (restarts_completed && container.restart_count > 0)
                    .then(|| format!("restarted {} {times}", container.restart_count))
            });
            (terminated.reason.clone(), message)
        } else if let Some(last) = last_terminated
            && running
            && !container.ready
            && container.restart_count > 0
        {
            // A crash loop spends part of every round running, so a deadline can find it here
            // rather than in back-off. A container that is ready again is left out whatever its
            // restart count, or every pod that once restarted would be listed on every failure.
            let last_reason = last
                .reason
                .as_deref()
                .map(|reason| format!("{reason}, "))
                .unwrap_or_default();
            (
                Some("Running".to_string()),
                Some(format!(
                    "not ready, restarted {} {times} (last: {last_reason}exit code {})",
                    container.restart_count, last.exit_code
                )),
            )
        } else {
            continue;
        };
        // A container merely starting up says `ContainerCreating` or `PodInitializing`, and
        // reporting those on a failure would be the same noise this whole method replaces.
        let Some(reason) = reason else { continue };
        if matches!(reason.as_str(), "ContainerCreating" | "PodInitializing")
            || (reason == "Completed" && !restarts_completed)
        {
            continue;
        }
        troubled.push(PodTrouble {
            pod: name.clone(),
            container: container.name.clone(),
            reason,
            message: message.unwrap_or_default(),
            exited: if terminated.is_some() {
                Some(Instance::Current)
            } else if last_terminated.is_some() {
                Some(Instance::Previous)
            } else {
                None
            },
        });
    }

    if observed == 0 {
        let unscheduled = status
            .conditions
            .iter()
            .flatten()
            .find(|c| c.type_ == "PodScheduled" && c.status == "False");
        troubled.push(PodTrouble {
            pod: name,
            container: "-".to_string(),
            reason: unscheduled
                .and_then(|c| c.reason.clone())
                .or_else(|| status.phase.clone())
                .unwrap_or_else(|| "Unknown".to_string()),
            message: unscheduled
                .and_then(|c| c.message.as_deref())
                .map(|message| one_line(message, MAX_SCHEDULER_MESSAGE))
                .unwrap_or_default(),
            exited: None,
        });
    }
    troubled
}

/// `text` sanitized, on one line, and cut to `max` characters with a trailing `…`.
fn one_line(text: &str, max: usize) -> String {
    let flat = crate::output::sanitize(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut: String = flat.chars().take(max - 1).collect();
    cut.push('…');
    cut
}

/// The report's view of `event`, aged against `now` by its latest occurrence.
///
/// A negative age is an event stamped in the future, which counts as undatable rather than recent.
pub fn cluster_event(event: &Event, now: k8s_openapi::jiff::Timestamp) -> ClusterEvent {
    // `Time` is a jiff timestamp, so the arithmetic uses k8s-openapi's re-exported jiff rather
    // than a second copy of the crate.
    let age = dump::last_seen(event)
        .and_then(|t| std::time::Duration::try_from(now.duration_since(t)).ok());
    ClusterEvent {
        event_type: event.type_.clone().unwrap_or_default(),
        reason: event.reason.clone().unwrap_or_default(),
        object: dump::involved_object(event),
        message: event.message.clone().unwrap_or_default(),
        count: dump::occurrences(event),
        age,
    }
}

/// The `helm uninstall` line for a release.
///
/// Public so the quoting can be tested without a cluster. Every field is quoted, as
/// `executor::helm_command` does for the install side: both lines go to a shell.
pub fn helm_uninstall_command(release: &str, namespace: &str) -> String {
    format!(
        "helm uninstall {} --namespace {} --ignore-not-found",
        crate::reactor::shell_quote(release),
        crate::reactor::shell_quote(namespace)
    )
}

/// A kubeconfig only the user can read, removed when this is dropped.
struct KubeconfigFile {
    path: std::path::PathBuf,
}

impl KubeconfigFile {
    fn write(contents: &str) -> Result<Self> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let path =
            std::env::temp_dir().join(format!("jig-kubeconfig-{:016x}", rand::random::<u64>()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("failed to create {}", path.display()))?;
        live_kubeconfigs()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(path.clone());
        // Owned before the write, so a failed write still removes the file.
        let written = Self { path };
        file.write_all(contents.as_bytes())
            .with_context(|| format!("failed to write {}", written.path.display()))?;
        Ok(written)
    }
}

impl Drop for KubeconfigFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        live_kubeconfigs()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.path);
    }
}

fn live_kubeconfigs() -> &'static std::sync::Mutex<std::collections::BTreeSet<std::path::PathBuf>> {
    static LIVE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::BTreeSet<std::path::PathBuf>>,
    > = std::sync::OnceLock::new();
    LIVE.get_or_init(Default::default)
}

/// Removes every kubeconfig a step with `as:` still holds, for a process about to exit without
/// dropping them. A SIGKILL leaves them behind, each with a token valid until it expires or its
/// ServiceAccount is deleted.
pub fn remove_kubeconfigs() {
    let live = live_kubeconfigs()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for path in live.iter() {
        let _ = std::fs::remove_file(path);
    }
}

/// A kubeconfig for the cluster `config` points at, authenticating with `token` only, with
/// `namespace` as the context's namespace, as a pod running as the ServiceAccount would have.
pub fn kubeconfig_for(config: &kube::Config, namespace: &str, token: &str) -> Result<String> {
    let mut cluster = serde_json::json!({ "server": config.cluster_url.to_string() });
    if let Some(certificates) = &config.root_cert {
        let mut pem = String::new();
        for der in certificates {
            let encoded = base64(der);
            let lines: Vec<&str> = encoded
                .as_bytes()
                .chunks(64)
                .map(|line| std::str::from_utf8(line).unwrap_or_default())
                .collect();
            pem.push_str("-----BEGIN CERTIFICATE-----\n");
            pem.push_str(&lines.join("\n"));
            pem.push_str("\n-----END CERTIFICATE-----\n");
        }
        cluster["certificate-authority-data"] = base64(pem.as_bytes()).into();
    } else if let Some(file) = &config.root_cert_file {
        cluster["certificate-authority"] = file.display().to_string().into();
    }
    if config.accept_invalid_certs {
        cluster["insecure-skip-tls-verify"] = true.into();
    }
    if let Some(name) = &config.tls_server_name {
        cluster["tls-server-name"] = name.clone().into();
    }
    if let Some(proxy) = &config.proxy_url {
        cluster["proxy-url"] = proxy.to_string().into();
    }
    let kubeconfig = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Config",
        "clusters": [{ "name": "jig", "cluster": cluster }],
        "users": [{ "name": "service-account", "user": { "token": token } }],
        "contexts": [{
            "name": "jig",
            "context": { "cluster": "jig", "user": "service-account", "namespace": namespace },
        }],
        "current-context": "jig",
    });
    yaml_serde::to_string(&kubeconfig).context("failed to write the kubeconfig")
}

/// The same encoding Kubernetes uses for bytes in JSON.
fn base64(bytes: &[u8]) -> String {
    serde_json::to_value(k8s_openapi::ByteString(bytes.to_vec()))
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The right `Api` for a resource, namespaced or not, decided by discovery rather than by the caller.
///
/// Every method must go through here. Building a namespaced path for a cluster-scoped resource
/// requests a URL that cannot exist, and the resulting 404 is indistinguishable from the one that
/// means owner-reference GC already removed the object.
///
/// Public so the scope decision can be tested without a cluster.
pub fn api_for(
    client: &Client,
    ar: &kube::api::ApiResource,
    caps: &kube::discovery::ApiCapabilities,
    namespace: &str,
) -> Api<DynamicObject> {
    if caps.scope == Scope::Namespaced {
        Api::namespaced_with(client.clone(), namespace, ar)
    } else {
        Api::all_with(client.clone(), ar)
    }
}

impl KubeReactor {
    /// [`Reactor::run_command`], with what the first Ctrl+C does to the command.
    async fn run_in_group(
        &self,
        command: &str,
        cwd: &std::path::Path,
        stdin: Stdin,
        deadline: Option<std::time::Instant>,
        on_interrupt: OnInterrupt,
    ) -> Result<CommandOutput> {
        let started = std::time::Instant::now();
        let mut builder = tokio::process::Command::new("bash");
        if let Some(kubeconfig) = &self.kubeconfig {
            builder.env("KUBECONFIG", &kubeconfig.path);
        }
        builder
            .args(["-euo", "pipefail", "-c", command])
            .current_dir(cwd)
            // Its own process group, so Ctrl+C reaches jig and not the child. Sharing jig's group
            // lets the terminal kill a `helm` first, which arrives as a step failure rather than a
            // cancellation, and teardown never runs.
            .process_group(0)
            .stdin(if stdin == Stdin::Closed {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Without this a timed-out command keeps running after jig stops waiting for it.
            .kill_on_drop(true);

        let mut child = builder.spawn().context("failed to execute command")?;
        // Declared after `child` so it drops first: the leader is at worst an unreaped zombie when
        // the group is signalled, so its id cannot have been reused.
        let group = crate::interrupt::ProcessGroup::register(
            child
                .id()
                .expect("a child that has not been awaited must have an id"),
            on_interrupt,
        );

        // Closing it is the end of file the command waits for, so it lives until the command exits,
        // or until the deadline returns early and drops it.
        let held_stdin = match stdin {
            Stdin::Closed => None,
            Stdin::Text(input) => {
                use tokio::io::AsyncWriteExt;
                // Dropped after writing so the child sees EOF; helm's `-f -` blocks until it does.
                let mut pipe = child
                    .stdin
                    .take()
                    .expect("stdin must be piped, as set above");
                pipe.write_all(input.as_bytes())
                    .await
                    .context("failed to write stdin to command")?;
                drop(pipe);
                None
            }
            Stdin::HeldOpen => child.stdin.take(),
        };

        // Read here rather than by `wait_with_output`, so what the command wrote survives the
        // deadline ending it: `read_to_end` grows the buffer as bytes arrive.
        let mut stdout_pipe = child
            .stdout
            .take()
            .expect("stdout must be piped, as set above");
        let mut stderr_pipe = child
            .stderr
            .take()
            .expect("stderr must be piped, as set above");
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let exited = async {
            use tokio::io::AsyncReadExt;
            let reads = async {
                let (out, err) = tokio::join!(
                    stdout_pipe.read_to_end(&mut stdout),
                    stderr_pipe.read_to_end(&mut stderr),
                );
                out.and(err).map(|_| ())
            };
            tokio::pin!(reads);
            let (status, read) = tokio::select! {
                status = child.wait() => (status, None),
                read = &mut reads => (child.wait().await, Some(read)),
            };
            let status = status.context("failed to execute command")?;
            // A process the command left in the background can hold the pipes open for as long as
            // it runs. Its group is left alone, as for any finished command, and only the reading
            // stops.
            let read = match read {
                Some(read) => read,
                None => tokio::time::timeout(PIPE_GRACE, &mut reads)
                    .await
                    .unwrap_or(Ok(())),
            };
            read.context("failed to read the command's output")?;
            Ok::<_, anyhow::Error>(status)
        };
        // Boxed so it can be dropped before `stdout` and `stderr` are read on a cut-off.
        let mut exited = Box::pin(exited);
        let status = match deadline {
            Some(deadline) => {
                let Ok(status) = tokio::time::timeout_at(deadline.into(), &mut exited).await else {
                    let ran_for = started.elapsed();
                    group.terminate();
                    // Waiting on `exited` reaps the shell and keeps reading what its trap writes.
                    let exited_in_grace =
                        tokio::time::timeout(crate::reactor::TERM_GRACE, &mut exited)
                            .await
                            .is_ok();
                    drop(exited);
                    if exited_in_grace {
                        group.finished();
                    } else {
                        // `kill_on_drop` would reach the shell alone.
                        group.kill();
                    }
                    return Err(CommandCutOff {
                        ran_for,
                        stdout: String::from_utf8_lossy(&stdout).to_string(),
                        stderr: String::from_utf8_lossy(&stderr).to_string(),
                        killed: !exited_in_grace,
                    }
                    .into());
                };
                status?
            }
            None => (&mut exited).await?,
        };
        drop(exited);
        group.finished();
        drop(held_stdin);

        Ok(CommandOutput {
            exit_code: status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&stdout).to_string(),
            stderr: String::from_utf8_lossy(&stderr).to_string(),
        })
    }

    /// Discovery for one kind, cached for the rest of the run once it succeeds.
    ///
    /// Fails when the cluster does not serve the kind, and asks again on the next call.
    async fn discover(
        &self,
        api_version: &str,
        kind: &str,
    ) -> Result<(kube::api::ApiResource, kube::discovery::ApiCapabilities)> {
        let key = (api_version.to_string(), kind.to_string());
        if let Some(hit) = self
            .discovery_cache
            .lock()
            .expect("the lock must not be poisoned")
            .get(&key)
            .cloned()
        {
            return Ok(hit);
        }

        let resolved = resolve_api_resource(&self.client, api_version, kind).await?;
        self.discovery_cache
            .lock()
            .expect("the lock must not be poisoned")
            .insert(key, resolved.clone());
        Ok(resolved)
    }

    /// Drops the cached discovery for one kind and asks the cluster again.
    ///
    /// For a 404 that is not a `NotFound` status: the request path itself is unknown, because the
    /// cluster stopped serving the kind after it was cached. Fails when that is so.
    async fn rediscover(&self, api_version: &str, kind: &str) -> Result<()> {
        self.discovery_cache
            .lock()
            .expect("the lock must not be poisoned")
            .remove(&(api_version.to_string(), kind.to_string()));
        self.discover(api_version, kind).await.map(|_| ())
    }
}

/// `context` and the API server's own account of the failure, for an error a person reads. kube's
/// Display repeats the message and appends a Debug dump of the response.
fn readable(error: kube::Error, context: String) -> anyhow::Error {
    match error {
        kube::Error::Api(status) => {
            let detail = if !status.message.is_empty() {
                status.message.clone()
            } else if !status.reason.is_empty() {
                status.reason.clone()
            } else {
                format!("HTTP {}", status.code)
            };
            anyhow::anyhow!("{context}: {detail}")
        }
        other => anyhow::Error::new(other).context(context),
    }
}

/// As [`readable`], with the API server's answer kept as a [`Refused`] the caller can read.
fn refused(error: kube::Error, request: String) -> anyhow::Error {
    match error {
        kube::Error::Api(status) => anyhow::Error::new(Refused {
            request,
            code: status.code,
            reason: status.reason,
            message: status.message,
        }),
        other => anyhow::Error::new(other).context(request),
    }
}

/// Which [`ProbeFailureKind`] a failed request is.
///
/// Public so the classification can be tested against errors built by hand, since a test cannot
/// make kube produce a TLS failure without a server.
pub fn probe_failure_kind(error: &kube::Error) -> ProbeFailureKind {
    if let kube::Error::Api(status) = error
        && matches!(status.code, 401 | 403)
    {
        return ProbeFailureKind::CredentialRejected;
    }
    // rustls's error arrives inside two nested `io::Error`s, and `io::Error::source()` skips the
    // error it wraps, so the chain is unwrapped by hand.
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = source {
        let mut unwrapped = current;
        while let Some(inner) = unwrapped
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
        {
            unwrapped = inner;
        }
        if let Some(rustls::Error::InvalidCertificate(_)) = unwrapped.downcast_ref() {
            return ProbeFailureKind::CertificateNotTrusted;
        }
        if unwrapped.is::<kube::client::AuthError>() {
            return ProbeFailureKind::CredentialUnavailable;
        }
        source = current.source();
    }
    ProbeFailureKind::NoAnswer
}

async fn resolve_api_resource(
    client: &Client,
    api_version: &str,
    kind: &str,
) -> Result<(kube::api::ApiResource, kube::discovery::ApiCapabilities)> {
    let (group, version) = if let Some((g, v)) = api_version.rsplit_once('/') {
        (g, v)
    } else {
        ("", api_version) // core API group
    };

    let gvk = kube::api::GroupVersionKind::gvk(group, version, kind);
    let (ar, caps) = discovery::oneshot::pinned_kind(client, &gvk)
        .await
        .with_context(|| format!("failed to discover API resource for {api_version}/{kind}"))?;

    Ok((ar, caps))
}

/// Every keyed list under `kind`, as document paths with array indices removed.
///
/// Kubernetes wraps object properties as `{"description": ..., "allOf": [{"$ref": ...}]}` and not a
/// bare `$ref`, so a resolver following only `$ref` silently finds nothing.
///
/// Public so the walk can be tested against a real schema document.
pub fn keys_for_kind(document: &serde_json::Value, api_version: &str, kind: &str) -> ListKeys {
    let Some(schemas) = document.get("components").and_then(|c| c.get("schemas")) else {
        return ListKeys::new();
    };

    // Matched on the group-version-kind marker rather than by guessing at the schema's dotted name,
    // which differs between core, named groups and CRDs.
    let (group, version) = match api_version.split_once('/') {
        Some((group, version)) => (group, version),
        None => ("", api_version),
    };
    let Some(root) = schemas.as_object().and_then(|all| {
        all.values().find(|schema| {
            schema
                .get("x-kubernetes-group-version-kind")
                .and_then(|gvks| gvks.as_array())
                .is_some_and(|gvks| {
                    gvks.iter().any(|gvk| {
                        gvk.get("kind").and_then(|k| k.as_str()) == Some(kind)
                            && gvk.get("group").and_then(|g| g.as_str()) == Some(group)
                            && gvk.get("version").and_then(|v| v.as_str()) == Some(version)
                    })
                })
        })
    }) else {
        return ListKeys::new();
    };

    let mut keys = ListKeys::new();
    collect_keys(root, schemas, "", &mut keys, 0, &mut Vec::new());
    keys
}

/// Follow `$ref`, including the `allOf`-wrapped form Kubernetes emits.
fn resolve<'a>(
    node: &'a serde_json::Value,
    schemas: &'a serde_json::Value,
) -> (&'a serde_json::Value, Option<String>) {
    let reference = node
        .get("$ref")
        .or_else(|| {
            node.get("allOf")
                .and_then(|all| all.as_array())
                .filter(|all| all.len() == 1)
                .and_then(|all| all[0].get("$ref"))
        })
        .and_then(|r| r.as_str());

    match reference {
        Some(reference) => {
            let name = reference.rsplit('/').next().unwrap_or_default().to_string();
            match schemas.get(&name) {
                Some(target) => (target, Some(name)),
                None => (node, None),
            }
        }
        None => (node, None),
    }
}

/// Depth and a seen-set on the schema name, because `$ref` cycles exist — JSONSchemaProps refers to
/// itself — and would otherwise recurse forever.
fn collect_keys(
    node: &serde_json::Value,
    schemas: &serde_json::Value,
    path: &str,
    keys: &mut ListKeys,
    depth: usize,
    seen: &mut Vec<String>,
) {
    const MAX_DEPTH: usize = 12;
    if depth > MAX_DEPTH {
        return;
    }

    let (node, _) = resolve(node, schemas);
    let Some(properties) = node.get("properties").and_then(|p| p.as_object()) else {
        return;
    };

    for (name, property) in properties {
        let child_path = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}.{name}")
        };
        // The resolved node has no `$ref` left, so this is the only chance to keep the name.
        let (property, property_ref) = resolve(property, schemas);

        let (next, reference) = if property.get("type").and_then(|t| t.as_str()) == Some("array") {
            if let Some(map_keys) = property
                .get("x-kubernetes-list-map-keys")
                .and_then(|k| k.as_array())
            {
                let fields: Vec<String> = map_keys
                    .iter()
                    .filter_map(|k| k.as_str().map(str::to_string))
                    .collect();
                if !fields.is_empty() {
                    keys.insert(child_path.clone(), fields);
                }
            }
            match property.get("items") {
                Some(items) => {
                    let (_, reference) = resolve(items, schemas);
                    (items, reference)
                }
                None => continue,
            }
        } else {
            (property, property_ref)
        };

        if let Some(reference) = &reference {
            if seen.contains(reference) {
                continue;
            }
            seen.push(reference.clone());
        }
        collect_keys(next, schemas, &child_path, keys, depth + 1, seen);
        if reference.is_some() {
            seen.pop();
        }
    }
}

/// The files `KUBECONFIG` lists, when it lists some and none of them exists.
fn missing_kubeconfig() -> Option<String> {
    let listed: Vec<std::path::PathBuf> = std::env::split_paths(&std::env::var_os("KUBECONFIG")?)
        .filter(|path| !path.as_os_str().is_empty())
        .collect();
    if listed.is_empty() || listed.iter().any(|path| path.exists()) {
        return None;
    }
    Some(
        listed
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", "),
    )
}
