//! `jig.yaml`'s `operators:`: the SDP operators a suite needs, installed with stackablectl before
//! the first case and left installed afterwards.
//!
//! An operator stackablectl reports at the wanted version is left alone, and one at another version
//! refuses the run rather than being replaced, since another run or a person may be using it.

use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};

use crate::{
    reactor::{Reactor, Stdin, shell_quote},
    release::OPERATOR_NAMESPACE,
};

/// The operators `listed` in `jig.yaml`, with `overrides` (`--operator name=version`) applied and
/// `skipped` (`--skip-operator name`) left out. Either naming an operator `listed` does not have is
/// an error, as is the same operator given twice.
pub fn wanted(
    listed: &BTreeMap<String, String>,
    overrides: &[(String, String)],
    skipped: &[String],
) -> Result<BTreeMap<String, String>> {
    let known = || {
        if listed.is_empty() {
            "none".to_string()
        } else {
            listed.keys().cloned().collect::<Vec<_>>().join(", ")
        }
    };
    let mut wanted = listed.clone();
    let mut overridden = Vec::new();
    for (name, version) in overrides {
        if !listed.contains_key(name) {
            anyhow::bail!(
                "--operator {name}={version} names an operator jig.yaml's 'operators:' does not \
                 list. It lists {}",
                known()
            );
        }
        if overridden.contains(name) {
            anyhow::bail!("--operator gives {name} twice");
        }
        overridden.push(name.clone());
        wanted.insert(name.clone(), version.clone());
    }
    for name in skipped {
        if !listed.contains_key(name) {
            anyhow::bail!(
                "--skip-operator {name} names an operator jig.yaml's 'operators:' does not list. \
                 It lists {}",
                known()
            );
        }
        if overridden.contains(name) {
            anyhow::bail!("{name} is given to both --operator and --skip-operator");
        }
        wanted.remove(name);
    }
    Ok(wanted)
}

/// [`wanted`], with each operator `listed` at the version the SDP `release` names rather than the
/// one `jig.yaml` gives, as `stackablectl release describe` reports it. `--operator` still replaces
/// a version. Fails when stackablectl fails, or prints what [`crate::release::versions`] cannot
/// read. The inner error is the refusal when the release has no operator of that name, unless the
/// flags override or skip it.
pub async fn wanted_at_release(
    reactor: &dyn Reactor,
    release: &str,
    listed: &BTreeMap<String, String>,
    overrides: &[(String, String)],
    skipped: &[String],
    cwd: &Path,
    deadline: Instant,
) -> Result<std::result::Result<BTreeMap<String, String>, String>> {
    let from_release: Vec<String> = wanted(listed, overrides, skipped)?
        .into_keys()
        .filter(|name| !overrides.iter().any(|(overridden, _)| overridden == name))
        .collect();
    let command = crate::release::describe_command(release, None);
    let described = run(reactor, &command, cwd, deadline).await?;
    let versions = match crate::release::versions(&command, &described, release, &from_release)? {
        Ok(versions) => versions,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let mut at_release = listed.clone();
    at_release.extend(versions);
    Ok(Ok(wanted(&at_release, overrides, skipped)?))
}

/// Asks stackablectl for the operators Helm has in [`OPERATOR_NAMESPACE`].
pub fn installed_command() -> String {
    crate::release::stackablectl(
        &[
            "operator".to_string(),
            "installed".to_string(),
            "-o".to_string(),
            "json".to_string(),
        ],
        None,
    )
}

/// The operators and versions in the output of [`installed_command`], named as stackablectl takes
/// them: `zookeeper`, not the Helm release `zookeeper-operator`.
///
/// A release Helm marks `failed` is left out: its version names a chart that did not install, so
/// counting it would wait for an operator that is not coming, and lose the install's own error.
pub fn parse_installed(output: &str) -> Result<BTreeMap<String, String>> {
    let command = installed_command();
    let releases = crate::release::json_object_printed_by(&command, output)?;
    let mut versions = BTreeMap::new();
    for (release, details) in &releases {
        if details.get("status").and_then(serde_json::Value::as_str) == Some("failed") {
            continue;
        }
        let version = details
            .get("version")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                crate::release::changed_format(
                    &command,
                    output,
                    &format!("stackablectl listed {release} without a version"),
                )
            })?;
        let name = release.strip_suffix("-operator").unwrap_or(release);
        versions.insert(name.to_string(), version.to_string());
    }
    Ok(versions)
}

pub fn install_command(operators: &BTreeMap<String, String>) -> String {
    let mut args = vec!["operator".to_string(), "install".to_string()];
    args.extend(
        operators
            .iter()
            .map(|(name, version)| shell_quote(&format!("{name}={version}"))),
    );
    crate::release::stackablectl(&args, None)
}

