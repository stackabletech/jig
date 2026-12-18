//! The SDP operators a case installs with stackablectl, and returning the cluster to none.
//!
//! Every Stackable CRD on the cluster is taken to be the case's: the install refuses to start while
//! one exists, and the removal deletes them all. An operator leaves its CRDs behind when it is
//! uninstalled, and a newer release's CRDs break the next install of an older one.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::Deserialize;
use yaml_serde::Value;

use crate::reactor::{KindRef, Reactor, ResourceRef, Stdin, shell_quote};

/// Where stackablectl installs operators unless told otherwise.
pub const OPERATOR_NAMESPACE: &str = "stackable-operators";

pub const STACKABLE_GROUP_SUFFIX: &str = ".stackable.tech";

/// Set on [`OPERATOR_NAMESPACE`] before the install runs, so `jig cleanup` finds the operators of
/// a jig killed before its teardown. The value is the run. The operators are in
/// [`crate::exclusive::OPERATORS_KEY`]. The namespace is deleted with the operators, and the record
/// with it.
pub const INSTALLED_BY_KEY: &str = "jig.stackable.tech/installed-by";

fn crd_kind() -> KindRef {
    KindRef::new("apiextensions.k8s.io/v1", "CustomResourceDefinition")
}

/// `--no-cache`, because stackablectl's cached release list does not know a release published
/// after it was written.
pub(crate) fn stackablectl(args: &[String], release_file: Option<&Path>) -> String {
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

/// Why the run cannot start, or `None` when it can. `installing` names the selected cases with an
/// `operators:`, and `path` is the `PATH` the commands run with.
pub fn stackablectl_refusal(installing: &[String], path: Option<&OsStr>) -> Option<String> {
    if installing.is_empty() || path.is_some_and(stackablectl_on) {
        return None;
    }
    let (cases, install) = if installing.len() == 1 {
        ("case", "installs")
    } else {
        ("cases", "install")
    };
    Some(format!(
        "{cases} {} {install} SDP operators with 'operators:', which runs stackablectl, and \
         stackablectl is not an executable file on PATH",
        installing.join(", "),
    ))
}

pub(crate) fn stackablectl_on(path: &OsStr) -> bool {
    std::env::split_paths(path).any(|dir| {
        std::fs::metadata(dir.join("stackablectl"))
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

const QUOTED_LINES: usize = 20;
const QUOTED_BYTES: usize = 2048;

/// The JSON object `output`, the stdout of `command`, starts with. An out-of-date stackablectl
/// prints an update notice after it. Fails naming `command` and quoting `output`.
pub(crate) fn json_object_printed_by(
    command: &str,
    output: &str,
) -> Result<serde_json::Map<String, serde_json::Value>> {
    serde_json::Map::deserialize(&mut serde_json::Deserializer::from_str(output)).map_err(|error| {
        if output.is_empty() {
            anyhow::anyhow!("`{command}` printed nothing, where jig reads a JSON object")
        } else {
            anyhow::anyhow!(
                "`{command}` did not print a JSON object: {error}\n{}",
                quote_output(output)
            )
        }
    })
}

/// An error for `output` of `command` that is JSON jig does not know how to read, saying `why`.
pub(crate) fn changed_format(command: &str, output: &str, why: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "`{command}` printed JSON jig cannot read: {why}\n{}",
        quote_output(output)
    )
}

/// `output` indented under a heading, cut at [`QUOTED_LINES`] lines or [`QUOTED_BYTES`] bytes,
/// whichever comes first, with a line saying so.
fn quote_output(output: &str) -> String {
    let mut end = output
        .match_indices('\n')
        .nth(QUOTED_LINES - 1)
        .map_or(output.len(), |(at, _)| at + 1)
        .min(QUOTED_BYTES);
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    let mut quote = "  its output:".to_string();
    for line in output[..end].lines() {
        quote.push_str("\n    ");
        quote.push_str(line);
    }
    if end < output.len() {
        quote.push_str("\n  (cut here: the output is ");
        quote.push_str(&output.len().to_string());
        quote.push_str(" bytes)");
    }
    quote
}

/// The operator version `release` names for each of `operators`, from `describe_output`, the output
/// of `command`, which is [`describe_command`]. Fails when the output is not JSON or not of the
/// format jig reads, which is checked for every one of `operators` first. The inner error is the
/// refusal when the release has no operator of that name. With no `operators`, the output is not
/// read.
pub fn versions(
    command: &str,
    describe_output: &str,
    release: &str,
    operators: &[String],
) -> Result<std::result::Result<BTreeMap<String, String>, String>> {
    if operators.is_empty() {
        return Ok(Ok(BTreeMap::new()));
    }
    let described = json_object_printed_by(command, describe_output)?;
    let products = described
        .get("products")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| changed_format(command, describe_output, "it has no `products` object"))?;
    let mut versions = BTreeMap::new();
    for operator in operators {
        let Some(product) = products.get(operator) else {
            continue;
        };
        let version = product
            .get("operatorVersion")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                changed_format(
                    command,
                    describe_output,
                    &format!("`products.{operator}` has no string `operatorVersion`"),
                )
            })?;
        versions.insert(operator.clone(), version.to_string());
    }
    if let Some(operator) = operators
        .iter()
        .find(|operator| !products.contains_key(*operator))
    {
        return Ok(Err(format!(
            "release {release} has no operator '{operator}'. `stackablectl release describe \
             {release}` lists its operators by the names stackablectl takes"
        )));
    }
    Ok(Ok(versions))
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
    versions(&command, &output.stdout, release, operators)?.map_err(anyhow::Error::msg)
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

fn webhook_configuration_kinds() -> [KindRef; 2] {
    [
        KindRef::new(
            "admissionregistration.k8s.io/v1",
            "MutatingWebhookConfiguration",
        ),
        KindRef::new(
            "admissionregistration.k8s.io/v1",
            "ValidatingWebhookConfiguration",
        ),
    ]
}

/// Whether a webhook of `configuration` calls a Service in [`OPERATOR_NAMESPACE`].
fn calls_operator_namespace(configuration: &Value) -> bool {
    configuration
        .get("webhooks")
        .and_then(Value::as_sequence)
        .is_some_and(|webhooks| {
            webhooks.iter().any(|webhook| {
                webhook
                    .get("clientConfig")
                    .and_then(|config| config.get("service"))
                    .and_then(|service| service.get("namespace"))
                    .and_then(Value::as_str)
                    == Some(OPERATOR_NAMESPACE)
            })
        })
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

/// Writes [`OPERATOR_NAMESPACE`] labelled with `run_id` and annotated with `operators`.
/// stackablectl installs into it as it is.
pub async fn record_install(
    reactor: &dyn Reactor,
    run_id: &str,
    operators: &[String],
) -> Result<()> {
    let namespace = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Namespace",
        "metadata": {
            "name": OPERATOR_NAMESPACE,
            "labels": {INSTALLED_BY_KEY: run_id},
            "annotations": {crate::exclusive::OPERATORS_KEY: operators.join(",")},
        },
    });
    let namespace: Value =
        yaml_serde::to_value(namespace).context("failed to build the operators' namespace")?;
    reactor.apply("", &namespace).await.with_context(|| {
        format!("failed to record the operators on namespace {OPERATOR_NAMESPACE} before installing them")
    })
}

