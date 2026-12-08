//! `jig render`: one combination of a case, templated and checked without a cluster.

use std::{collections::HashMap, fmt::Write, path::Path};

use anyhow::{Context, Result};

use crate::{
    config::{Command, CommandLineValues, Scenario, Step, TestCase},
    manifest::{ManifestDocument, ManifestFileError, read_manifest_file},
    template::TemplateRenderer,
};

/// What `{{ namespace }}` renders to, where there is no run.
const PREVIEW_NAMESPACE: &str = "jig-preview-ns";

/// Renders every step of `scenario` for the combination `dimensions` into `out`. `consts` are
/// `jig.yaml`'s and the case's, merged.
///
/// Fails at the first file that cannot be read, rendered or parsed, and on a `program:` that does
/// not exist. `out` then holds everything up to that point, the rendered document that did not
/// parse included, so print it before the error.
///
/// No cluster is asked anything: facts take their undetected values, so a fact-dependent `if:`
/// takes its false branch, and each of a task's `vars:` renders as the binding it would read.
/// `suite_dimensions` are the dimensions jig.yaml declares, which a template may read whether or
/// not the case lists them.
pub fn render(
    case: &TestCase,
    scenario: &Scenario,
    consts: &HashMap<String, yaml_serde::Value>,
    dimensions: &HashMap<String, yaml_serde::Value>,
    suite_dimensions: &HashMap<String, crate::config::DimensionDef>,
    command_line: &CommandLineValues,
    out: &mut String,
) -> Result<()> {
    let extra_namespaces = scenario.extra_namespaces(PREVIEW_NAMESPACE);
    let renderer = TemplateRenderer::new(
        PREVIEW_NAMESPACE,
        consts,
        dimensions,
        &crate::facts::ClusterFacts::detect(&[]),
        &case.dir,
    )
    .with_suite_dimensions(suite_dimensions.keys())
    .with_namespaces(&extra_namespaces)
    .with_operators_placeholder(scenario)
    .with_release(command_line.release.as_deref());

    let _ = writeln!(out, "# Scenario: {}", case.name);
    let _ = writeln!(out, "# Tasks: {}", scenario.tasks.len());
    for (name, namespace) in &extra_namespaces {
        let _ = writeln!(out, "# Namespace {name}: {namespace}");
    }
    let supplied = command_line.flags(&crate::matrix_runner::dimension_pairs(dimensions));
    if !supplied.is_empty() {
        let _ = writeln!(out, "# Not declared in jig.yaml:{supplied}");
    }
    for (name, value) in &command_line.consts {
        let _ = writeln!(out, "# const {name}={value} (--set)");
    }
    out.push('\n');

    // Set by the case's `operators:`, which is the first task, for every `operators:` step after it.
    let mut release_file = None;
    for task in &scenario.tasks {
        let _ = writeln!(out, "# Task: {}", task.id);
        let mut names: Vec<&String> = task.vars.keys().collect();
        names.sort();
        for name in names {
            let binding = task.vars[name]
                .rendered(&renderer)
                .with_context(|| format!("task '{}', var '{name}'", task.id))?;
            let _ = writeln!(
                out,
                "# reads {name}: {}/{}.{}",
                binding.kind, binding.name, binding.field
            );
        }
        let mut values = crate::template::bind_placeholders(scenario, task, "");
        values.extend(crate::template::var_placeholders(task, ""));
        let renderer = renderer.with_placeholder_vars(&values);
        for step in &task.steps {
            if let Some(account) = step.service_account() {
                let _ = writeln!(out, "# as: {account}");
            }
            render_step(step, &renderer, &case.dir, &mut release_file, out)?;
        }
        out.push('\n');
    }
    Ok(())
}

