use anyhow::{Context, Result};
use async_trait::async_trait;
use k8s_openapi::api::core::v1::Namespace;
use kube::{
    api::{Api, DynamicObject, Patch, PatchParams, PostParams},
    discovery::{self, Scope},
    Client,
};
use serde_yaml::Value;
use std::process::Stdio;

use crate::reactor::{CommandOutput, Reactor};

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

        let api: Api<DynamicObject> = if caps.scope == Scope::Namespaced {
            Api::namespaced_with(self.client.clone(), namespace, &ar)
        } else {
            Api::all_with(self.client.clone(), &ar)
        };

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

        let api: Api<DynamicObject> = if caps.scope == Scope::Namespaced {
            Api::namespaced_with(self.client.clone(), namespace, &ar)
        } else {
            Api::all_with(self.client.clone(), &ar)
        };

        let obj: DynamicObject = api
            .get(name)
            .await
            .with_context(|| format!("failed to get {kind}/{name}"))?;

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
            .output()
            .await
            .context("failed to execute command")?;

        Ok(CommandOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        })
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
