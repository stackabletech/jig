use anyhow::{Context, Result};
use async_trait::async_trait;
use k8s_openapi::api::core::v1::{Event, Namespace};
use k8s_openapi::apimachinery::pkg::apis::meta::v1 as metav1;
use kube::{
    api::{Api, DeleteParams, DynamicObject, ListParams, Patch, PatchParams, PostParams},
    discovery::{self, verbs, Discovery, Scope},
    Client,
};
use serde_yaml::Value;
use std::process::Stdio;

use crate::reactor::{ClusterEvent, CommandOutput, DeleteGrace, KindRef, Reactor, ResourceRef};

pub struct KubeReactor {
    client: Client,
}

impl KubeReactor {
    pub async fn new() -> Result<Self> {
        let client = Client::try_default()
            .await
            .context("failed to create Kubernetes client")?;
        Ok(Self { client })
    }
}

#[async_trait]
impl Reactor for KubeReactor {
    async fn apply(&self, namespace: &str, resource: &Value) -> Result<()> {
        let json_value: serde_json::Value = serde_yaml::from_value(resource.clone())
            .context("failed to convert YAML to JSON")?;

        let api_version = resource
            .get("apiVersion")
            .and_then(|v| v.as_str())
            .context("resource missing apiVersion")?;
        let kind = resource
            .get("kind")
            .and_then(|v| v.as_str())
            .context("resource missing kind")?;
        let name = resource
            .get("metadata")
            .and_then(|m| m.get("name"))
            .and_then(|n| n.as_str())
            .context("resource missing metadata.name")?;

        let (ar, caps) = resolve_api_resource(&self.client, api_version, kind).await?;
        let api = api_for(&self.client, &ar, &caps, namespace);

        let patch_params = PatchParams::apply("bbq").force();
        let _: DynamicObject = api
            .patch(name, &patch_params, &Patch::Apply(&json_value))
            .await
            .with_context(|| format!("failed to apply {kind}/{name}"))?;

        Ok(())
    }

