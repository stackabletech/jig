use anyhow::{Context, Result};
use std::collections::HashMap;
use tera::Context as TeraContext;
use tera::Tera;

pub struct TemplateRenderer {
    context: TeraContext,
}

impl TemplateRenderer {
    pub fn new(
        namespace: &str,
        consts: &HashMap<String, String>,
        dimensions: &HashMap<String, serde_yaml::Value>,
    ) -> Result<Self> {
        let mut context = TeraContext::new();
        context.insert("namespace", namespace);
        context.insert("consts", consts);

        let env_vars: HashMap<String, String> = std::env::vars().collect();
        context.insert("env", &env_vars);

        context.insert("dimensions", dimensions);

        Ok(Self { context })
    }

    pub fn render_string(&self, template: &str) -> Result<String> {
        Tera::one_off(template, &self.context, false)
            .context("failed to render template")
    }
}
