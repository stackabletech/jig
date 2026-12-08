//! Rendering a manifest, a command or a condition with Tera.
//!
//! A template can read the namespace, the case's consts, its dimension values, the cluster facts,
//! `test_dir` and the process environment. Nothing else.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::LazyLock,
};

use anyhow::{Context, Result, bail};
use regex::Regex;
use tera::{Context as TeraContext, Tera};

#[derive(Clone)]
pub struct TemplateRenderer {
    context: TeraContext,

    /// Every top-level name bound into the context, in insertion order.
    ///
    /// Tera's `Context` does not expose its keys, so every binding must go through [`Self::bind`]
    /// or [`Self::variable_names`] falls behind what is bound.
    names: Vec<String>,

    /// The dimensions and consts a template may read. Tera reads a missing last segment of a path
    /// as undefined without an error, and an undefined name is false in an `if:`, so a misspelt
    /// name would skip what it guards. [`Self::render_string`] refuses a read of any other name.
    ///
    /// A dimension the suite declares and this case does not list is undefined here too, and a
    /// file several cases share reads it on purpose, so it counts as declared.
    dimension_names: BTreeSet<String>,
    const_names: BTreeSet<String>,

    /// The stand-ins [`Self::with_placeholder_vars`] bound for values only a cluster has. A
    /// manifest checked without a cluster accepts one wherever a number is expected, since the run
    /// renders the real value there.
    placeholders: BTreeSet<String>,
}

impl TemplateRenderer {
    /// `case_dir` supplies `{{ test_dir }}`, which is its parent.
    pub fn new(
        namespace: &str,
        consts: &HashMap<String, yaml_serde::Value>,
        dimensions: &HashMap<String, yaml_serde::Value>,
        facts: &crate::facts::ClusterFacts,
        case_dir: &Path,
    ) -> Self {
        let mut renderer = Self {
            context: TeraContext::new(),
            names: Vec::new(),
            dimension_names: dimensions.keys().cloned().collect(),
            const_names: consts.keys().cloned().collect(),
            placeholders: BTreeSet::new(),
        };
        renderer.bind("namespace", namespace);
        renderer.bind("namespaces", &BTreeMap::<String, String>::new());
        renderer.bind("consts", &sorted(consts));
        renderer.bind("test_dir", &test_dir_of(case_dir).to_string_lossy());

        let env_vars: BTreeMap<String, String> = std::env::vars().collect();
        renderer.bind("env", &env_vars);

        renderer.bind("dimensions", &sorted(dimensions));
        // Facts about the target cluster, as `facts.cluster.<name>`. Separate from `dimensions`
        // (what this run varies) and from `env` (process environment), because it is neither: it is
        // what jig found when it looked.
        renderer.bind("facts", &facts.to_template_value());

        renderer
    }

    /// Binds one top-level name, and records it.
    ///
    /// The single way anything enters the context, so the documented-variable check has a complete
    /// list to work from.
    fn bind<T>(&mut self, name: &str, value: &T)
    where
        T: serde::Serialize + ?Sized,
    {
        self.context.insert(name.to_string(), value);
        if !self.names.iter().any(|bound| bound == name) {
            self.names.push(name.to_string());
        }
    }