/// An operator the suite wants that is there already in a way jig will not change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mismatch {
    /// stackablectl reports it at another version.
    Version {
        operator: String,
        installed: String,
        wanted: String,
    },
    /// stackablectl does not report it, and a Service of that name outside
    /// [`OPERATOR_NAMESPACE`] serves its CRDs, such as one a local build deployed. A Service that
    /// is gone, as the CRDs a removed operator left behind still name it, does not count.
    Elsewhere { operator: String, service: String },
    /// stackablectl reports it at the wanted version, and every running pod of its Helm release
    /// that logs a version logs another one, such as a build Tilt deployed over the release.
    /// Nothing jig does changes that, so waiting would only time out.
    Build {
        operator: String,
        wanted: String,
        running: String,
    },
}

impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Version {
                operator,
                installed,
                wanted,
            } => write!(
                f,
                "{operator}-operator {installed} is installed and this run wants {wanted}"
            ),
            Self::Elsewhere { operator, service } => write!(
                f,
                "{operator}-operator is not installed by stackablectl, but {service} serves its CRDs"
            ),
            Self::Build {
                operator,
                wanted,
                running,
            } => write!(
                f,
                "{operator}-operator {wanted} is installed, but its pods run {running}"
            ),
        }
    }
}

/// What to do about `mismatches`, once for all of them.
pub fn mismatch_advice(mismatches: &[Mismatch]) -> String {
    let mut installed = Vec::new();
    let mut skips = Vec::new();
    for mismatch in mismatches {
        match mismatch {
            Mismatch::Version {
                operator,
                installed: version,
                ..
            } => {
                installed.push(format!("--operator {operator}={version}"));
                skips.push(format!("--skip-operator {operator}"));
            }
            Mismatch::Elsewhere { operator, .. } | Mismatch::Build { operator, .. } => {
                skips.push(format!("--skip-operator {operator}"));
            }
        }
    }
    let skip = format!(
        "test against what the cluster runs with {}, or --skip-release",
        skips.join(" ")
    );
    if installed.is_empty() {
        format!("To go on, {skip}.")
    } else {
        let (them, versions) = if installed.len() == 1 {
            ("it", "version")
        } else {
            ("them", "versions")
        };
        format!(
            "To go on, uninstall {them}, run with the installed {versions} ({}), or {skip}.",
            installed.join(" ")
        )
    }
}

/// Why the run cannot start, or `None` when it can: it installs `wanted`, and `path`, the `PATH`
/// the commands run with, has no stackablectl.
pub fn stackablectl_refusal(
    wanted: &BTreeMap<String, String>,
    path: Option<&std::ffi::OsStr>,
) -> Option<String> {
    if wanted.is_empty() || path.is_some_and(crate::release::stackablectl_on) {
        return None;
    }
    Some(
        "jig.yaml's 'operators:' installs SDP operators with stackablectl, and stackablectl is not \
         an executable file on PATH; --skip-release tests against the operators the cluster runs"
            .to_string(),
    )
}

/// What [`ensure`] found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing was installed, because of these.
    Refused(Vec<Mismatch>),
    /// Every wanted operator runs its version. `installed` are those this call installed, the rest
    /// were there already.
    Ready {
        installed: BTreeMap<String, String>,
        present: BTreeMap<String, String>,
    },
}

