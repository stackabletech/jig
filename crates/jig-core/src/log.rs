//! The `log:` form of `run:` and `check:`: lines a container's log has to have, or must not have.
//!
//! Reading the log is the executor's, through the reactor. What is here is pure: the step's
//! syntax, which pods it selects, and the verdict on one container's log.
use std::{collections::BTreeMap, fmt::Write as _};

use yaml_serde::Value;

use crate::{
    assertion::{REGEX_KEY, compile_pattern},
    config::Refusal,
};

/// The most jig reads of one container's log per attempt. The kubelet rotates a log at
/// `containerLogMaxSize`, 10 MiB by default, and the API serves only the current file, so this
/// cuts only a log whose node raised that.
pub const LOG_CAP_BYTES: usize = 16 * 1024 * 1024;

/// How the cap is named in messages.
pub const LOG_CAP: &str = "16 MiB";

/// Lines of the log's end a missing `contains:` line is shown with.
const TAIL_SHOWN: usize = 5;

/// Hits per `lacks:` entry and container shown in full, before a count of the rest.
const HITS_SHOWN: usize = 3;

/// An excerpt line longer than this is cut, so a JSON log line does not fill the report.
const EXCERPT_CHARS: usize = 200;

const KEYS: &[&str] = &["log", "container", "contains", "lacks"];

#[derive(Debug, Clone)]
pub struct LogStep {
    pub source: LogSource,
    /// Rendered. Only needed when the pod has more than one container.
    pub container: Option<String>,
    /// Each has to be in every selected container's log.
    pub contains: Vec<Refusal>,
    /// None may be in any selected container's log.
    pub lacks: Vec<Refusal>,
}

/// `log:` as written, before rendering.
#[derive(Debug, Clone)]
pub enum LogSource {
    /// A pod's name, or a workload as `<kind>/<name>`.
    Named(String),
    /// `{labels: {…}}`, every value rendered.
    Labels(BTreeMap<String, String>),
}

/// Which pods a rendered `log:` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Pod(String),
    /// Every pod the workload's `spec.selector` selects.
    Workload {
        api_version: &'static str,
        kind: &'static str,
        name: String,
    },
    Labels(BTreeMap<String, String>),
}

/// A `log:` step's pods and container, rendered.
#[derive(Debug, Clone)]
pub struct ResolvedLog {
    pub selector: Selector,
    pub container: Option<String>,
}

impl ResolvedLog {
    /// `log of pod x (airflow)`.
    pub fn describe(&self) -> String {
        match &self.container {
            Some(container) => format!("log of {} ({container})", self.selector.describe()),
            None => format!("log of {}", self.selector.describe()),
        }
    }
}

/// The workloads `log:` resolves, by every name kubectl takes for them.
const WORKLOADS: &[(&[&str], &str, &str)] = &[
    (&["job", "jobs"], "batch/v1", "Job"),
    (
        &["deployment", "deployments", "deploy"],
        "apps/v1",
        "Deployment",
    ),
    (
        &["statefulset", "statefulsets", "sts"],
        "apps/v1",
        "StatefulSet",
    ),
    (&["daemonset", "daemonsets", "ds"], "apps/v1", "DaemonSet"),
    (
        &["replicaset", "replicasets", "rs"],
        "apps/v1",
        "ReplicaSet",
    ),
];

