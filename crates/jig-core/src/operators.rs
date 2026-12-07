//! The operators a run depends on, and which build of each one is running.
//!
//! An operator is found through the conversion webhook of a CRD the run applies: the webhook names a
//! Service, and the Service's selector names the pods behind it. That Service is the one link plain
//! Kubernetes keeps from a CRD to the process that serves it, so this needs no knowledge of how an
//! operator is named or installed. A controller that serves no conversion webhook cannot be found
//! this way, and its CRDs are listed in `without_webhook`.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use serde::Serialize;
use yaml_serde::Value;

use crate::reactor::Reactor;

/// How much of the start of a log is read for the build line. Stackable operators log it first.
const LOG_HEAD_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RunOperators {
    pub operators: Vec<Operator>,
    /// CRDs the run applies whose conversion strategy names no Service.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub without_webhook: Vec<String>,
}

/// What serves the conversion webhook of one or more CRDs the run applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Operator {
    /// `<namespace>/<name>` of the webhook's Service.
    pub service: String,
    /// The CRDs it serves the webhook for, among those the run applies.
    pub crds: Vec<String>,
    /// One entry per container of each running pod behind the Service. Empty when no pod is
    /// behind it, such as for an operator run from a local build with the Service routed to it,
    /// and when `service_gone` is set.
    pub containers: Vec<OperatorContainer>,
    /// The Service does not exist, as for the CRDs a removed operator left behind. Nothing serves
    /// these CRDs, so this entry never stands for a running operator.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub service_gone: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperatorContainer {
    pub namespace: String,
    pub pod: String,
    pub container: String,
    /// As the pod spec names it.
    pub image: String,
    /// What the image resolved to. `None` before the image was pulled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_id: Option<String>,
    /// The `git_version` the process logged when it started, where it logs one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The `pkg_version` it logged, which is the operator version a release names. A build from
    /// `main` logs `0.0.0-dev` here and a commit as its `git_version`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package_version: Option<String>,
}

impl RunOperators {
    /// The `(namespace, pods)` whose logs a failed combination saves.
    pub fn pods_by_namespace(&self) -> BTreeMap<String, Vec<String>> {
        let mut pods: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for container in self.operators.iter().flat_map(|o| &o.containers) {
            pods.entry(container.namespace.clone())
                .or_default()
                .insert(container.pod.clone());
        }
        pods.into_iter()
            .map(|(namespace, pods)| (namespace, pods.into_iter().collect()))
            .collect()
    }

    /// The `operator` lines of the startup block.
    pub fn startup_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for operator in &self.operators {
            let name = operator
                .service
                .split_once('/')
                .map_or(operator.service.as_str(), |(_, name)| name);
            if operator.service_gone {
                lines.push(format!(
                    "{name}  not running in the cluster: Service {} does not exist",
                    operator.service
                ));
            } else if operator.containers.is_empty() {
                lines.push(format!(
                    "{name}  not running in the cluster: no pod behind Service {}",
                    operator.service
                ));
            }
            // A sidecar in the operator's pod, such as the CSI provisioner beside the listener
            // operator, logs no build. Where one container does, that container is the operator.
            let logs_a_build = operator.containers.iter().any(|c| c.version.is_some());
            for c in operator
                .containers
                .iter()
                .filter(|c| !logs_a_build || c.version.is_some())
            {
                let digest = c
                    .image_id
                    .as_deref()
                    .and_then(short_digest)
                    .map_or_default(|digest| format!(" ({digest})"));
                let version = c
                    .version
                    .as_ref()
                    .map_or_default(|version| format!(", version {version}"));
                lines.push(format!("{name}  {}{digest}{version}", c.image));
            }
        }
        for crd in &self.without_webhook {
            lines.push(format!("unknown for {crd}: it has no conversion webhook"));
        }
        lines
    }
}

/// `sha256:` and the first 12 hex digits of an `imageID`, or `None` when it names no digest.
pub fn short_digest(image_id: &str) -> Option<String> {
    let (_, digest) = image_id.rsplit_once("sha256:")?;
    Some(format!(
        "sha256:{}",
        digest.chars().take(12).collect::<String>()
    ))
}