/// Installs those of `wanted` that stackablectl does not report, and waits until every one of
/// `wanted` runs its version, as [`crate::operators::not_at`] judges it. `on_install` receives the
/// operators before the install command runs. Fails when stackablectl fails, or when an operator
/// is not at its version by `deadline`, naming what each one runs.
pub async fn ensure(
    reactor: &dyn Reactor,
    wanted: &BTreeMap<String, String>,
    cwd: &Path,
    deadline: Instant,
    interval: Duration,
    on_install: &(dyn Fn(&BTreeMap<String, String>) + Sync),
) -> Result<Outcome> {
    let installed = parse_installed(&run(reactor, &installed_command(), cwd, deadline).await?)?;

    let mut missing = BTreeMap::new();
    let mut present = BTreeMap::new();
    let mut mismatches = Vec::new();
    for (operator, version) in wanted {
        match installed.get(operator) {
            Some(at) if at == version => {
                present.insert(operator.clone(), version.clone());
            }
            Some(at) => mismatches.push(Mismatch::Version {
                operator: operator.clone(),
                installed: at.clone(),
                wanted: version.clone(),
            }),
            None => {
                missing.insert(operator.clone(), version.clone());
            }
        }
    }
    if !missing.is_empty() {
        let found = crate::operators::find_stackable(reactor).await?;
        for operator in missing.keys() {
            let service = format!("{operator}-operator");
            if let Some(elsewhere) = found.operators.iter().find(|found| {
                !found.service_gone
                    && found
                        .service
                        .split_once('/')
                        .is_some_and(|(namespace, name)| {
                            name == service && namespace != OPERATOR_NAMESPACE
                        })
            }) {
                mismatches.push(Mismatch::Elsewhere {
                    operator: operator.clone(),
                    service: elsewhere.service.clone(),
                });
            }
        }
    }
    if !present.is_empty() {
        let found =
            crate::operators::find_released(reactor, OPERATOR_NAMESPACE, present.keys()).await?;
        for ((operator, wanted), found) in present.iter().zip(&found.operators) {
            let running = crate::operators::running_versions(operator, &found.containers);
            if !running.versions.is_empty() && !running.versions.contains(wanted.as_str()) {
                mismatches.push(Mismatch::Build {
                    operator: operator.clone(),
                    wanted: wanted.clone(),
                    running: running
                        .versions
                        .into_iter()
                        .collect::<Vec<_>>()
                        .join(" and "),
                });
            }
        }
    }
    if !mismatches.is_empty() {
        return Ok(Outcome::Refused(mismatches));
    }

    if !missing.is_empty() {
        on_install(&missing);
        if let Err(error) = run(reactor, &install_command(&missing), cwd, deadline).await {
            let names: Vec<&str> = missing.keys().map(String::as_str).collect();
            let error = error.context(format!(
                "installing {} failed. If something else deployed one of them, such as Tilt, \
                 --skip-operator <name> tests against that one",
                names.join(", ")
            ));
            // Another run that started at the same moment installs the same operators, and Helm
            // fails the second install of a release. That is fine once all of them are there.
            let listed = run(reactor, &installed_command(), cwd, deadline)
                .await
                .and_then(|output| parse_installed(&output));
            let now = match listed {
                Ok(now) => now,
                Err(listing) => anyhow::bail!(
                    "{error:#}; listing the installed operators after it failed too: {listing:#}"
                ),
            };
            if !wanted
                .iter()
                .all(|(operator, version)| now.get(operator) == Some(version))
            {
                return Err(error);
            }
        }
    }
    crate::poll::poll_until(deadline, interval, || async {
        let found = crate::operators::find_installed(reactor, wanted.keys()).await?;
        let behind = crate::operators::not_at(&found, wanted);
        if behind.is_empty() {
            return Ok(());
        }
        anyhow::bail!("{}", behind.join("; "))
    })
    .await
    .context("the suite's operators did not start")?;
    Ok(Outcome::Ready {
        installed: missing,
        present,
    })
}

async fn run(
    reactor: &dyn Reactor,
    command: &str,
    cwd: &Path,
    deadline: Instant,
) -> Result<String> {
    let output = reactor
        .run_command(command, cwd, Stdin::Closed, Some(deadline))
        .await
        .with_context(|| format!("failed to run {command}"))?;
    if output.exit_code != 0 {
        anyhow::bail!(
            "{command} exited {}: {}",
            output.exit_code,
            output.stderr.trim()
        );
    }
    Ok(output.stdout)
}

/// The value of [`crate::exclusive::VERSIONS_KEY`]: `name=version`, comma-separated.
pub fn format_versions(versions: &BTreeMap<String, String>) -> String {
    versions
        .iter()
        .map(|(name, version)| format!("{name}={version}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// The inverse of [`format_versions`]. An entry without `=` is left out.
pub fn parse_versions(value: &str) -> BTreeMap<String, String> {
    value
        .split(',')
        .filter_map(|entry| entry.split_once('='))
        .map(|(name, version)| (name.to_string(), version.to_string()))
        .collect()
}

/// Why `jig.yaml`'s `operators:` cannot be used with `cases`, or `None` when it can. A case-level
/// `operators:` starts from a cluster without Stackable CRDs, which the suite's install never leaves.
/// A case whose scenario does not load is left to the error that reports it.
pub fn case_refusal(
    config: &crate::config::Config,
    cases: &[crate::config::TestCase],
) -> Option<String> {
    if config.operators.is_empty() {
        return None;
    }
    let installing: Vec<&str> = cases
        .iter()
        .filter(|case| {
            crate::config::Scenario::from_file(&case.scenario_file)
                .is_ok_and(|scenario| scenario.installs_operators())
        })
        .map(|case| case.name.as_str())
        .collect();
    if installing.is_empty() {
        return None;
    }
    Some(format!(
        "jig.yaml's 'operators:' installs SDP operators before the first case, and a case-level \
         'operators:' needs a cluster without Stackable CRDs. Move {} {} to a suite whose jig.yaml \
         has no 'operators:'",
        if installing.len() == 1 {
            "case"
        } else {
            "cases"
        },
        installing.join(", "),
    ))
}