impl Selector {
    /// A rendered `log:` string: a pod name, or `<kind>/<name>` for a workload.
    pub fn parse(rendered: &str) -> Result<Self, String> {
        let rendered = rendered.trim();
        if rendered.is_empty() {
            return Err("'log' renders to nothing".to_string());
        }
        let Some((kind, name)) = rendered.split_once('/') else {
            return Ok(Self::Pod(rendered.to_string()));
        };
        let workload = WORKLOADS
            .iter()
            .find(|(names, ..)| names.contains(&kind.to_ascii_lowercase().as_str()));
        match (workload, name) {
            (_, "") => Err(format!("'log: {rendered}' names no {kind}")),
            (Some((_, api_version, kind)), name) => Ok(Self::Workload {
                api_version,
                kind,
                name: name.to_string(),
            }),
            (None, _) if kind.eq_ignore_ascii_case("pod") || kind.eq_ignore_ascii_case("pods") => {
                Ok(Self::Pod(name.to_string()))
            }
            (None, _) => Err(format!(
                "'log: {rendered}' names a {kind}, and 'log' takes a pod, job, deployment, \
                 statefulset, daemonset or replicaset"
            )),
        }
    }

    /// For messages: `pod x`, `job/x`, `pods with labels a=b`.
    pub fn describe(&self) -> String {
        match self {
            Self::Pod(name) => format!("pod {name}"),
            Self::Workload { kind, name, .. } => format!("{}/{name}", kind.to_ascii_lowercase()),
            Self::Labels(labels) => format!("pods with labels {}", label_selector(labels)),
        }
    }
}