    async fn get(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<Value> {
        let (ar, caps) = resolve_api_resource(&self.client, api_version, kind).await?;
        let api = api_for(&self.client, &ar, &caps, namespace);

        // "Not found" is the normal state while an assertion polls, so it gets a short message.
        // The raw kube error carries the message three times over plus a Debug of ErrorResponse,
        // which is unreadable in a failure report.
        let obj: DynamicObject = match api.get(name).await {
            Ok(obj) => obj,
            Err(kube::Error::Api(e)) if e.code == 404 => {
                anyhow::bail!("{kind}/{name} not found")
            }
            Err(e) => return Err(e).with_context(|| format!("failed to get {kind}/{name}")),
        };

        let json = serde_json::to_value(&obj).context("failed to serialize resource to JSON")?;
        let yaml: Value = serde_yaml::from_value(
            serde_json::from_value(json).context("JSON to YAML conversion")?,
        )?;
        Ok(yaml)
    }

    async fn create_namespace(&self, name: &str) -> Result<()> {
        let ns_api: Api<Namespace> = Api::all(self.client.clone());
        let ns = serde_json::from_value(serde_json::json!({
            "apiVersion": "v1",
            "kind": "Namespace",
            "metadata": {
                "name": name,
                "labels": {
                    "app.kubernetes.io/managed-by": "bbq"
                }
            }
        }))
        .context("failed to build namespace object")?;

        ns_api
            .create(&PostParams::default(), &ns)
            .await
            .with_context(|| format!("failed to create namespace: {name}"))?;

        Ok(())
    }

    async fn delete_namespace(&self, name: &str) -> Result<()> {
        let ns_api: Api<Namespace> = Api::all(self.client.clone());
        ns_api
            .delete(name, &Default::default())
            .await
            .with_context(|| format!("failed to delete namespace: {name}"))?;
        Ok(())
    }

    async fn run_command(&self, command: &str) -> Result<CommandOutput> {
        let output = tokio::process::Command::new("bash")
            .args(["-euo", "pipefail", "-c", command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Without this a timed-out command keeps running after bbq stops waiting for it.
            .kill_on_drop(true)
            .output()
            .await
            .context("failed to execute command")?;

        Ok(CommandOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        })
    }

    async fn discover_kinds(&self, group_suffix: &str) -> Result<Vec<KindRef>> {
        let discovery = Discovery::new(self.client.clone())
            .run()
            .await
            .context("failed to run API discovery")?;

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
        let (ar, _) = resolve_api_resource(&self.client, &kind.api_version, &kind.kind).await?;
        let api: Api<DynamicObject> = Api::namespaced_with(self.client.clone(), namespace, &ar);

        let mut params = ListParams::default();
        if let Some(selector) = label_selector {
            params = params.labels(selector);
        }

        let list = api
            .list(&params)
            .await
            .with_context(|| format!("failed to list {kind} in {namespace}"))?;

        Ok(list
            .items
            .into_iter()
            .filter_map(|obj| obj.metadata.name)
            .collect())
    }

    async fn delete_collection(
        &self,
        namespace: &str,
        kind: &KindRef,
        label_selector: Option<&str>,
        grace: DeleteGrace,
    ) -> Result<()> {
        let (ar, _) = resolve_api_resource(&self.client, &kind.api_version, &kind.kind).await?;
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
            .with_context(|| format!("failed to delete {kind} in {namespace}"))?;

        Ok(())
    }

    async fn resource_exists(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<bool> {
        let (ar, caps) = resolve_api_resource(&self.client, api_version, kind).await?;
        let api = api_for(&self.client, &ar, &caps, namespace);

        // get_opt distinguishes "not found" from a transport or permission failure, which a bare
        // get cannot: an absent assertion must not pass because the API server was unreachable.
        api.get_opt(name)
            .await
            .map(|found| found.is_some())
            .with_context(|| format!("failed to check whether {kind}/{name} exists"))
    }

    async fn delete(&self, namespace: &str, resource: &ResourceRef) -> Result<()> {
        let (ar, caps) =
            resolve_api_resource(&self.client, &resource.kind.api_version, &resource.kind.kind)
                .await?;
        let api = api_for(&self.client, &ar, &caps, namespace);

        // Already gone is the expected case: owner-reference GC runs concurrently with teardown.
        match api.delete(&resource.name, &DeleteParams::default()).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
            Err(e) => Err(e).with_context(|| format!("failed to delete {resource}")),
        }
    }

    /// Newest last, because that is the order you read a log in and the last line is usually the one
    /// that matters. `Normal` events are dropped: a converging namespace produces dozens of them and
    /// they bury the one line that explains the failure.
    async fn warning_events(&self, namespace: &str) -> Result<Vec<ClusterEvent>> {
        let api: Api<Event> = Api::namespaced(self.client.clone(), namespace);
        let events = api
            .list(&ListParams::default().fields("type=Warning"))
            .await
            .with_context(|| format!("failed to list events in {namespace}"))?;

        let mut collected: Vec<(Option<String>, ClusterEvent)> = events
            .into_iter()
            .map(|event| {
                let involved = event.involved_object;
                let object = match (involved.kind, involved.name) {
                    (Some(kind), Some(name)) => format!("{kind}/{name}"),
                    (None, Some(name)) => name,
                    _ => "<unknown>".to_string(),
                };
                let stamp = event
                    .last_timestamp
                    .or(event.event_time.map(|t| metav1::Time(t.0)))
                    .map(|t| t.0.to_rfc3339());
                (
                    stamp,
                    ClusterEvent {
                        event_type: event.type_.unwrap_or_default(),
                        reason: event.reason.unwrap_or_default(),
                        object,
                        message: event.message.unwrap_or_default(),
                        count: event.count.unwrap_or(1),
                    },
                )
            })
            .collect();

        // The API does not promise an order, and an unordered list of complaints is much harder to
        // read than a timeline.
        collected.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(collected.into_iter().map(|(_, event)| event).collect())
    }

    async fn namespace_exists(&self, name: &str) -> Result<bool> {
        let ns_api: Api<Namespace> = Api::all(self.client.clone());
        match ns_api.get_opt(name).await {
            Ok(namespace) => Ok(namespace.is_some()),
            Err(e) => Err(e).with_context(|| format!("failed to check namespace: {name}")),
        }
    }
}

/// The right `Api` for a resource, namespaced or not, decided by discovery rather than by the caller.
///
/// One helper instead of the branch repeated per method. `delete` was the method written without it:
/// it built a namespaced path for every resource, so a cluster-scoped delete requested a URL that
/// cannot exist, got a 404, and had that 404 swallowed by the arm that exists for "owner-reference GC
/// already removed this". Three `AuthenticationClass`/`SecretClass` objects survived 21 hours and
/// every run reported clean.
///
/// Public so the scope decision can be tested without a cluster. Everything else in this file needs a
/// real API server, which is exactly why the bug lived here and nowhere else.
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
