use anyhow::{Context, Result};
use std::collections::HashMap;
use tera::Context as TeraContext;
use tera::Tera;

#[derive(Clone)]
pub struct TemplateRenderer {
    context: TeraContext,
}

impl TemplateRenderer {
    pub fn new(
        namespace: &str,
        consts: &HashMap<String, String>,
        dimensions: &HashMap<String, serde_yaml::Value>,
        facts: &crate::facts::ClusterFacts,
    ) -> Result<Self> {
        let mut context = TeraContext::new();
        context.insert("namespace", namespace);
        context.insert("consts", consts);

        let env_vars: HashMap<String, String> = std::env::vars().collect();
        context.insert("env", &env_vars);

        context.insert("dimensions", dimensions);
        // Facts about the target cluster, as `facts.cluster.<name>`. Separate from `dimensions`
        // (what this run varies) and from `env` (process environment), because it is neither: it is
        // what bbq found when it looked.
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

    pub fn render_string(&self, template: &str) -> Result<String> {
        Tera::one_off(template, &self.context, false)
            .context("failed to render template")
    }
}