    /// A copy of this renderer that also accepts a read of each of `names`, the dimensions the
    /// suite declares.
    pub fn with_suite_dimensions<'a>(&self, names: impl IntoIterator<Item = &'a String>) -> Self {
        let mut next = self.clone();
        next.dimension_names.extend(names.into_iter().cloned());
        next
    }

    /// A copy of this renderer with `vars` added, for one task.
    ///
    /// Per task, so two tasks reading the same field at different times get different answers.
    pub fn with_vars(&self, vars: &std::collections::HashMap<String, String>) -> Self {
        let mut next = self.clone();
        next.bind("vars", &sorted(vars));
        next
    }

    /// [`Self::with_vars`] for rendering without a cluster: `vars` holds stand-ins such as
    /// [`var_placeholders`] makes, which [`crate::manifest`] then accepts where a number is
    /// expected.
    pub fn with_placeholder_vars(&self, vars: &std::collections::HashMap<String, String>) -> Self {
        let mut next = self.with_vars(vars);
        next.placeholders.extend(vars.values().cloned());
        next
    }

    pub(crate) fn placeholders(&self) -> &BTreeSet<String> {
        &self.placeholders
    }

    /// A copy of this renderer with `{{ namespaces.<name> }}` for each of the case's `namespaces:`,
    /// as [`crate::config::Scenario::extra_namespaces`] names them.
    pub fn with_namespaces(&self, namespaces: &[(String, String)]) -> Self {
        let mut next = self.clone();
        let namespaces: BTreeMap<&String, &String> =
            namespaces.iter().map(|(name, full)| (name, full)).collect();
        next.bind("namespaces", &namespaces);
        next
    }

    /// A copy of this renderer with `{{ operators.version }}`, the operator version the case's
    /// `operators:` installed or its latest `operators:` step moved to.
    pub fn with_operators(&self, version: &str) -> Self {
        let mut next = self.clone();
        next.bind("operators", &BTreeMap::from([("version", version)]));
        next
    }

    /// A copy of this renderer with `{{ release }}`, the SDP release `--release` names. Without one
    /// it stays unbound, so a template reading it fails unless it gives a default.
    pub fn with_release(&self, release: Option<&str>) -> Self {
        let mut next = self.clone();
        if let Some(release) = release {
            next.bind("release", release);
        }
        next
    }

    /// A copy with `{{ operators.version }}` as a placeholder when `scenario` installs operators,
    /// for rendering without a cluster.
    pub(crate) fn with_operators_placeholder(&self, scenario: &crate::config::Scenario) -> Self {
        if scenario.installs_operators() {
            self.with_operators("<operators.version>")
        } else {
            self.clone()
        }
    }

    /// The top-level names a template can read.
    ///
    /// Recorded as each is bound rather than listed separately, so the check that each one is
    /// documented cannot fall behind what the renderer actually offers.
    pub fn variable_names(&self) -> Vec<String> {
        self.names.clone()
    }

    pub fn render_string(&self, template: &str) -> Result<String> {
        self.check_declared_reads(template)
            .context("failed to render template")?;
        Tera::one_off(template, &self.context, false)
            .map_err(|error| unset_env_error(template, error))
            .context("failed to render template")
    }

    /// Fails on a read of a dimension, const or cluster fact that does not exist, in any `{{ }}` or
    /// `{% %}` tag of `template`. Text outside the tags and inside `{% raw %}` is not evaluated, so
    /// it is not checked, and neither is a read guarded by `| default(` or `is defined`, which
    /// says the name may be missing.
    fn check_declared_reads(&self, template: &str) -> Result<()> {
        static RAW: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?s)\{%-?\s*raw\s*-?%\}.*?\{%-?\s*endraw\s*-?%\}")
                .expect("the raw pattern is valid")
        });
        static GUARD: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^\s*(?:\|\s*default\s*\(|is\s+(?:not\s+)?defined\b)")
                .expect("the guard pattern is valid")
        });
        static TAG: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?s)\{\{.*?\}\}|\{%.*?%\}").expect("the tag pattern is valid")
        });
        // A name after a dot or in quoted brackets, then optionally one more segment, which is
        // where a fact's name is. A word character or a dot before the scope means a longer path,
        // such as `vars.consts`, which is not this read.
        static READ: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?:^|[^\w.])(dimensions|consts|facts)(?:\.(\w+)|\[\s*[\x22']([^\x22']+)[\x22']\s*\])(?:\.(\w+))?",
            )
            .expect("the read pattern is valid")
        });
        let template = RAW.replace_all(template, "");
        for tag in TAG.find_iter(&template) {
            for read in READ.captures_iter(tag.as_str()) {
                if GUARD.is_match(&tag.as_str()[read.get(0).map_or(0, |m| m.end())..]) {
                    continue;
                }
                let name = read
                    .get(2)
                    .or_else(|| read.get(3))
                    .map_or("", |m| m.as_str());
                let (written, last, known): (String, &str, Vec<&str>) = match &read[1] {
                    "dimensions" => (
                        format!("dimensions.{name}"),
                        name,
                        self.dimension_names.iter().map(String::as_str).collect(),
                    ),
                    "consts" => (
                        format!("consts.{name}"),
                        name,
                        self.const_names.iter().map(String::as_str).collect(),
                    ),
                    _ if name != "cluster" => bail!(
                        "'facts.{name}' reads nothing, because facts are under 'facts.cluster', \
                         such as 'facts.cluster.{name}'"
                    ),
                    _ => match read.get(4) {
                        Some(fact) => (
                            format!("facts.cluster.{}", fact.as_str()),
                            fact.as_str(),
                            crate::facts::KNOWN_FACTS.to_vec(),
                        ),
                        None => continue,
                    },
                };
                if !known.contains(&last) {
                    bail!("{}", undeclared_read(&read[1], &written, last, &known));
                }
            }
        }
        Ok(())
    }

    /// Whether an `if:` expression holds, with the same variables a template sees.
    pub fn evaluate_condition(&self, condition: &str) -> Result<bool> {
        let verdict = self.render_string(&format!("{{% if {condition} %}}true{{% endif %}}"))?;
        Ok(verdict.trim() == "true")
    }
}

