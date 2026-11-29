//! The kubeconfig a step with `as:` hands its commands: the cluster jig talks to, and the
//! ServiceAccount's token as the only credential.
use anyhow::{Context, Result};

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
