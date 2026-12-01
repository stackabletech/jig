//! Rendering a manifest, a command or a condition with Tera.
//!
//! A template can read the namespace, the case's consts, its dimension values, the cluster facts,
//! `test_dir` and the process environment. Nothing else.
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

use anyhow::{Context, Result};
use tera::{Context as TeraContext, Tera};

#[derive(Clone)]
pub struct TemplateRenderer {
    context: TeraContext,

    /// Every top-level name bound into the context, in insertion order.
    ///
    /// Tera's `Context` does not expose its keys, so every binding must go through [`Self::bind`]
    /// or [`Self::variable_names`] falls behind what is bound.
    names: Vec<String>,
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

    /// A copy of this renderer with `vars` added, for one task.
    ///
    /// Per task, so two tasks reading the same field at different times get different answers.
    pub fn with_vars(&self, vars: &std::collections::HashMap<String, String>) -> Self {
        let mut next = self.clone();
        next.bind("vars", &sorted(vars));
        next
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
        Tera::one_off(template, &self.context, false)
            .map_err(|error| unset_env_error(template, error))
            .context("failed to render template")
    }

    /// Whether an `if:` expression holds, with the same variables a template sees.
    pub fn evaluate_condition(&self, condition: &str) -> Result<bool> {
        let verdict = self.render_string(&format!("{{% if {condition} %}}true{{% endif %}}"))?;
        Ok(verdict.trim() == "true")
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
        "environment variable `{name}` is not set; `{{{{ env.{name} | default(value='...') }}}}` \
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