/// An install [`record_install`] recorded, which a teardown that removed the operators would have
/// deleted with the namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedInstall {
    pub run_id: String,
    /// As stackablectl names them.
    pub operators: Vec<String>,
}

impl std::fmt::Display for RecordedInstall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let run_id = &self.run_id;
        write!(
            f,
            "namespace {OPERATOR_NAMESPACE} holds the operators {} that run {run_id} installed. \
             If that run is still going, wait for it, otherwise jig cleanup --run {run_id} \
             removes them",
            self.operators.join(", "),
        )
    }
}

/// The installs [`record_install`] recorded on a namespace `selector` picks.
pub async fn recorded_installs(
    reactor: &dyn Reactor,
    selector: &str,
) -> Result<Vec<RecordedInstall>> {
    let namespaces = reactor
        .list("", "v1", "Namespace", Some(selector))
        .await
        .with_context(|| format!("failed to list the namespaces labelled {selector}"))?;
    Ok(namespaces
        .iter()
        .filter_map(|namespace| {
            let metadata = namespace.get("metadata")?;
            let run_id = metadata.get("labels")?.get(INSTALLED_BY_KEY)?.as_str()?;
            let operators = metadata
                .get("annotations")
                .and_then(|annotations| annotations.get(crate::exclusive::OPERATORS_KEY))
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(RecordedInstall {
                run_id: run_id.to_string(),
                operators: operators
                    .split(',')
                    .filter(|operator| !operator.is_empty())
                    .map(str::to_string)
                    .collect(),
            })
        })
        .collect())
}

/// Uninstalls `operators`, deletes every webhook configuration calling a Service in
/// [`OPERATOR_NAMESPACE`] and every Stackable CRD, then deletes [`OPERATOR_NAMESPACE`] and waits
/// until it is gone, so the next install does not meet it terminating.
///
/// Run after the stacklets' namespaces are gone: a pod's volumes are unmounted by the secret and
/// listener operators. `warn` receives each webhook configuration and CRD that could not be
/// deleted. Fails when the uninstall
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
        .run_teardown_command(&command, deadline)
        .await
        .with_context(|| format!("failed to run {command}"))?;
    if output.exit_code != 0 {
        anyhow::bail!(
            "{command} exited {}: {}",
            output.exit_code,
            output.stderr.trim()
        );
    }

    // commons-operator creates its restarter webhook itself, so the Helm uninstall leaves it behind,
    // calling a Service that no longer exists.
    for kind in webhook_configuration_kinds() {
        let configurations = reactor
            .list("", &kind.api_version, &kind.kind, None)
            .await
            .with_context(|| format!("failed to list the {}s", kind.kind))?;
        for name in configurations
            .iter()
            .filter(|configuration| calls_operator_namespace(configuration))
            .filter_map(name_of)
        {
            let configuration = ResourceRef {
                kind: kind.clone(),
                name,
            };
            if let Err(error) = reactor.delete("", &configuration).await {
                warn(format!("{error:#}"));
            }
        }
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
