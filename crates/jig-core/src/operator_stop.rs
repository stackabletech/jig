//! `operator: {stop: X}` and `operator: {start: X}`: an SDP operator stopped for part of a case.
//!
//! An operator is named by the Service its conversion webhook names, the name the startup block
//! prints, and resolved through the CRDs to exactly one Deployment: Service, then the pods its
//! selector picks, then their ReplicaSet, then its Deployment. Nothing else can be stopped, so a
//! typo cannot scale down an unrelated Deployment.
//!
//! A stop is one merge patch that sets `spec.replicas: 0`, labels the Deployment with
//! [`STOPPED_BY_KEY`] and records the replica count in [`REPLICAS_KEY`]. The marker and the count
//! are on the object rather than only in jig's memory, so `jig cleanup` can start an operator that a
//! killed jig left stopped, and there is no moment in which the operator is stopped and the count
//! is lost.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use yaml_serde::Value;

use crate::reactor::Reactor;

/// The label a stopped operator's Deployment carries, with the run id as its value. A label rather
/// than an annotation, so `jig cleanup` finds it with a selector.
pub const STOPPED_BY_KEY: &str = "jig.stackable.tech/stopped-by";

/// The annotation that holds the replica count a stopped Deployment had.
pub const REPLICAS_KEY: &str = "jig.stackable.tech/replicas";

const DEPLOYMENT_API_VERSION: &str = "apps/v1";
const DEPLOYMENT: &str = "Deployment";

/// A Deployment jig stopped, as found on the cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoppedDeployment {
    pub namespace: String,
    pub name: String,
    /// What [`REPLICAS_KEY`] says. `None` when the annotation is missing or not a number, which
    /// leaves nothing to restore to.
    pub replicas: Option<i64>,
    /// The run that stopped it.
    pub run_id: String,
}

/// What a start found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub replicas: i64,
    /// Set when `spec.replicas` was no longer 0, because something else scaled the Deployment while
    /// it was stopped. Its count is left as it is, and only jig's markers are removed.
    pub changed: Option<i64>,
}