/// The first `git_version` a log line carries, quoted (`built_info.git_version="26.7.0"`) or bare.
pub fn version_from_log(log: &str) -> Option<String> {
    field_from_log(log, "git_version=")
}

fn field_from_log(log: &str, key: &str) -> Option<String> {
    let (_, rest) = log.split_once(key)?;
    let value = match rest.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next()?,
        None => rest.split_whitespace().next()?,
    };
    (!value.is_empty()).then(|| value.to_string())
}

/// Finds the operators serving the CRDs among `applied`, the `(apiVersion, kind)` pairs a run
/// applies. Unbounded in time: the caller limits it.
pub async fn find(
    reactor: &dyn Reactor,
    applied: &BTreeSet<(String, String)>,
) -> Result<RunOperators> {
    let mut crds = Vec::new();
    // A CRD's group has a dot in it, so `v1` and `apps/v1` cannot be one. Each kind is one read of
    // its own CRD rather than a list of every CRD, which runs to megabytes on a busy cluster.
    for (api_version, kind) in applied {
        let Some((group, _)) = api_version.split_once('/') else {
            continue;
        };
        if !group.contains('.') {
            continue;
        }
        if let Some(crd) = reactor
            .custom_resource_definition(api_version, kind)
            .await
            .with_context(|| format!("failed to read the CustomResourceDefinition of {kind}"))?
        {
            crds.push(crd);
        }
    }
    behind_webhooks(reactor, &crds).await
}

/// Finds the operators serving every CRD of a `*.stackable.tech` group. Lists every CRD, so it is
/// for a cluster an exclusive case has to itself.
pub async fn find_stackable(reactor: &dyn Reactor) -> Result<RunOperators> {
    let crds = crate::release::stackable_crds(reactor).await?;
    behind_webhooks(reactor, &crds).await
}

/// Finds each of `names`, as stackablectl names them, by the pods of its Helm release in
/// `namespace`, which carry `app.kubernetes.io/instance=<name>-operator`. Each is named as its
/// Service would be, `<namespace>/<name>-operator`, which is what [`not_at`] looks for.
///
/// Unlike [`find_stackable`] this needs no conversion webhook, which the operators of SDP 25.11
/// and older do not serve. A DaemonSet of the release, such as a CSI node driver, counts too, so
/// every running pod of the release has to log the version.
pub async fn find_released<'a>(
    reactor: &dyn Reactor,
    namespace: &str,
    names: impl IntoIterator<Item = &'a String>,
) -> Result<RunOperators> {
    let mut found = RunOperators::default();
    for name in names {
        let release = format!("{name}-operator");
        let containers = containers_selected(
            reactor,
            namespace,
            &format!("app.kubernetes.io/instance={release}"),
            &format!("Helm release {namespace}/{release}"),
        )
        .await?;
        found.operators.push(Operator {
            service: format!("{namespace}/{release}"),
            crds: Vec::new(),
            containers,
            service_gone: false,
        });
    }
    Ok(found)
}

/// The operators among `names`, as stackablectl names them, found as [`find_stackable`] finds them,
/// and, while some Stackable CRD serves no conversion webhook, the rest as [`find_released`] finds
/// them in [`crate::release::OPERATOR_NAMESPACE`].
///
/// The CRDs of SDP 25.11 and older come from the Helm chart without a webhook, so only the pods of
/// the release lead to their operator. A later operator registers its CRDs, webhook included, once
/// it runs, so before that its pods alone would count it as up while its kinds are not served yet.
pub async fn find_installed<'a>(
    reactor: &dyn Reactor,
    names: impl IntoIterator<Item = &'a String>,
) -> Result<RunOperators> {
    let mut found = find_stackable(reactor).await?;
    if found.without_webhook.is_empty() {
        return Ok(found);
    }
    let unserved: Vec<&String> = names
        .into_iter()
        .filter(|name| {
            let service = format!("{name}-operator");
            !found.operators.iter().any(|operator| {
                !operator.service_gone
                    && operator.service.rsplit('/').next() == Some(service.as_str())
            })
        })
        .collect();
    let released = find_released(reactor, crate::release::OPERATOR_NAMESPACE, unserved).await?;
    found.operators.extend(released.operators);
    Ok(found)
}

