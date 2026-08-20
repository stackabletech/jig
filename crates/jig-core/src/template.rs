//! Rendering a manifest, a command or a condition with Tera.
//!
//! What a template can read is fixed and small — the namespace, the case's consts, its dimension
//! values, the cluster facts and `test_dir` — because a test that reads something undeclared is a
//! test whose behaviour cannot be predicted from its own file.
use std::{collections::HashMap, path::Path};

use anyhow::{Context, Result};
use tera::{Context as TeraContext, Tera};

#[derive(Clone)]
pub struct TemplateRenderer {
    context: TeraContext,
}

impl TemplateRenderer {
    /// `case_dir` is the directory of the case being rendered. It supplies `{{ test_dir }}`, which
    /// is its parent — see [`test_dir_of`].
    pub fn new(
        namespace: &str,
        consts: &HashMap<String, serde_yaml::Value>,
        dimensions: &HashMap<String, serde_yaml::Value>,
        facts: &crate::facts::ClusterFacts,
        case_dir: &Path,
    ) -> Result<Self> {
        let mut context = TeraContext::new();
        context.insert("namespace", namespace);
        context.insert("consts", consts);
        context.insert("test_dir", &test_dir_of(case_dir).to_string_lossy());

        let env_vars: HashMap<String, String> = std::env::vars().collect();
        context.insert("env", &env_vars);

        context.insert("dimensions", dimensions);
        // Facts about the target cluster, as `facts.cluster.<name>`. Separate from `dimensions`
        // (what this run varies) and from `env` (process environment), because it is neither: it is
        // what jig found when it looked.
        context.insert("facts", &facts.to_template_value());

        Ok(Self { context })
    }

    /// A copy of this renderer with `vars` added, for one task.
    ///
    /// Per task rather than per scenario because that is the scope the bindings are declared in,
    /// and because two tasks reading the same field at different times should get different
    /// answers — that is the point of reading them live.
    pub fn with_vars(&self, vars: &std::collections::HashMap<String, String>) -> Self {
        let mut context = self.context.clone();
        context.insert("vars", vars);
        Self { context }
    }

    /// The top-level names a template can read. Derived from the context rather than listed, so
    /// the check that each one is documented cannot fall behind what the renderer actually offers.
    pub fn variable_names(&self) -> Vec<String> {
        match self.context.clone().into_json() {
            serde_json::Value::Object(map) => map.keys().cloned().collect(),
            _ => Vec::new(),
        }
    }

    pub fn render_string(&self, template: &str) -> Result<String> {
        Tera::one_off(template, &self.context, false).context("failed to render template")
    }
}

/// The directory a case can share files with its siblings through, exposed as `{{ test_dir }}`.
///
/// It is the case directory's parent, because `discover_test_cases` builds every case directory as
/// `<test-directory>/<name>`. Absolute, so a command using it does not depend on where jig was
/// started, and so the same case works when it moves into an operator repo and `tests/trino/`
/// becomes `tests/`.
///
/// Falls back to the path as given when it cannot be canonicalised. That only happens for a
/// directory that does not exist, which every other part of the run reports better than a template
/// variable could.
fn test_dir_of(case_dir: &Path) -> std::path::PathBuf {
    let absolute = std::fs::canonicalize(case_dir).unwrap_or_else(|_| case_dir.to_path_buf());
    absolute.parent().unwrap_or(&absolute).to_path_buf()
}
