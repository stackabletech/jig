//! `jig describe`: a suite as one JSON document, for a tool that offers its options and builds
//! `jig run` command lines from them.
//!
//! A caller may run it on a repository it does not trust, so it only parses. It reads `jig.yaml`
//! and each case's scenario file, and nothing outside the test directory: no manifest, no
//! `$jig/fromFile` file, no template rendered, no command run, nothing from the environment.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::{
    config::{
        Config, KnownDefect, Scenario, TestCase, discover_test_cases, pin_string, select_run,
    },
    plan::{Plan, plan},
};

/// The version of the document's shape. Raised when a field is removed or changes meaning. A field
/// added leaves it as it is.
pub const SCHEMA: u32 = 1;

/// The largest file read. A suite's YAML is a few kilobytes, so anything near this is not one.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// The most combinations one case may have under `--all`, checked before any is expanded, so a
/// suite declaring a huge matrix is refused rather than expanded.
pub const MAX_COMBINATIONS: u128 = 10_000;

/// The most combinations all cases together may have under `--all`, checked the same way. Every
/// case counts at least one, so this also bounds the number of cases. The largest suites have a
/// few dozen.
pub const MAX_TOTAL_COMBINATIONS: u128 = 20_000;

#[derive(Debug, Serialize)]
pub struct Description {
    pub schema: u32,
    pub jig_version: &'static str,
    /// As given, or as the search found it.
    pub test_directory: String,
    /// `jig.yaml`'s `operators:`.
    pub operators: Vec<Operator>,
    pub dimensions: Vec<Dimension>,
    pub presets: Vec<Preset>,
    /// The preset a run given neither `--preset` nor `--all` applies.
    pub default_preset: Option<String>,
    /// The names of `jig.yaml`'s consts, which `--set <name>=<value>` replaces for one run. Values
    /// are left out: a const may hold a credential a test fixture needs.
    pub consts: Vec<String>,
    pub cases: Vec<Case>,
    /// `jig run`'s flags, filled in by the command line, which is where they are defined.
    pub run_flags: Vec<Flag>,
}

