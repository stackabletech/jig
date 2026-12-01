//! The kubeconfigs jig hands the commands it runs: the run's own, pinned to the one context it
//! resolved at startup, and the one a step with `as:` gets, with the ServiceAccount's token as the
//! only credential.
use anyhow::{Context, Result};
use kube::config::Kubeconfig;

/// A kubeconfig only the user can read, removed when this is dropped.
pub(crate) struct KubeconfigFile {
    path: std::path::PathBuf,
}

impl KubeconfigFile {
    pub(crate) fn write(contents: &str) -> Result<Self> {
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

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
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

/// Removes every kubeconfig jig wrote that is still live, for a process about to exit without
/// dropping them. A SIGKILL leaves them behind, each with the credential it holds: the run's own,
/// or a ServiceAccount token valid until it expires or its ServiceAccount is deleted.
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

/// `kubeconfig` cut down to one context, `context` or else its current one, made the current
/// context, with the cluster and the user that context names.
///
/// The certificate and key files the cluster and the user name are read into their `-data`
/// fields, so the result stands alone. Where both are set the `-data` field wins and the file is
/// dropped, as kubectl does. A `tokenFile` stays a path, because whatever writes it rotates the
/// token in place.
///
/// Fails naming the contexts there are when `context` is not one of them, or when neither it nor
/// a current context is set, and when a file it names cannot be read.
pub fn pin(kubeconfig: &Kubeconfig, context: Option<&str>) -> Result<Kubeconfig> {
    let available = || {
        let names: Vec<&str> = kubeconfig
            .contexts
            .iter()
            .map(|context| context.name.as_str())
            .collect();
        if names.is_empty() {
            "it has none".to_string()
        } else {
            format!("it has {}", names.join(", "))
        }
    };
    let Some(name) = context.or(kubeconfig.current_context.as_deref()) else {
        anyhow::bail!(
            "the kubeconfig sets no current context, so name one with --context; {}",
            available()
        );
    };
    let Some(named) = kubeconfig.contexts.iter().find(|named| named.name == name) else {
        anyhow::bail!("the kubeconfig has no context '{name}'; {}", available());
    };
    let chosen = named
        .context
        .as_ref()
        .with_context(|| format!("context '{name}' in the kubeconfig names no cluster"))?;

    let mut cluster = kubeconfig
        .clusters
        .iter()
        .find(|cluster| cluster.name == chosen.cluster)
        .with_context(|| {
            format!(
                "context '{name}' names the cluster '{}', which the kubeconfig does not have",
                chosen.cluster
            )
        })?
        .clone();
    if let Some(cluster) = &mut cluster.cluster
        && let Some(path) = cluster.certificate_authority.take()
        && cluster.certificate_authority_data.is_none()
    {
        cluster.certificate_authority_data = Some(base64(&read(&path)?));
    }

    let mut users = Vec::new();
    if let Some(user) = &chosen.user {
        let mut named_user = kubeconfig
            .auth_infos
            .iter()
            .find(|named_user| &named_user.name == user)
            .with_context(|| {
                format!(
                    "context '{name}' names the user '{user}', which the kubeconfig does not have"
                )
            })?
            .clone();
        if let Some(auth_info) = &mut named_user.auth_info {
            if let Some(path) = auth_info.client_certificate.take()
                && auth_info.client_certificate_data.is_none()
            {
                auth_info.client_certificate_data = Some(base64(&read(&path)?));
            }
            if let Some(path) = auth_info.client_key.take()
                && auth_info.client_key_data.is_none()
            {
                auth_info.client_key_data = Some(base64(&read(&path)?).into());
            }
        }
        users.push(named_user);
    }

    Ok(Kubeconfig {
        clusters: vec![cluster],
        auth_infos: users,
        contexts: vec![named.clone()],
        current_context: Some(name.to_string()),
        api_version: Some("v1".to_string()),
        kind: Some("Config".to_string()),
        ..Kubeconfig::default()
    })
}

fn read(path: &str) -> Result<Vec<u8>> {
    std::fs::read(path)
        .with_context(|| format!("failed to read {path}, which the kubeconfig names"))
}

/// The same encoding Kubernetes uses for bytes in JSON.
fn base64(bytes: &[u8]) -> String {
    serde_json::to_value(k8s_openapi::ByteString(bytes.to_vec()))
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}