/// Groups `crds` by the Service their conversion webhook names, and reads the pods behind each.
async fn behind_webhooks(reactor: &dyn Reactor, crds: &[Value]) -> Result<RunOperators> {
    let mut found = RunOperators::default();
    let mut by_service: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for crd in crds {
        let name = crd
            .get("metadata")
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        // A kind applied at two versions is one CRD.
        if !seen.insert(name.clone()) {
            continue;
        }
        match conversion_service(crd) {
            Some(service) => by_service.entry(service).or_default().push(name),
            None => found.without_webhook.push(name),
        }
    }

    for ((namespace, service), mut crds) in by_service {
        crds.sort();
        let containers = containers_behind(reactor, &namespace, &service).await?;
        found.operators.push(Operator {
            service: format!("{namespace}/{service}"),
            crds,
            service_gone: containers.is_none(),
            containers: containers.unwrap_or_default(),
        });
    }
    found.without_webhook.sort();
    Ok(found)
}

/// `(namespace, name)` of the Service a CRD's conversion webhook names.
pub fn conversion_service(crd: &Value) -> Option<(String, String)> {
    let service = crd
        .get("spec")?
        .get("conversion")?
        .get("webhook")?
        .get("clientConfig")?
        .get("service")?;
    Some((
        service.get("namespace")?.as_str()?.to_string(),
        service.get("name")?.as_str()?.to_string(),
    ))
}

/// The containers of the running pods behind a Service, or `None` when the Service does not exist.
/// Fails on any other error reading it, so an API server that refuses or does not answer is never
/// taken for a missing Service.
async fn containers_behind(
    reactor: &dyn Reactor,
    namespace: &str,
    service: &str,
) -> Result<Option<Vec<OperatorContainer>>> {
    let object = match reactor.get(namespace, "v1", "Service", service).await {
        Ok(object) => object,
        Err(e) => {
            // A removed operator leaves behind the CRDs it registered, whose webhook names a
            // Service that is gone.
            let gone = matches!(
                reactor
                    .resource_exists(namespace, "v1", "Service", service)
                    .await,
                Ok(false)
            );
            if gone {
                return Ok(None);
            }
            return Err(e).with_context(|| format!("failed to read Service {namespace}/{service}"));
        }
    };
    // A Service without a selector routes to whatever endpoints someone created by hand, which is
    // how a locally run operator is reached, and no pod of the cluster stands behind it.
    let Some(selector) = object
        .get("spec")
        .and_then(|s| s.get("selector"))
        .and_then(Value::as_mapping)
        .filter(|m| !m.is_empty())
    else {
        return Ok(Some(Vec::new()));
    };
    let selector = selector
        .iter()
        .filter_map(|(k, v)| Some(format!("{}={}", k.as_str()?, v.as_str()?)))
        .collect::<Vec<_>>()
        .join(",");
    containers_selected(
        reactor,
        namespace,
        &selector,
        &format!("Service {namespace}/{service}"),
    )
    .await
    .map(Some)
}

/// The containers of the running pods `selector` selects in `namespace`, each with the versions
/// its log names. `what` names the pods in an error.
async fn containers_selected(
    reactor: &dyn Reactor,
    namespace: &str,
    selector: &str,
    what: &str,
) -> Result<Vec<OperatorContainer>> {
    let pods = reactor
        .list(namespace, "v1", "Pod", Some(selector))
        .await
        .with_context(|| format!("failed to list the pods of {what}"))?;

    let mut containers = Vec::new();
    for pod in &pods {
        let running = pod
            .get("status")
            .and_then(|s| s.get("phase"))
            .and_then(Value::as_str)
            == Some("Running");
        if !running {
            continue;
        }
        let pod_name = pod
            .get("metadata")
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let statuses = pod
            .get("status")
            .and_then(|s| s.get("containerStatuses"))
            .and_then(Value::as_sequence)
            .map_or_default(Vec::as_slice);
        for status in statuses {
            let field = |name: &str| status.get(name).and_then(Value::as_str).unwrap_or_default();
            let container = field("name");
            let image_id = Some(field("imageID")).filter(|id| !id.is_empty());
            let log = reactor
                .log_head(namespace, pod_name, container, LOG_HEAD_BYTES)
                .await
                .ok()
                .map(|log| String::from_utf8_lossy(&log).into_owned());
            let version = log.as_deref().and_then(version_from_log);
            let package_version = log
                .as_deref()
                .and_then(|log| field_from_log(log, "pkg_version="));
            containers.push(OperatorContainer {
                namespace: namespace.to_string(),
                pod: pod_name.to_string(),
                container: container.to_string(),
                image: spec_image(pod, container).unwrap_or_else(|| field("image").to_string()),
                image_id: image_id.map(str::to_string),
                version,
                package_version,
            });
        }
    }
    Ok(containers)
}