fn render_step(
    step: &Step,
    renderer: &TemplateRenderer,
    case_dir: &Path,
    release_file: &mut Option<std::path::PathBuf>,
    out: &mut String,
) -> Result<()> {
    match step {
        Step::Manifests(step) => {
            // Parsed as well as templated: Tera accepting a file says nothing about whether jig
            // will. A document that does not parse is written before the error, because it is
            // what explains it.
            let mut docs = match read_manifest_file(case_dir, &step.path, renderer) {
                Ok(file) => {
                    let _ = writeln!(out, "# manifests: {}", step.path);
                    let _ = writeln!(out, "{}", file.rendered);
                    file.documents
                }
                Err(ManifestFileError::Read(error)) => return Err(error),
                Err(ManifestFileError::Render(error)) => {
                    return Err(error.context(format!("in {}", step.path)));
                }
                Err(ManifestFileError::Parse { rendered, error }) => {
                    let _ = writeln!(out, "# manifests: {}", step.path);
                    let _ = writeln!(out, "{rendered}");
                    return Err(error.context(format!("in {}", step.path)));
                }
            };
            // Resolved without being printed: the file is on disk already, and a 2KB fixture
            // inlined into the preview buries the document it belongs to.
            for doc in &mut docs {
                if let ManifestDocument::Apply(value) = doc {
                    crate::manifest::resolve_from_file(value, case_dir)
                        .with_context(|| format!("in {}", step.path))?;
                }
            }
            if let Some(refusal) = &step.rejected {
                crate::executor::rejected_document(&step.path, &docs)
                    .map_err(|why| anyhow::anyhow!(why))?;
                let _ = writeln!(out, "# rejected: {}", refusal.describe());
            }
        }
        Step::Run(step) => {
            let _ = writeln!(out, "# run:");
            render_command(&step.command, renderer, case_dir, out)?;
            if let Some(refusal) = &step.rejected {
                let _ = writeln!(out, "# rejected: {}", refusal.describe());
            }
            render_control(step.control.as_ref(), renderer, case_dir, out)?;
            render_bind(&step.bind, out);
        }
        Step::Check(step) => {
            let _ = writeln!(out, "# check:");
            render_command(&step.command, renderer, case_dir, out)?;
            if let Some(refusal) = &step.rejected {
                let _ = writeln!(out, "# rejected: {}", refusal.describe());
            }
            render_control(step.control.as_ref(), renderer, case_dir, out)?;
            render_bind(&step.bind, out);
        }
        Step::Helm(step) => {
            let _ = writeln!(out, "# helm:");
            let _ = writeln!(
                out,
                "{}",
                crate::executor::helm_command(step, PREVIEW_NAMESPACE, renderer)?
            );
            if let Some(path) = &step.values {
                let file = case_dir.join(renderer.render_string(path)?);
                let raw = std::fs::read_to_string(&file).with_context(|| {
                    format!(
                        "failed to read helm values {}: the path is relative to the case \
                         directory",
                        file.display()
                    )
                })?;
                let _ = writeln!(out, "# values ({}):", file.display());
                for line in renderer.render_string(&raw)?.lines() {
                    let _ = writeln!(out, "  {line}");
                }
            }
        }
        Step::Patch(step) => {
            let _ = writeln!(out, "# patch: {}", renderer.render_string(&step.target())?);
            let raw = yaml_serde::to_string(&step.body)?;
            let _ = writeln!(out, "{}", renderer.render_string(&raw)?);
            if let Some(refusal) = &step.rejected {
                let _ = writeln!(out, "# rejected: {}", refusal.describe());
            }
        }
        Step::Delete(step) => {
            let target = renderer.render_string(&step.target())?;
            match step.recreated {
                Some(window) => {
                    let _ = writeln!(out, "# delete: {target}, recreated within {window:.0?}");
                }
                None => {
                    let _ = writeln!(out, "# delete: {target}");
                }
            }
            let raw = yaml_serde::to_string(&step.target)?;
            let _ = writeln!(out, "{}", renderer.render_string(&raw)?);
        }
        Step::Operators(step) => {
            let release = renderer.render_string(&step.release)?;
            let command = match &step.action {
                crate::config::OperatorsAction::Install {
                    operators,
                    release_file: file,
                } => {
                    *release_file = file
                        .as_deref()
                        .map(|file| renderer.render_string(file))
                        .transpose()?
                        .map(|file| case_dir.join(file));
                    crate::release::install_command(&release, operators, release_file.as_deref())
                }
                crate::config::OperatorsAction::Upgrade => {
                    crate::release::upgrade_command(&release, release_file.as_deref())
                }
            };
            let _ = writeln!(out, "# operators:");
            let _ = writeln!(out, "{command}");
        }
        Step::Operator(_) => {
            let _ = writeln!(out, "# {}", step.label());
        }
    }
    Ok(())
}