/// The Deployment behind `operator`, as `(namespace, name)`.
///
/// Found through the conversion webhook of a `*.stackable.tech` CRD that names a Service called
/// `operator`, or, for an operator serving no webhook, as the one Deployment in
/// [`crate::release::OPERATOR_NAMESPACE`] of the Helm release called `operator`. Refuses a name
/// neither leads to, a Service with no pod behind it, and pods that are not all owned through a
/// ReplicaSet by one Deployment.
pub async fn resolve(reactor: &dyn Reactor, operator: &str) -> Result<(String, String)> {
    let crds = crate::release::stackable_crds(reactor).await?;
    let services: std::collections::BTreeSet<(String, String)> = crds
        .iter()
        .filter_map(crate::operators::conversion_service)
        .collect();
    let Some((namespace, service)) = services.iter().find(|(_, name)| name == operator) else {
        let namespace = crate::release::OPERATOR_NAMESPACE;
        let released = reactor
            .list(
                namespace,
                DEPLOYMENT_API_VERSION,
                DEPLOYMENT,
                Some(&format!("app.kubernetes.io/instance={operator}")),
            )
            .await
            .with_context(|| format!("failed to list the Deployments in {namespace}"))?;
        let names: Vec<String> = released.iter().filter_map(name_of).collect();
        match names.as_slice() {
            [deployment] => return Ok((namespace.to_string(), deployment.clone())),
            [] => {}
            _ => bail!(
                "the Helm release {operator} in {namespace} has more than one Deployment ({}), so \
                 jig cannot tell which one to stop",
                names.join(", ")
            ),
        }
        let known: Vec<&str> = services.iter().map(|(_, name)| name.as_str()).collect();
        bail!(
            "no conversion webhook of a *.stackable.tech CRD names a Service called {operator}, \
             and no Deployment in {namespace} belongs to a Helm release of that name, so jig \
             cannot tell which Deployment it is. Operators it can stop: {}",
            if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            }
        );
    };

    let object = reactor
        .get(namespace, "v1", "Service", service)
        .await
        .with_context(|| format!("failed to read Service {namespace}/{service}"))?;
    let Some(selector) = object
        .get("spec")
        .and_then(|s| s.get("selector"))
        .and_then(selector_string)
    else {
        bail!(
            "{operator} is not running in the cluster: Service {namespace}/{service} has no \
             selector, as for an operator run from a local build"
        );
    };
    let pods = reactor
        .list(namespace, "v1", "Pod", Some(&selector))
        .await
        .with_context(|| format!("failed to list the pods of Service {namespace}/{service}"))?;
    if pods.is_empty() {
        bail!("{operator} has no pod behind Service {namespace}/{service}, so it is not running");
    }

    let mut deployments = std::collections::BTreeSet::new();
    for pod in &pods {
        let pod_name = name_of(pod).unwrap_or_default();
        let Some(replica_set) = owner(pod, "ReplicaSet") else {
            bail!(
                "pod {namespace}/{pod_name} behind Service {service} is not owned by a ReplicaSet, \
                 so {operator} does not run as a Deployment jig can stop"
            );
        };
        let replica_set_object = reactor
            .get(
                namespace,
                DEPLOYMENT_API_VERSION,
                "ReplicaSet",
                &replica_set,
            )
            .await
            .with_context(|| format!("failed to read ReplicaSet {namespace}/{replica_set}"))?;
        let Some(deployment) = owner(&replica_set_object, DEPLOYMENT) else {
            bail!(
                "ReplicaSet {namespace}/{replica_set} of {operator} is not owned by a Deployment, \
                 so jig cannot stop it"
            );
        };
        deployments.insert(deployment);
    }
    if deployments.len() > 1 {
        bail!(
            "the pods behind Service {namespace}/{service} belong to more than one Deployment ({}), \
             so jig cannot tell which one is {operator}",
            deployments.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    let deployment = deployments
        .into_iter()
        .next()
        .expect("a pod was found, so it has a Deployment");
    Ok((namespace.clone(), deployment))
}

/// Scales the Deployment to 0 in one merge patch that also records its replica count and marks it
/// as stopped by `run_id`. Returns the count it had.
///
/// The patch carries the `resourceVersion` it was read at, so a change in between makes it fail
/// rather than record a count that is no longer true.
pub async fn stop(
    reactor: &dyn Reactor,
    namespace: &str,
    deployment: &str,
    run_id: &str,
) -> Result<i64> {
    let object = reactor
        .get(namespace, DEPLOYMENT_API_VERSION, DEPLOYMENT, deployment)
        .await
        .with_context(|| format!("failed to read Deployment {namespace}/{deployment}"))?;
    if let Some(other) = label(&object, STOPPED_BY_KEY) {
        bail!(
            "Deployment {namespace}/{deployment} is already stopped by run {other}. `jig cleanup \
             --run {other}` starts it again"
        );
    }
    let replicas = spec_replicas(&object);
    if replicas == 0 {
        bail!(
            "Deployment {namespace}/{deployment} is scaled to 0 already, so there is nothing to \
             stop and no count to restore"
        );
    }
    let resource_version = object
        .get("metadata")
        .and_then(|m| m.get("resourceVersion"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let patch = deployment_patch(
        deployment,
        metadata_entries(&[
            ("labels", STOPPED_BY_KEY, Value::from(run_id)),
            (
                "annotations",
                REPLICAS_KEY,
                Value::from(replicas.to_string()),
            ),
        ]),
        Some(resource_version),
        Some(0),
    );
    reactor
        .patch(namespace, &patch)
        .await
        .with_context(|| format!("failed to scale Deployment {namespace}/{deployment} to 0"))?;
    Ok(replicas)
}

/// Waits until no pod the Deployment's selector picks is left, terminating ones included: a
/// terminating operator still reconciles until its process exits. `on_retry` sees what it is
/// still waiting for.
pub async fn wait_until_gone(
    reactor: &dyn Reactor,
    namespace: &str,
    deployment: &str,
    deadline: Instant,
    interval: Duration,
    on_retry: impl FnMut(&anyhow::Error),
) -> Result<()> {
    let object = reactor
        .get(namespace, DEPLOYMENT_API_VERSION, DEPLOYMENT, deployment)
        .await
        .with_context(|| format!("failed to read Deployment {namespace}/{deployment}"))?;
    let Some(selector) = object
        .get("spec")
        .and_then(|s| s.get("selector"))
        .and_then(|s| s.get("matchLabels"))
        .and_then(selector_string)
    else {
        bail!("Deployment {namespace}/{deployment} has no spec.selector.matchLabels");
    };
    crate::poll::poll_until_reporting(
        deadline,
        interval,
        || async {
            let pods = reactor
                .list(namespace, "v1", "Pod", Some(&selector))
                .await
                .with_context(|| format!("failed to list the pods of {namespace}/{deployment}"))?;
            let names: Vec<String> = pods.iter().filter_map(name_of).collect();
            if names.is_empty() {
                Ok(())
            } else {
                bail!(
                    "Deployment {namespace}/{deployment} is at 0 replicas and {} still there",
                    if names.len() == 1 {
                        format!("pod {} is", names[0])
                    } else {
                        format!("pods {} are", names.join(", "))
                    }
                )
            }
        },
        on_retry,
    )
    .await
}

/// Restores the replica count a stop recorded and removes jig's markers. `Ok(None)` when the
/// Deployment carries no stop marker of `run_id`, so there is nothing of this run's to undo.
pub async fn start(
    reactor: &dyn Reactor,
    namespace: &str,
    deployment: &str,
    run_id: &str,
) -> Result<Option<Started>> {
    let object = reactor
        .get(namespace, DEPLOYMENT_API_VERSION, DEPLOYMENT, deployment)
        .await
        .with_context(|| format!("failed to read Deployment {namespace}/{deployment}"))?;
    if label(&object, STOPPED_BY_KEY).as_deref() != Some(run_id) {
        return Ok(None);
    }
    let stopped = stopped_deployment(&object, namespace);
    restore(reactor, &stopped).await.map(Some)
}

/// Restores one Deployment a stop left marked: its recorded count, unless something else changed
/// `spec.replicas` since, and without jig's markers.
pub async fn restore(reactor: &dyn Reactor, stopped: &StoppedDeployment) -> Result<Started> {
    let StoppedDeployment {
        namespace, name, ..
    } = stopped;
    let Some(replicas) = stopped.replicas else {
        bail!(
            "Deployment {namespace}/{name} is marked as stopped by run {} without a readable \
             {REPLICAS_KEY} annotation, so jig does not know how many replicas to restore. Scale \
             it by hand and remove the {STOPPED_BY_KEY} label",
            stopped.run_id
        );
    };
    let object = reactor
        .get(namespace, DEPLOYMENT_API_VERSION, DEPLOYMENT, name)
        .await
        .with_context(|| format!("failed to read Deployment {namespace}/{name}"))?;
    let current = spec_replicas(&object);
    let markers = metadata_entries(&[
        ("labels", STOPPED_BY_KEY, Value::Null),
        ("annotations", REPLICAS_KEY, Value::Null),
    ]);
    let (patch, changed) = if current == 0 {
        (deployment_patch(name, markers, None, Some(replicas)), None)
    } else {
        (deployment_patch(name, markers, None, None), Some(current))
    };
    reactor
        .patch(namespace, &patch)
        .await
        .with_context(|| format!("failed to scale Deployment {namespace}/{name} back up"))?;
    Ok(Started { replicas, changed })
}

/// Waits until the Deployment has seen its latest spec and has `replicas` available pods.
/// `on_retry` sees what it is still waiting for.
pub async fn wait_until_available(
    reactor: &dyn Reactor,
    namespace: &str,
    deployment: &str,
    replicas: i64,
    deadline: Instant,
    interval: Duration,
    on_retry: impl FnMut(&anyhow::Error),
) -> Result<()> {
    crate::poll::poll_until_reporting(
        deadline,
        interval,
        || async {
            let object = reactor
                .get(namespace, DEPLOYMENT_API_VERSION, DEPLOYMENT, deployment)
                .await
                .with_context(|| format!("failed to read Deployment {namespace}/{deployment}"))?;
            let int = |parent: &str, field: &str| {
                object
                    .get(parent)
                    .and_then(|p| p.get(field))
                    .and_then(Value::as_i64)
                    .unwrap_or_default()
            };
            let generation = int("metadata", "generation");
            let observed = int("status", "observedGeneration");
            let available = int("status", "availableReplicas");
            let updated = int("status", "updatedReplicas");
            if observed >= generation && available >= replicas && updated >= replicas {
                Ok(())
            } else {
                bail!(
                    "Deployment {namespace}/{deployment} has {available} of {replicas} replicas \
                 available"
                )
            }
        },
        on_retry,
    )
    .await
}

/// Every Deployment labelled with [`STOPPED_BY_KEY`] that `selector` picks, in every namespace.
pub async fn find_stopped(reactor: &dyn Reactor, selector: &str) -> Result<Vec<StoppedDeployment>> {
    let deployments = reactor
        .list("", DEPLOYMENT_API_VERSION, DEPLOYMENT, Some(selector))
        .await
        .context("failed to list the Deployments jig stopped")?;
    Ok(deployments
        .iter()
        .filter(|object| label(object, STOPPED_BY_KEY).is_some())
        .map(|object| {
            let namespace = object
                .get("metadata")
                .and_then(|m| m.get("namespace"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            stopped_deployment(object, namespace)
        })
        .collect())
}

/// Restores every Deployment `run_id` left stopped, one patch each and without waiting for it to
/// be available, for an exit that cannot wait for a rollout. Fails only when the Deployments cannot
/// be listed. Each restore's own result is returned beside its Deployment.
pub async fn restore_run(
    reactor: &dyn Reactor,
    run_id: &str,
) -> Result<Vec<(StoppedDeployment, Result<Started>)>> {
    let mut restored = Vec::new();
    for stopped in find_stopped(reactor, &run_selector(run_id)).await? {
        let result = restore(reactor, &stopped).await;
        restored.push((stopped, result));
    }
    Ok(restored)
}

/// The selector [`find_stopped`] takes for one run's stops.
pub fn run_selector(run_id: &str) -> String {
    format!("{STOPPED_BY_KEY}={run_id}")
}

fn stopped_deployment(object: &Value, namespace: &str) -> StoppedDeployment {
    StoppedDeployment {
        namespace: namespace.to_string(),
        name: name_of(object).unwrap_or_default(),
        replicas: object
            .get("metadata")
            .and_then(|m| m.get("annotations"))
            .and_then(|a| a.get(REPLICAS_KEY))
            .and_then(Value::as_str)
            .and_then(|count| count.parse().ok()),
        run_id: label(object, STOPPED_BY_KEY).unwrap_or_default(),
    }
}

/// `{metadata: {labels: {..}, annotations: {..}}}` from `(section, key, value)`, where a null value
/// removes the key in a merge patch.
fn metadata_entries(entries: &[(&str, &str, Value)]) -> Value {
    let mut metadata = yaml_serde::Mapping::new();
    for (section, key, value) in entries {
        let section = metadata
            .entry(Value::from(*section))
            .or_insert_with(|| Value::Mapping(yaml_serde::Mapping::new()));
        if let Some(section) = section.as_mapping_mut() {
            section.insert(Value::from(*key), value.clone());
        }
    }
    Value::Mapping(metadata)
}

fn deployment_patch(
    name: &str,
    mut metadata: Value,
    resource_version: Option<&str>,
    replicas: Option<i64>,
) -> Value {
    if let Some(mapping) = metadata.as_mapping_mut() {
        mapping.insert(Value::from("name"), Value::from(name));
        if let Some(version) = resource_version.filter(|v| !v.is_empty()) {
            mapping.insert(Value::from("resourceVersion"), Value::from(version));
        }
    }
    let mut patch = yaml_serde::Mapping::new();
    patch.insert(
        Value::from("apiVersion"),
        Value::from(DEPLOYMENT_API_VERSION),
    );
    patch.insert(Value::from("kind"), Value::from(DEPLOYMENT));
    patch.insert(Value::from("metadata"), metadata);
    if let Some(replicas) = replicas {
        let mut spec = yaml_serde::Mapping::new();
        spec.insert(Value::from("replicas"), Value::from(replicas));
        patch.insert(Value::from("spec"), Value::Mapping(spec));
    }
    Value::Mapping(patch)
}

/// `spec.replicas`, which the API server defaults to 1.
fn spec_replicas(object: &Value) -> i64 {
    object
        .get("spec")
        .and_then(|s| s.get("replicas"))
        .and_then(Value::as_i64)
        .unwrap_or(1)
}

fn label(object: &Value, key: &str) -> Option<String> {
    object
        .get("metadata")?
        .get("labels")?
        .get(key)?
        .as_str()
        .map(str::to_string)
}

fn name_of(object: &Value) -> Option<String> {
    Some(object.get("metadata")?.get("name")?.as_str()?.to_string())
}

/// The name of the controlling owner of `kind`.
fn owner(object: &Value, kind: &str) -> Option<String> {
    object
        .get("metadata")?
        .get("ownerReferences")?
        .as_sequence()?
        .iter()
        .find(|owner| {
            owner.get("kind").and_then(Value::as_str) == Some(kind)
                && owner.get("controller").and_then(Value::as_bool) != Some(false)
        })?
        .get("name")?
        .as_str()
        .map(str::to_string)
}

/// `k=v,k=v` from a mapping of strings, or `None` for an empty one.
fn selector_string(mapping: &Value) -> Option<String> {
    let mapping = mapping.as_mapping().filter(|m| !m.is_empty())?;
    Some(
        mapping
            .iter()
            .filter_map(|(k, v)| Some(format!("{}={}", k.as_str()?, v.as_str()?)))
            .collect::<Vec<_>>()
            .join(","),
    )
}