/// The image the pod spec gives `container`, which is what an operator was deployed with. The
/// status reports whichever tag the node holds for it.
fn spec_image(pod: &Value, container: &str) -> Option<String> {
    pod.get("spec")?
        .get("containers")?
        .as_sequence()?
        .iter()
        .find(|c| c.get("name").and_then(Value::as_str) == Some(container))?
        .get("image")?
        .as_str()
        .map(str::to_string)
}

/// The versions the running containers of `operator` (as stackablectl names it) run, and where
/// they were read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningVersions<'a> {
    pub versions: BTreeSet<&'a str>,
    /// Every version is the tag of an `<operator>-operator` image, because no container's log
    /// still names its `pkg_version`.
    pub from_image: bool,
}

/// For each container, the `pkg_version` its log names, or, when its log names none, the tag of
/// its image if that is an `<operator>-operator` image. The kubelet rotates a long-running
/// operator's log and the startup line goes with it, while the image stays. The log comes first
/// because it names the build that runs: a build Tilt deployed over a release logs another
/// version than the release. A container is read on its own, so in a rolling update an old pod
/// whose log rotated still counts with its image tag beside a new pod that logs.
pub fn running_versions<'a>(
    operator: &str,
    containers: &'a [OperatorContainer],
) -> RunningVersions<'a> {
    let repository = format!("{operator}-operator");
    let mut versions = BTreeSet::new();
    let mut logged = false;
    for container in containers {
        if let Some(version) = container.package_version.as_deref() {
            versions.insert(version);
            logged = true;
        } else if let Some(tag) = image_tag(&container.image, &repository) {
            versions.insert(tag);
        }
    }
    RunningVersions {
        from_image: !logged && !versions.is_empty(),
        versions,
    }
}

/// The tag of `image` when its repository's last path segment is `repository`. A digest after the
/// tag is ignored, and an image pinned by digest alone has no tag.
fn image_tag<'a>(image: &'a str, repository: &str) -> Option<&'a str> {
    let image = image.split_once('@').map_or(image, |(name, _)| name);
    let (name, tag) = image.rsplit_once(':')?;
    // A registry port (`host:5000/repo`) is no tag.
    if tag.contains('/') {
        return None;
    }
    (name.rsplit('/').next() == Some(repository)).then_some(tag)
}

/// What keeps the operators from running the versions `expected` names, one line per operator, or
/// nothing once each has a running pod and every version [`running_versions`] reads is the
/// expected one. `expected` maps an operator as stackablectl names it to its version, and an
/// operator is found by the Service its Helm chart names `<operator>-operator`.
pub fn not_at(found: &RunOperators, expected: &BTreeMap<String, String>) -> Vec<String> {
    let mut lines = Vec::new();
    for (name, version) in expected {
        let service = format!("{name}-operator");
        let Some(operator) = found.operators.iter().find(|operator| {
            !operator.service_gone && operator.service.rsplit('/').next() == Some(service.as_str())
        }) else {
            lines.push(format!(
                "{service}: serves no CRD yet, waiting for {version}"
            ));
            continue;
        };
        let running = running_versions(name, &operator.containers);
        if running.versions.is_empty() {
            lines.push(format!(
                "{service}: no running pod has logged its version or runs a tagged {service} \
                 image, waiting for {version}"
            ));
        } else if running.versions.len() > 1 || !running.versions.contains(version.as_str()) {
            let source = if running.from_image { "image tag " } else { "" };
            lines.push(format!(
                "{service}: {source}{}, waiting for {version}",
                running
                    .versions
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(" and ")
            ));
        }
    }
    lines
}