/// A command's control, which has to exit 0 first, as the command's own lines say what it runs.
fn render_control(
    control: Option<&crate::config::CommandControl>,
    renderer: &TemplateRenderer,
    case_dir: &Path,
    out: &mut String,
) -> Result<()> {
    let Some(control) = control else {
        return Ok(());
    };
    let as_ = match &control.identity {
        crate::config::ControlIdentity::Step => String::new(),
        crate::config::ControlIdentity::Jig => " as jig".to_string(),
        crate::config::ControlIdentity::Account(account) => format!(" as {account}"),
    };
    let _ = writeln!(out, "# control{as_}, which has to exit 0 first:");
    for (name, value) in &control.env {
        let _ = writeln!(out, "#   {name}={}", renderer.render_string(value)?);
    }
    render_command(&control.command, renderer, case_dir, out)
}

fn render_bind(bind: &[crate::config::Bind], out: &mut String) {
    for bind in bind {
        let secret = if bind.secret { " (secret)" } else { "" };
        let _ = writeln!(out, "# bind: {} = stdout{secret}", bind.name);
    }
}

/// What a step will execute.
///
/// A `program:` is checked for existence only: nothing reads the file, and a compiled binary is as
/// valid as a script.
fn render_command(
    command: &Command,
    renderer: &TemplateRenderer,
    case_dir: &Path,
    out: &mut String,
) -> Result<()> {
    match command {
        Command::Shell(shell) => {
            let _ = writeln!(out, "{}", renderer.render_string(shell)?);
        }
        Command::Program(spec) => {
            let program = renderer.render_string(&spec.program)?;
            let path = case_dir.join(&program);
            if !path.exists() {
                anyhow::bail!(
                    "program '{program}' does not exist at {}: the path is relative to the case \
                     directory",
                    path.display()
                );
            }
            let mut args = Vec::new();
            for arg in &spec.args {
                args.push(renderer.render_string(arg)?);
            }
            let container = match &spec.container {
                Some(c) => format!(", container {}", renderer.render_string(c)?),
                None => String::new(),
            };
            let _ = writeln!(
                out,
                "{} {} (in {}{container})",
                path.display(),
                args.join(" "),
                renderer.render_string(&spec.pod)?,
            );
        }
        Command::Http(http) => {
            for (what, value) in std::iter::once(("", &http.request))
                .chain(http.control.as_ref().map(|control| ("control: ", control)))
            {
                let filled = crate::http::render(value, renderer)?;
                let request = crate::http::Request::parse(&filled, crate::http::Stage::Linted)
                    .map_err(|e| anyhow::anyhow!("{what}{e}"))?;
                let _ = writeln!(out, "{what}{}", request.describe());
                if let Some(response) = &request.response {
                    for line in yaml_serde::to_string(response)?.lines() {
                        let _ = writeln!(out, "#   {line}");
                    }
                }
            }
        }
        Command::Log(log) => {
            let _ = writeln!(out, "{}", log.resolve(renderer)?.describe());
            for (key, entries) in [("contains", &log.contains), ("lacks", &log.lacks)] {
                for entry in entries {
                    let _ = writeln!(out, "#   {key}: {}", entry.declared());
                }
            }
        }
    }
    Ok(())
}