/// `a=b,c=d`, as the API takes an equality selector.
pub fn label_selector(labels: &BTreeMap<String, String>) -> String {
    labels
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// The labels a workload's `spec.selector` selects its pods by.
///
/// Fails on `matchExpressions`, which an equality selector cannot say: such a workload is read
/// through `log: {labels: …}`.
pub fn workload_labels(
    workload: &Value,
    describe: &str,
) -> Result<BTreeMap<String, String>, String> {
    let selector = workload.get("spec").and_then(|spec| spec.get("selector"));
    if selector
        .and_then(|selector| selector.get("matchExpressions"))
        .and_then(Value::as_sequence)
        .is_some_and(|expressions| !expressions.is_empty())
    {
        return Err(format!(
            "{describe} selects its pods with 'matchExpressions', which 'log' does not read. Name \
             the pods' labels with 'log: {{labels: …}}'"
        ));
    }
    let labels: BTreeMap<String, String> = selector
        .and_then(|selector| selector.get("matchLabels"))
        .and_then(Value::as_mapping)
        .map(|labels| {
            labels
                .iter()
                .filter_map(|(key, value)| {
                    Some((key.as_str()?.to_string(), value.as_str()?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    if labels.is_empty() {
        return Err(format!(
            "{describe} has no 'spec.selector.matchLabels' to find its pods by"
        ));
    }
    Ok(labels)
}

/// The container of `pod` a step reads: `wanted`, which may be an init container, or the pod's
/// only container.
pub fn container_of(pod: &Value, wanted: Option<&str>) -> Result<String, String> {
    let name = pod_name(pod);
    let names = |key: &str| -> Vec<String> {
        pod.get("spec")
            .and_then(|spec| spec.get(key))
            .and_then(Value::as_sequence)
            .map(|containers| {
                containers
                    .iter()
                    .filter_map(|container| container.get("name")?.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let containers = names("containers");
    match wanted {
        Some(wanted)
            if containers
                .iter()
                .chain(&names("initContainers"))
                .any(|c| c == wanted) =>
        {
            Ok(wanted.to_string())
        }
        Some(wanted) => Err(format!(
            "pod {name} has no container {wanted}, only {}",
            containers.join(", ")
        )),
        None => match containers.as_slice() {
            [only] => Ok(only.clone()),
            _ => Err(format!(
                "pod {name} has the containers {}, so 'log' needs 'container:' naming one",
                containers.join(", ")
            )),
        },
    }
}

pub fn pod_name(pod: &Value) -> String {
    text_at(pod, &["metadata", "name"])
}

/// The pod's UID and how often `container` has restarted in it, as its status says.
pub fn container_instance(pod: &Value, container: &str) -> (String, u64) {
    let restarts = ["containerStatuses", "initContainerStatuses"]
        .into_iter()
        .filter_map(|key| pod.get("status")?.get(key)?.as_sequence())
        .flatten()
        .find(|status| status.get("name").and_then(Value::as_str) == Some(container))
        .and_then(|status| status.get("restartCount")?.as_u64())
        .unwrap_or(0);
    (text_at(pod, &["metadata", "uid"]), restarts)
}

fn text_at(value: &Value, path: &[&str]) -> String {
    path.iter()
        .try_fold(value, |value, key| value.get(*key))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

impl LogStep {
    /// Checks everything a template cannot change, so a mistake fails before the run starts.
    pub fn parse(value: &Value, rejected: Option<&Refusal>) -> Result<Self, String> {
        let Some(map) = value.as_mapping() else {
            return Err("'log' takes the pod beside 'contains:' and 'lacks:'".to_string());
        };
        for key in map.keys() {
            if !key.as_str().is_some_and(|key| KEYS.contains(&key)) {
                return Err(format!(
                    "a 'log' step takes {}, not {key:?}",
                    KEYS.join(", ")
                ));
            }
        }
        if rejected.is_some() {
            return Err(
                "'rejected' does not go on a 'log' step, which reads a log rather than sending \
                 something to refuse: a line that must not be there is 'lacks:'"
                    .to_string(),
            );
        }
        let source = match map.get("log") {
            Some(Value::String(name)) if !name.trim().is_empty() => LogSource::Named(name.clone()),
            Some(Value::Mapping(selector)) => LogSource::Labels(parse_labels(selector)?),
            _ => {
                return Err(
                    "'log' takes a pod name, a workload such as 'job/<name>', or \
                     {labels: {<key>: <value>}}"
                        .to_string(),
                );
            }
        };
        let container = match map.get("container") {
            None => None,
            Some(Value::String(container)) => Some(container.clone()),
            Some(_) => return Err("'container' under 'log' takes a name".to_string()),
        };
        let contains = parse_entries(map.get("contains"), "contains")?;
        let lacks = parse_entries(map.get("lacks"), "lacks")?;
        if contains.is_empty() && lacks.is_empty() {
            return Err(
                "a 'log' step needs 'contains:', the lines that have to be in the log, or \
                 'lacks:', the lines that must not be"
                    .to_string(),
            );
        }
        Ok(Self {
            source,
            container,
            contains,
            lacks,
        })
    }

    /// For events and error messages, before templating.
    pub fn describe(&self) -> String {
        let source = match &self.source {
            LogSource::Named(name) => name.clone(),
            LogSource::Labels(labels) => format!("pods with labels {}", label_selector(labels)),
        };
        match &self.container {
            Some(container) => format!("log of {source} ({container})"),
            None => format!("log of {source}"),
        }
    }

    /// The step's row: `log <pod>`.
    pub fn label(&self) -> String {
        match &self.source {
            LogSource::Named(name) => format!("log {name}"),
            LogSource::Labels(labels) => format!("log {}", label_selector(labels)),
        }
    }

    /// The pods and the container the step reads, rendered.
    pub fn resolve(
        &self,
        renderer: &crate::template::TemplateRenderer,
    ) -> anyhow::Result<ResolvedLog> {
        let selector = match &self.source {
            LogSource::Named(name) => {
                Selector::parse(&renderer.render_string(name)?).map_err(anyhow::Error::msg)?
            }
            LogSource::Labels(labels) => {
                let mut filled = BTreeMap::new();
                for (key, value) in labels {
                    filled.insert(key.clone(), renderer.render_string(value)?);
                }
                Selector::Labels(filled)
            }
        };
        let container = match &self.container {
            Some(container) => Some(renderer.render_string(container)?),
            None => None,
        };
        Ok(ResolvedLog {
            selector,
            container,
        })
    }

    /// Every string the step renders, as written. The entries are not rendered, as `rejected:`
    /// is not.
    pub fn templates(&self) -> Vec<String> {
        let mut texts = match &self.source {
            LogSource::Named(name) => vec![name.clone()],
            LogSource::Labels(labels) => labels.values().cloned().collect(),
        };
        texts.extend(self.container.clone());
        texts
    }
}

fn parse_labels(selector: &yaml_serde::Mapping) -> Result<BTreeMap<String, String>, String> {
    let wrong = || {
        "'log' as a mapping takes {labels: {<key>: <value>}}, with at least one label and every \
         value a string"
            .to_string()
    };
    if selector.len() != 1 {
        return Err(wrong());
    }
    let labels = selector
        .get("labels")
        .and_then(Value::as_mapping)
        .filter(|labels| !labels.is_empty())
        .ok_or_else(wrong)?;
    labels
        .iter()
        .map(|(key, value)| match (key.as_str(), value.as_str()) {
            (Some(key), Some(value)) => Ok((key.to_string(), value.to_string())),
            _ => Err(wrong()),
        })
        .collect()
}

/// A `contains:` or `lacks:` list, each entry matched as `rejected:` matches its text.
fn parse_entries(value: Option<&Value>, key: &str) -> Result<Vec<Refusal>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(entries) = value.as_sequence().filter(|entries| !entries.is_empty()) else {
        return Err(format!(
            "'{key}' takes a list of lines, each a text or {{{REGEX_KEY}: '<pattern>'}}, and \
             leaving it out is how to say none"
        ));
    };
    entries
        .iter()
        .map(|entry| parse_entry(entry, key))
        .collect()
}

fn parse_entry(entry: &Value, key: &str) -> Result<Refusal, String> {
    let one_line = |text: &str| {
        if text.contains('\n') {
            Err(format!(
                "a '{key}' entry is matched against one line, so {text:?} with a newline in it \
                 can never match"
            ))
        } else {
            Ok(())
        }
    };
    match entry {
        Value::String(text) if text.trim().is_empty() => Err(format!(
            "a '{key}' entry needs text, and an empty one is in every line"
        )),
        Value::String(text) => {
            one_line(text)?;
            Ok(Refusal::Text(text.clone()))
        }
        Value::Mapping(map) if map.len() == 1 => {
            let Some(pattern) = map.get(REGEX_KEY).and_then(Value::as_str) else {
                return Err(format!(
                    "a '{key}' entry takes a string or {{{REGEX_KEY}: '<pattern>'}}"
                ));
            };
            one_line(pattern)?;
            compile_pattern(pattern)
                .map(|compiled| Refusal::Line {
                    pattern: pattern.to_string(),
                    compiled,
                })
                .map_err(|e| {
                    format!("'{REGEX_KEY}' pattern {pattern:?} under '{key}' does not compile: {e}")
                })
        }
        other => Err(format!(
            "a '{key}' entry takes a string or {{{REGEX_KEY}: '<pattern>'}}, got {other:?}"
        )),
    }
}

/// A container's log as [`judge`] takes it: at most [`LOG_CAP_BYTES`], decoded lossily, escape
/// sequences left in. `true` when the log went on past the cap.
pub fn decode(bytes: &[u8]) -> (String, bool) {
    let cut = bytes.len() > LOG_CAP_BYTES;
    let bytes = &bytes[..bytes.len().min(LOG_CAP_BYTES)];
    (String::from_utf8_lossy(bytes).into_owned(), cut)
}

/// What one container's log says about the step's entries.
#[derive(Debug, Default)]
pub struct Verdict {
    /// `contains:` lines not in the log, or an empty log under `lacks:`, worth another read under
    /// `check:`. Each is the short form, for `not yet:`, and the full one with the log's end.
    pub missing: Vec<(String, String)>,
    /// What fails the step at once: a `lacks:` line in the log, or a log cut at the cap.
    pub broken: Vec<String>,
}

/// Judges the log of `origin`, `<pod>/<container>`, against `step`'s entries.
pub fn judge(step: &LogStep, origin: &str, text: &str, cut: bool) -> Verdict {
    let raw: Vec<&str> = text.lines().collect();
    // Line by line, so an escape sequence the log never ends cannot swallow the lines after it.
    let clean: Vec<String> = raw
        .iter()
        .map(|line| crate::output::sanitize(line))
        .collect();
    let lines: Vec<&str> = clean.iter().map(String::as_str).collect();
    let read = if cut {
        format!("{} lines read, cut at {LOG_CAP}", lines.len())
    } else {
        format!("{} lines read", lines.len())
    };
    let mut verdict = Verdict::default();
    // A container that wrote nothing has not run far enough for its silence to mean anything.
    if !step.lacks.is_empty() && text.trim().is_empty() {
        let short = format!("log of {origin} is empty, so 'lacks:' has nothing to check yet");
        verdict.missing.push((short.clone(), short));
    }
    for entry in &step.lacks {
        let hits: Vec<usize> = (0..lines.len())
            // The raw line too: an escape sequence never ended hides the rest of its line from the
            // clean one.
            .filter(|at| entry.found_in(lines[*at]) || entry.found_in(raw[*at]))
            .collect();
        if let Some(&first) = hits.first() {
            let mut message = format!(
                "log of {origin} has a {}, line {}:",
                claim(entry),
                first + 1
            );
            // Each hit with the line before it, a line shared by two shown once.
            let mut shown: Vec<usize> = hits
                .iter()
                .take(HITS_SHOWN)
                .flat_map(|&at| [at.saturating_sub(1), at])
                .collect();
            shown.dedup();
            let width = (shown.last().copied().unwrap_or(0) + 1).to_string().len();
            for (index, &at) in shown.iter().enumerate() {
                if index > 0 && shown[index - 1] + 1 != at {
                    let _ = write!(message, "\n  {:>width$} |", "…");
                }
                message.push_str(&numbered(&lines, at, width));
            }
            if hits.len() > HITS_SHOWN {
                let _ = write!(message, "\n  and {} more", hits.len() - HITS_SHOWN);
            }
            verdict.broken.push(message);
        } else if cut {
            verdict.broken.push(format!(
                "log of {origin} is longer than the {LOG_CAP} jig reads, so the rest of it cannot \
                 be checked for a {}",
                claim(entry)
            ));
        }
    }
    for entry in &step.contains {
        if lines.iter().any(|line| entry.found_in(line)) {
            continue;
        }
        let short = format!("log of {origin} has no {}", claim(entry));
        if cut {
            verdict.broken.push(format!(
                "{short} in the first {LOG_CAP}, which is all jig reads ({read})"
            ));
            continue;
        }
        let full = if lines.is_empty() {
            format!("{short} ({read})")
        } else {
            format!(
                "{short} ({read}). It ends with:{}",
                excerpt(&lines, lines.len().saturating_sub(TAIL_SHOWN), lines.len())
            )
        };
        verdict.missing.push((short, full));
    }
    verdict
}

/// `line containing "x"` or `line matching 'p'`, for after `a` or `no`.
fn claim(entry: &Refusal) -> String {
    match entry {
        Refusal::Text(text) => format!("line containing {text:?}"),
        Refusal::Line { pattern, .. } => format!("line matching '{pattern}'"),
    }
}

/// `lines[from..to]`, numbered from 1, each on its own indented line.
fn excerpt(lines: &[&str], from: usize, to: usize) -> String {
    let width = to.to_string().len();
    (from..to.min(lines.len()))
        .map(|at| numbered(lines, at, width))
        .collect()
}

/// Line `at` of `lines`, numbered from 1 and cut at [`EXCERPT_CHARS`].
fn numbered(lines: &[&str], at: usize, width: usize) -> String {
    let line = lines[at];
    let shown = match line.char_indices().nth(EXCERPT_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    };
    format!("\n  {:>width$} | {shown}", at + 1)
}