#[derive(Debug, Serialize)]
pub struct Operator {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Serialize)]
pub struct Dimension {
    pub name: String,
    /// `image`, `bool` or `plain`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// In declared order, which is the order `last` counts in.
    pub values: Vec<String>,
    pub default: String,
    /// The custom image `jig.yaml` gives a version of an `image` dimension, by version.
    pub custom_images: BTreeMap<String, String>,
    /// The cases that declare it.
    pub used_by: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Preset {
    pub name: String,
    /// The dimensions it pins, to a value or to `last`.
    pub set: BTreeMap<String, String>,
    /// What every dimension it does not pin takes, `last` or a value. `None` expands them.
    pub others: Option<String>,
    /// The only cases it runs. `None` runs every case.
    pub cases: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
pub struct Case {
    pub name: String,
    pub dimensions: Vec<CaseDimension>,
    /// Refused with `--parallel` above 1, and runs alone on the cluster.
    pub exclusive: bool,
    /// The names of the case's own consts.
    pub consts: Vec<String>,
    pub combinations: Counts,
    /// The combination a plain `jig run --case <name>` runs, as the value `--set` takes. `""` for a
    /// case with no dimensions, `None` when a plain run does not run the case.
    pub default_combination: Option<String>,
    /// Every combination `--all` runs, each as the value `--set` takes.
    pub all_combinations: Vec<String>,
    /// The condition is left as written, since evaluating it renders a template.
    pub known_defect: Option<KnownDefect>,
}

#[derive(Debug, Serialize)]
pub struct CaseDimension {
    pub name: String,
    /// `last` when the case narrows the dimension to its last value.
    pub selector: Option<String>,
}

/// How many combinations of a case a run runs.
#[derive(Debug, Serialize)]
pub struct Counts {
    /// `jig run`, with neither `--preset` nor `--all`.
    pub plain: usize,
    /// `jig run --all`.
    pub all: usize,
    /// `jig run --preset <name>`, by preset.
    pub presets: BTreeMap<String, usize>,
}

/// One `jig run` flag, as its definition gives it.
#[derive(Debug, Serialize)]
pub struct Flag {
    /// Without the leading `--`.
    pub long: String,
    /// `None` for a switch.
    pub value_name: Option<String>,
    /// Given more than once, or with comma-separated values.
    pub repeatable: bool,
    pub default: Option<String>,
    /// The only values accepted, when the flag has a fixed set.
    pub possible_values: Vec<String>,
    pub help: String,
    pub heading: Option<String>,
}

/// Describes the suite in `test_directory`, with `config` in place of its `jig.yaml` when given.
///
/// Fails on a file that resolves outside `test_directory` (the default `jig.yaml` and every scenario
/// file, symbolic links followed), on a file larger than [`MAX_FILE_BYTES`], and on a case with more
/// than [`MAX_COMBINATIONS`] combinations under `--all`, and on a suite of more than
/// [`MAX_TOTAL_COMBINATIONS`] in all. `run_flags` is left empty.
pub fn describe(test_directory: &Path, config: Option<&Path>) -> Result<Description> {
    let root = test_directory.canonicalize().with_context(|| {
        format!(
            "cannot read the test directory {}",
            test_directory.display()
        )
    })?;
    let config_path = if let Some(path) = config {
        path.to_path_buf()
    } else {
        let path = test_directory.join("jig.yaml");
        check_inside(&root, &path)?;
        path
    };
    check_size(&config_path)?;
    let config = Config::from_file(&config_path)?;

    let cases = discover_test_cases(test_directory)?;
    let mut scenarios = Vec::new();
    let mut total: u128 = 0;
    for case in &cases {
        check_inside(&root, &case.scenario_file)?;
        check_size(&case.scenario_file)?;
        let scenario = Scenario::from_file(&case.scenario_file)?;
        total = total.saturating_add(check_bound(&config, &case.name, &scenario)?);
        if total > MAX_TOTAL_COMBINATIONS {
            bail!(
                "the suite has more than {MAX_TOTAL_COMBINATIONS} combinations under --all, which \
                 describe refuses to expand"
            );
        }
        scenarios.push(scenario);
    }

    let plain = select_run(&config, &[], &[], &[], None, false, false)?;
    let plain_cases = cases_of(&cases, |name| plain.runs_case(name));
    let plain_plan = plan(
        &plain.config,
        &plain_cases,
        &plain.overrides,
        plain.others.as_deref(),
        false,
    )?;
    let all = select_run(&config, &[], &[], &[], None, true, false)?;
    let all_plan = plan(
        &all.config,
        &cases,
        &all.overrides,
        all.others.as_deref(),
        true,
    )?;
    let mut preset_names: Vec<&String> = config.presets.keys().collect();
    preset_names.sort();
    let mut preset_plans = BTreeMap::new();
    for name in &preset_names {
        let selection = select_run(&config, &[], &[], &[], Some(name), false, false)?;
        let selected = cases_of(&cases, |case| selection.runs_case(case));
        let planned = plan(
            &selection.config,
            &selected,
            &selection.overrides,
            selection.others.as_deref(),
            true,
        )
        .with_context(|| format!("failed to expand preset '{name}'"))?;
        preset_plans.insert((*name).clone(), planned);
    }

    let described_cases = cases
        .iter()
        .zip(&scenarios)
        .map(|(case, scenario)| {
            describe_case(case, scenario, &plain_plan, &all_plan, &preset_plans)
        })
        .collect();

    let mut dimension_names: Vec<&String> = config.dimensions.keys().collect();
    dimension_names.sort();
    let dimensions = dimension_names
        .into_iter()
        .map(|name| {
            let used_by = cases
                .iter()
                .zip(&scenarios)
                .filter(|(_, scenario)| scenario.dimensions.iter().any(|d| &d.name == name))
                .map(|(case, _)| case.name.clone())
                .collect();
            describe_dimension(name, &config.dimensions[name], used_by)
        })
        .collect();

    let mut consts: Vec<String> = config.consts.keys().cloned().collect();
    consts.sort();

    Ok(Description {
        schema: SCHEMA,
        jig_version: env!("CARGO_PKG_VERSION"),
        test_directory: test_directory.display().to_string(),
        operators: config
            .operators
            .iter()
            .map(|(name, version)| Operator {
                name: name.clone(),
                version: version.clone(),
            })
            .collect(),
        dimensions,
        presets: preset_names
            .iter()
            .map(|name| {
                let preset = &config.presets[*name];
                Preset {
                    name: (*name).clone(),
                    set: preset.set.clone().into_iter().collect(),
                    others: preset.others.clone(),
                    cases: preset.cases.clone(),
                }
            })
            .collect(),
        default_preset: config.default_preset.clone(),
        consts,
        cases: described_cases,
        run_flags: Vec::new(),
    })
}

fn cases_of(cases: &[TestCase], selected: impl Fn(&str) -> bool) -> Vec<TestCase> {
    cases
        .iter()
        .filter(|case| selected(&case.name))
        .cloned()
        .collect()
}

fn describe_case(
    case: &TestCase,
    scenario: &Scenario,
    plain: &Plan,
    all: &Plan,
    presets: &BTreeMap<String, Plan>,
) -> Case {
    let combinations_in = |planned: &Plan| {
        planned
            .cases
            .iter()
            .find(|planned| planned.name == case.name)
            .map_or_default(|planned| planned.combinations.clone())
    };
    let plain_combinations = combinations_in(plain);
    let all_combinations = combinations_in(all);
    let mut consts: Vec<String> = scenario.consts.keys().cloned().collect();
    consts.sort();
    Case {
        name: case.name.clone(),
        dimensions: scenario
            .dimensions
            .iter()
            .map(|dimension| CaseDimension {
                name: dimension.name.clone(),
                selector: dimension.selector.clone(),
            })
            .collect(),
        exclusive: scenario.exclusive,
        consts,
        combinations: Counts {
            plain: plain_combinations.len(),
            all: all_combinations.len(),
            presets: presets
                .iter()
                .map(|(name, planned)| (name.clone(), combinations_in(planned).len()))
                .collect(),
        },
        default_combination: plain_combinations
            .first()
            .map(crate::plan::Combination::set_value),
        all_combinations: all_combinations
            .iter()
            .map(crate::plan::Combination::set_value)
            .collect(),
        known_defect: scenario.known_defect.clone(),
    }
}

fn describe_dimension(
    name: &str,
    definition: &crate::config::DimensionDef,
    used_by: Vec<String>,
) -> Dimension {
    let kind = if definition.values.iter().any(yaml_serde::Value::is_mapping) {
        "image"
    } else if definition.values.iter().all(yaml_serde::Value::is_bool) {
        "bool"
    } else {
        "plain"
    };
    let custom_images = definition
        .values
        .iter()
        .filter_map(|value| {
            let image = value.get("custom_image")?.as_str()?;
            Some((pin_string(value)?, image.to_string()))
        })
        .collect();
    Dimension {
        name: name.to_string(),
        kind,
        values: definition.values.iter().map(value_text).collect(),
        default: value_text(&definition.default),
        custom_images,
        used_by,
    }
}

fn value_text(value: &yaml_serde::Value) -> String {
    pin_string(value).unwrap_or_else(|| {
        yaml_serde::to_string(value)
            .unwrap_or_default()
            .trim()
            .to_string()
    })
}

/// Refuses `path` when it resolves outside `root`, which is canonical.
fn check_inside(root: &Path, path: &Path) -> Result<()> {
    let resolved: PathBuf = path
        .canonicalize()
        .with_context(|| format!("cannot read {}", path.display()))?;
    if !resolved.starts_with(root) {
        bail!(
            "{} resolves outside the test directory, and describe reads nothing outside it",
            path.display()
        );
    }
    Ok(())
}

fn check_size(path: &Path) -> Result<()> {
    let size = std::fs::metadata(path)
        .with_context(|| format!("cannot read {}", path.display()))?
        .len();
    if size > MAX_FILE_BYTES {
        bail!(
            "{} is {size} bytes, more than the {MAX_FILE_BYTES} describe reads",
            path.display()
        );
    }
    Ok(())
}

/// The most combinations the case can have under `--all`, from the number of values of each
/// dimension it declares, before anything is expanded. Refuses one above [`MAX_COMBINATIONS`].
fn check_bound(config: &Config, case: &str, scenario: &Scenario) -> Result<u128> {
    let mut bound: u128 = 1;
    for dimension in &scenario.dimensions {
        let values = match (&dimension.selector, config.dimensions.get(&dimension.name)) {
            (Some(_), _) | (None, None) => 1,
            (None, Some(definition)) => definition.values.len().max(1),
        };
        bound = bound.saturating_mul(values as u128);
        if bound > MAX_COMBINATIONS {
            bail!(
                "case '{case}' has more than {MAX_COMBINATIONS} combinations under --all, which \
                 describe refuses to expand"
            );
        }
    }
    Ok(bound)
}