/// Why `written` reads nothing, with the declared name closest to `name` when one is close.
fn undeclared_read(scope: &str, written: &str, name: &str, known: &[&str]) -> String {
    let what = match scope {
        "dimensions" => "is not a declared dimension",
        "consts" => "is not a const of jig.yaml or the case",
        _ => "is not a cluster fact jig knows",
    };
    let nearest = known
        .iter()
        .map(|candidate| (strsim::damerau_levenshtein(name, candidate), *candidate))
        .filter(|(distance, candidate)| *distance <= 2.max(candidate.len() / 3))
        .min();
    let listed = if known.is_empty() {
        "it has none".to_string()
    } else {
        format!("it has {}", known.join(", "))
    };
    match nearest {
        Some((_, candidate)) => {
            format!("'{written}' {what}. Did you mean '{candidate}'? ({listed})")
        }
        None => format!("'{written}' {what} ({listed})"),
    }
}

/// Tera keeps a map in the order it is given, so a template looping over a `HashMap` would render
/// its entries in a different order on every run. Every map jig binds goes through this or is a
/// `BTreeMap` already.
fn sorted<V>(map: &HashMap<String, V>) -> BTreeMap<&String, &V> {
    map.iter().collect()
}

/// Each of the task's `vars:` as `<prefix Kind/name.field>`, the binding it would read, for rendering
/// without a cluster.
pub(crate) fn var_placeholders(
    task: &crate::config::Task,
    prefix: &str,
) -> HashMap<String, String> {
    task.vars
        .iter()
        .map(|(name, binding)| {
            (
                name.clone(),
                format!(
                    "<{prefix}{}/{}.{}>",
                    binding.kind, binding.name, binding.field
                ),
            )
        })
        .collect()
}

/// Each name a `bind:` binds for `task`, in one of its steps or in a task it needs, as
/// `<prefix bound by T>`, for rendering without a cluster. A secret is left out, since no template
/// renders one.
pub(crate) fn bind_placeholders(
    scenario: &crate::config::Scenario,
    task: &crate::config::Task,
    prefix: &str,
) -> HashMap<String, String> {
    let needed = scenario.needed_tasks(&task.id);
    scenario
        .bind_sites()
        .into_iter()
        .filter(|(_, site)| !site.secret && (site.task == task.id || needed.contains(site.task)))
        .map(|(name, site)| {
            (
                name.to_string(),
                format!("<{prefix}bound by {}>", site.task),
            )
        })
        .collect()
}

/// Tera reports an undefined field with every field its parent has, which for `env` is the name of
/// every variable in jig's environment. CI logs keep that list, and names alone say what a CI
/// system has configured, so an unset variable is reported by its own name only.
fn unset_env_error(template: &str, error: tera::Error) -> anyhow::Error {
    let tera::ErrorKind::RenderingError(report) = error.kind() else {
        return error.into();
    };
    let span = report.span();
    let Some(name) = template.get(span.range.clone()) else {
        return error.into();
    };
    let parent = template[..span.range.start].trim_end();
    let Some(parent) = parent.strip_suffix('.').map(str::trim_end) else {
        return error.into();
    };
    let reads_env = parent.strip_suffix("env").is_some_and(|before| {
        !before.ends_with(|c: char| c == '.' || c == '_' || c.is_alphanumeric())
    });
    if !reads_env
        || !report
            .message()
            .starts_with(&format!("Field `{name}` is not defined"))
    {
        return error.into();
    }

    let line = template
        .lines()
        .nth(span.start_line.saturating_sub(1))
        .unwrap_or_default();
    anyhow::anyhow!(
        "environment variable `{name}` is not set. `{{{{ env.{name} | default(value='...') }}}}` \
         gives a fallback\n  line {}: {}",
        span.start_line,
        line.trim()
    )
}

/// The directory a case can share files with its siblings through, exposed as `{{ test_dir }}`.
///
/// The case directory's parent, absolute, so a command using it does not depend on where jig was
/// started. Falls back to the path as given when it cannot be canonicalised.
fn test_dir_of(case_dir: &Path) -> std::path::PathBuf {
    let absolute = std::fs::canonicalize(case_dir).unwrap_or_else(|_| case_dir.to_path_buf());
    absolute.parent().unwrap_or(&absolute).to_path_buf()
}
