//! The SDP operators a case installs with stackablectl, and returning the cluster to none.
//!
//! Every Stackable CRD on the cluster is taken to be the case's: the install refuses to start while
//! one exists, and the removal deletes them all. An operator leaves its CRDs behind when it is
//! uninstalled, and a newer release's CRDs break the next install of an older one.

use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use yaml_serde::Value;

use crate::reactor::{KindRef, Reactor, ResourceRef, Stdin, shell_quote};

/// Where stackablectl installs operators unless told otherwise.
pub const OPERATOR_NAMESPACE: &str = "stackable-operators";

pub const STACKABLE_GROUP_SUFFIX: &str = ".stackable.tech";

fn crd_kind() -> KindRef {
    KindRef::new("apiextensions.k8s.io/v1", "CustomResourceDefinition")
}

/// `--no-cache`, because stackablectl's cached release list does not know a release published
/// after it was written.
fn stackablectl(args: &[String], release_file: Option<&Path>) -> String {
    let mut parts = vec!["stackablectl".to_string()];
    parts.extend(args.iter().cloned());
    parts.push("--no-cache".to_string());
    if let Some(file) = release_file {
        parts.push("--release-file".to_string());
        parts.push(shell_quote(&file.to_string_lossy()));
    }
    parts.join(" ")
}

pub fn install_command(release: &str, operators: &[String], release_file: Option<&Path>) -> String {
    let mut args = vec![
        "release".to_string(),
        "install".to_string(),
        shell_quote(release),
    ];
    for operator in operators {
        args.push("-i".to_string());
        args.push(shell_quote(operator));
    }
    stackablectl(&args, release_file)
}

/// Upgrades the operators that are installed, and only those.
pub fn upgrade_command(release: &str, release_file: Option<&Path>) -> String {
    stackablectl(
        &[
            "release".to_string(),
            "upgrade".to_string(),
            shell_quote(release),
        ],
        release_file,
    )
}

pub fn describe_command(release: &str, release_file: Option<&Path>) -> String {
    stackablectl(
        &[
            "release".to_string(),
            "describe".to_string(),
            shell_quote(release),
            "-o".to_string(),
            "json".to_string(),
        ],
        release_file,
    )
}

pub fn uninstall_command(operators: &[String]) -> String {
    let mut args = vec!["operator".to_string(), "uninstall".to_string()];
    args.extend(operators.iter().map(|operator| shell_quote(operator)));
    stackablectl(&args, None)
}

/// The operator version `release` names for each of `operators`, from the output of
/// [`describe_command`].
pub fn versions(
    describe_output: &str,
    release: &str,
    operators: &[String],
) -> Result<BTreeMap<String, String>> {
    let described: serde_json::Value = serde_json::from_str(describe_output)
        .with_context(|| format!("stackablectl did not describe release {release} as JSON"))?;
    let mut versions = BTreeMap::new();
    for operator in operators {
        let version = described
            .get("products")
            .and_then(|products| products.get(operator))
            .and_then(|product| product.get("operatorVersion"))
            .and_then(serde_json::Value::as_str)
            .with_context(|| {
                format!(
                    "release {release} has no operator '{operator}'. `stackablectl release \
                     describe {release}` lists its operators by the names stackablectl takes"
                )
            })?;
        versions.insert(operator.clone(), version.to_string());
    }
    Ok(versions)
}

/// Asks stackablectl which operator version `release` names for each of `operators`.
pub async fn release_versions(
    reactor: &dyn Reactor,
    release: &str,
    operators: &[String],
    release_file: Option<&Path>,
    cwd: &Path,
    deadline: Instant,
) -> Result<BTreeMap<String, String>> {
    let command = describe_command(release, release_file);
    let output = reactor
        .run_command(&command, cwd, Stdin::Closed, Some(deadline))
        .await
        .with_context(|| format!("failed to run {command}"))?;
    if output.exit_code != 0 {
        anyhow::bail!(
            "{command} exited {}: {}",
            output.exit_code,
            output.stderr.trim()
        );
    }
    versions(&output.stdout, release, operators)
}

/// Every CRD of a `*.stackable.tech` group, whole.
pub async fn stackable_crds(reactor: &dyn Reactor) -> Result<Vec<Value>> {
    let kind = crd_kind();
    let crds = reactor
        .list("", &kind.api_version, &kind.kind, None)
        .await
        .context("failed to list the CustomResourceDefinitions")?;
    Ok(crds
        .into_iter()
        .filter(|crd| {
            crd.get("spec")
                .and_then(|spec| spec.get("group"))
                .and_then(Value::as_str)
                .is_some_and(|group| group.ends_with(STACKABLE_GROUP_SUFFIX))
        })
        .collect())
}

fn name_of(object: &Value) -> Option<String> {
    Some(object.get("metadata")?.get("name")?.as_str()?.to_string())
}

/// The names of [`stackable_crds`].
pub async fn stackable_crd_names(reactor: &dyn Reactor) -> Result<Vec<String>> {
    Ok(stackable_crds(reactor)
        .await?
        .iter()
        .filter_map(name_of)
        .collect())
}

/// Uninstalls `operators`, deletes every Stackable CRD, then deletes [`OPERATOR_NAMESPACE`] and
/// waits until it is gone, so the next install does not meet it terminating.
///
/// Run after the stacklets' namespaces are gone: a pod's volumes are unmounted by the secret and
/// listener operators. `warn` receives each CRD that could not be deleted. Fails when the uninstall
/// fails, or when the namespace is still there at `deadline`.
pub async fn remove(
    reactor: &dyn Reactor,
    operators: &[String],
    deadline: Instant,
    interval: Duration,
    warn: &(dyn Fn(String) + Sync),
) -> Result<Vec<String>> {
    let command = uninstall_command(operators);
    let output = reactor
        .run_command(&command, Path::new("."), Stdin::Closed, Some(deadline))
        .await
        .with_context(|| format!("failed to run {command}"))?;
    if output.exit_code != 0 {
        anyhow::bail!(
            "{command} exited {}: {}",
            output.exit_code,
            output.stderr.trim()
        );
    }

    let crds = stackable_crd_names(reactor).await?;
    for name in &crds {
        let crd = ResourceRef {
            kind: crd_kind(),
            name: name.clone(),
        };
        if let Err(error) = reactor.delete("", &crd).await {
            warn(format!("{error:#}"));
        }
    }

    reactor
        .delete_namespace(OPERATOR_NAMESPACE)
        .await
        .with_context(|| format!("failed to delete namespace {OPERATOR_NAMESPACE}"))?;
    crate::poll::poll_until_through_interrupt(deadline, interval, || async {
        match reactor.namespace_status(OPERATOR_NAMESPACE).await? {
            None => Ok(()),
            Some(_) => anyhow::bail!("namespace {OPERATOR_NAMESPACE} is still terminating"),
        }
    })
    .await?;
    Ok(crds)
}
