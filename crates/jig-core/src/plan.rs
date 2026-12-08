//! What a run will actually do, worked out before it does any of it.
//!
//! Two callers want the same answer: `jig list cases --expanded` lists the combinations, and a run
//! expands them on its way past. Computed in one place so they cannot disagree, and so the *count*
//! is printable. Without it, the only way to learn what a change costs in CI time is to spend it.
//!
//! The combinations come from `run_combinations`, which the run itself uses, so the plan cannot
//! disagree with what happens next.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Write as _,
};

use anyhow::{Context, Result};

use crate::{
    config::{
        CommandLineValues, ImageFlag, RunConfig, Scenario, TestCase, merge_consts, pin_string,
        run_combinations,
    },
    matrix_runner::dimension_pairs,
};

/// One combination, as the dimension values that identify it.
///
/// Formatted once here, so no consumer formats it differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Combination {
    pub dimensions: Vec<(String, String)>,
    /// True for the combination a plain `jig run` would pick for this case.
    pub is_default: bool,
}

/// What a combination is called when its case declares no dimensions, which is a real and
/// unremarkable case, not an error.
pub const NO_DIMENSIONS: &str = "(no dimensions)";

impl Combination {
    /// `trino_version=481,use_internal_tls=false`, or [`NO_DIMENSIONS`].
    ///
    /// Comma-separated, so the whole combination pastes after `--set` with no shell quoting.
    pub fn label(&self) -> String {
        if self.dimensions.is_empty() {
            return NO_DIMENSIONS.to_string();
        }
        set_value(&self.dimensions)
    }

    /// The value `--set` takes to select this combination: [`Self::label`] without the
    /// [`NO_DIMENSIONS`] stand-in, so empty for a case with no dimensions.
    pub fn set_value(&self) -> String {
        set_value(&self.dimensions)
    }
}

/// `name=value` pairs joined by `,`, the value `--set` takes. Empty for no dimensions.
fn set_value(dimensions: &[(String, String)]) -> String {
    join_dimensions(dimensions, ",")
}

/// `name=value` pairs joined by `, `, for reading rather than pasting. Empty for no dimensions.
pub fn dimensions_label(dimensions: &[(String, String)]) -> String {
    join_dimensions(dimensions, ", ")
}

fn join_dimensions(dimensions: &[(String, String)], separator: &str) -> String {
    dimensions
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join(separator)
}

/// `--max-timeout` with a leading space when the run was given one, for a reproduce command.
/// Whole seconds, which is all a duration flag can say.
pub fn max_timeout_flag(max_timeout: Option<std::time::Duration>) -> String {
    match max_timeout {
        Some(max) => format!(" --max-timeout {}s", max.as_secs()),
        None => String::new(),
    }
}

/// The flags that select this one combination again: `--set`, with any const it replaced, plus the
/// `--add` and `--image` its values came from. Empty when it needs none. `command_line` must be
/// the case's own, from [`RunConfig::command_line_for`], or the `--set` names a const of another case.
pub fn reproduce_flags(
    dimensions: &[(String, String)],
    command_line: &crate::config::CommandLineValues,
) -> String {
    let mut pairs = dimensions.to_vec();
    pairs.extend(command_line.consts.clone());
    if pairs.is_empty() {
        return String::new();
    }
    format!(
        "--set {}{}",
        set_value(&pairs),
        command_line.flags(dimensions)
    )
}

#[derive(Debug, Clone)]
pub struct CasePlan {
    pub name: String,
    pub combinations: Vec<Combination>,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub cases: Vec<CasePlan>,
}

impl Plan {
    pub fn combination_count(&self) -> usize {
        self.cases.iter().map(|case| case.combinations.len()).sum()
    }

    /// Whether `case` has the combination with these dimension values, as
    /// [`crate::matrix_runner::dimension_pairs`] gives them.
    pub fn includes(&self, case: &str, dimensions: &[(String, String)]) -> bool {
        self.cases.iter().any(|planned| {
            planned.name == case
                && planned
                    .combinations
                    .iter()
                    .any(|combination| combination.dimensions == dimensions)
        })
    }

    /// `6 cases, 13 combinations`, singularised, for the startup block.
    ///
    /// Printed on every run, not only large ones: it answers whether `--set` narrowed anything.
    pub fn summary(&self) -> String {
        let cases = self.cases.len();
        let combinations = self.combination_count();
        format!(
            "{cases} {}, {combinations} {}",
            plural(cases, "case", "cases"),
            plural(combinations, "combination", "combinations")
        )
    }
}

fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

/// Expand `cases` the way the run about to start will.
///
/// `matrix` must mirror the run's own decision, or the plan answers a different question from the
/// one the run is about to.
pub fn plan(
    config: &RunConfig,
    cases: &[TestCase],
    overrides: &HashMap<String, String>,
    preset_others: Option<&str>,
    matrix: bool,
) -> Result<Plan> {
    plan_with_default(
        config,
        cases,
        overrides,
        preset_others,
        matrix,
        overrides,
        preset_others,
    )
}

/// [`plan`], with the combination marked [`Combination::is_default`] chosen by
/// `default_overrides` and `default_others` rather than the plan's own. A listing expands every
/// combination but marks the one a plain `jig run` picks, which applies `default_preset`.
pub fn plan_with_default(
    config: &RunConfig,
    cases: &[TestCase],
    overrides: &HashMap<String, String>,
    preset_others: Option<&str>,
    matrix: bool,
    default_overrides: &HashMap<String, String>,
    default_others: Option<&str>,
) -> Result<Plan> {
    let mut planned = Vec::new();
    // Dimension given an `--image`, to each version the run selects and the cases selecting it.
    let mut imaged: BTreeMap<&String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    // Dimensions given an `--add` that some case uses, and the added values some combination selects.
    let mut added_used: BTreeSet<&String> = BTreeSet::new();
    let mut added_selected: BTreeSet<(&String, &String)> = BTreeSet::new();
    // Consts a `--set` names that some case here declares.
    let mut set_consts: BTreeSet<String> = BTreeSet::new();
    // Every const jig.yaml or a case here declares, to name when a `--set` matches none of them.
    let mut declared_consts: BTreeSet<String> = BTreeSet::new();
    // A case and its combinations for each `--image` dimension it selects, rendered once the
    // version check has passed.
    let mut image_checks = Vec::new();

    for case in cases {
        let scenario = Scenario::from_file(&case.scenario_file)
            .with_context(|| format!("failed to plan case '{}'", case.name))?;
        // For its refusals, such as a `--set` on a const that is not a string, and for the names.
        let consts = merge_consts(config, &scenario)
            .with_context(|| format!("failed to plan case '{}'", case.name))?;
        declared_consts.extend(consts.keys().cloned());
        set_consts.extend(config.command_line_for(&scenario).consts.into_keys());

        let default =
            run_combinations(config, &scenario, default_overrides, default_others, false)?
                .remove(0);
        let expanded = run_combinations(config, &scenario, overrides, preset_others, matrix)?;

        for name in config.command_line.images.keys() {
            for version in expanded
                .iter()
                .filter_map(|values| values.get(name))
                .filter_map(pin_string)
            {
                let cases = imaged.entry(name).or_default().entry(version).or_default();
                if !cases.contains(&case.name) {
                    cases.push(case.name.clone());
                }
            }
            let combinations: Vec<_> = expanded
                .iter()
                .filter(|values| values.contains_key(name))
                .cloned()
                .collect();
            if !combinations.is_empty() {
                image_checks.push((name, case, scenario.clone(), consts.clone(), combinations));
            }
        }

        for (name, values) in &config.command_line.added {
            if scenario
                .dimensions
                .iter()
                .any(|dimension| dimension.name == *name)
            {
                added_used.insert(name);
            }
            for value in values {
                if expanded.iter().any(|combination| {
                    combination.get(name).and_then(pin_string).as_ref() == Some(value)
                }) {
                    added_selected.insert((name, value));
                }
            }
        }

        planned.push(CasePlan {
            name: case.name.clone(),
            combinations: expanded
                .iter()
                .map(|values| Combination {
                    dimensions: dimension_pairs(values),
                    is_default: *values == default,
                })
                .collect(),
        });
    }

    refuse_unmatched_sets(config, &set_consts, &declared_consts)?;
    refuse_unmatched_images(config, &imaged)?;
    refuse_unread_images(config, image_checks)?;
    refuse_unmatched_adds(config, &added_used, &added_selected, matrix)?;

    Ok(Plan { cases: planned })
}

/// Refuses a `--set` on a name that is neither a dimension nor a const any selected case declares,
/// and `last` for a const, which has one value.
fn refuse_unmatched_sets(
    config: &RunConfig,
    set_consts: &BTreeSet<String>,
    declared_consts: &BTreeSet<String>,
) -> Result<()> {
    for (name, value) in &config.command_line.consts {
        if !set_consts.contains(name) {
            let mut dimensions: Vec<&str> = config.dimensions.keys().map(String::as_str).collect();
            dimensions.sort_unstable();
            let mut declared = String::new();
            if !dimensions.is_empty() {
                let _ = write!(declared, " Declared dimensions: {}.", dimensions.join(", "));
            }
            if !declared_consts.is_empty() {
                let consts: Vec<&str> = declared_consts.iter().map(String::as_str).collect();
                let _ = write!(declared, " Declared consts: {}.", consts.join(", "));
            }
            anyhow::bail!(
                "--set {name}={value} selects nothing: '{name}' is neither a dimension declared in \
                 jig.yaml nor a const that jig.yaml or a case this run selects declares.{declared}"
            );
        }
        if value == "last" {
            anyhow::bail!(
                "--set {name}=last names a const, which has one value, so there is no last one"
            );
        }
    }
    Ok(())
}

/// Refuses an `--image` no selected combination uses, and one that does not give each selected
/// version exactly one image.
///
/// `imaged` is each `--image` dimension, to each version the run selects and the cases selecting it.
fn refuse_unmatched_images(
    config: &RunConfig,
    imaged: &BTreeMap<&String, BTreeMap<String, Vec<String>>>,
) -> Result<()> {
    for (name, flag) in &config.command_line.images {
        let Some(versions) = imaged.get(name) else {
            anyhow::bail!(
                "--image {} selects nothing, because no case here uses '{name}'",
                flag.arguments(name).join(" --image ")
            );
        };
        match flag {
            // An image is one build of one version, and this form puts it on every version.
            ImageFlag::Every(image) if versions.len() > 1 => anyhow::bail!(
                "--image {name}={image} would give every version of '{name}' the same image, and \
                 this run selects {}: {}. Run one version with --set {name}=<version>, or give \
                 each version its own image with --image {name}=<version>=<image>",
                versions.len(),
                selected(versions.iter())
            ),
            ImageFlag::Every(_) => {}
            ImageFlag::PerVersion(per_version) => {
                let without: Vec<_> = versions
                    .iter()
                    .filter(|(version, _)| !per_version.contains_key(*version))
                    .collect();
                if !without.is_empty() {
                    anyhow::bail!(
                        "--image gives '{name}' an image per version, and this run also selects \
                         {} without one: {}. Give it --image {name}=<version>=<image>, or narrow \
                         the run with --set {name}=<version>",
                        if without.len() == 1 {
                            "a version"
                        } else {
                            "versions"
                        },
                        selected(without.into_iter())
                    );
                }
                for (version, image) in per_version {
                    if !versions.contains_key(version) {
                        anyhow::bail!(
                            "--image {name}={version}={image} selects nothing, because no \
                             combination of this run selects {name}={version}"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

/// Refuses an `--image` that a selected combination would not read, so it would run the default
/// image of its version.
fn refuse_unread_images(config: &RunConfig, image_checks: Vec<ImageCheck<'_>>) -> Result<()> {
    // Every combination, because another dimension can decide whether the image is read.
    for (name, case, scenario, consts, combinations) in image_checks {
        for combination in combinations {
            if renders_custom_image(config, case, &scenario, &consts, &combination, name)? {
                continue;
            }
            let dimensions: Vec<String> = dimension_pairs(&combination)
                .into_iter()
                .map(|(dimension, value)| format!("{dimension}={value}"))
                .collect();
            let version = combination
                .get(name)
                .and_then(pin_string)
                .unwrap_or_default();
            let argument = config.command_line.images[name]
                .argument_for(name, &version)
                .unwrap_or_default();
            anyhow::bail!(
                "--image {argument} would not be used by case '{}' with {}: nothing it applies or \
                 runs changes with `dimensions.{name}.custom_image`, so it would run the default \
                 image of its version. Select the cases that use it with --case or a preset",
                case.name,
                dimensions.join(", "),
            );
        }
    }
    Ok(())
}

/// Refuses an `--add` value no selected combination expands to.
fn refuse_unmatched_adds(
    config: &RunConfig,
    added_used: &BTreeSet<&String>,
    added_selected: &BTreeSet<(&String, &String)>,
    matrix: bool,
) -> Result<()> {
    for (name, values) in &config.command_line.added {
        for value in values {
            if added_selected.contains(&(name, value)) {
                continue;
            }
            if !added_used.contains(name) {
                anyhow::bail!(
                    "--add {name}={value} selects nothing, because no case here uses '{name}'"
                );
            }
            let narrowed = if matrix {
                "every case using it narrows it to one value, with --set, the preset or its own \
                 'last'"
            } else {
                "each case here resolves to one combination"
            };
            anyhow::bail!(
                "--add {name}={value} selects nothing: an added value is used only where \
                 '{name}' expands, and {narrowed}. To use only {value}, give --add {name}={value} \
                 --set {name}={value}"
            );
        }
    }
    Ok(())
}

/// A case and its combinations for an `--image` dimension it selects.
type ImageCheck<'a> = (
    &'a String,
    &'a TestCase,
    Scenario,
    HashMap<String, yaml_serde::Value>,
    Vec<HashMap<String, yaml_serde::Value>>,
);

/// Versions and the cases selecting each, as `1.0.0 (smoke, upgrade), 2.0.0 (smoke)`.
fn selected<'a>(versions: impl Iterator<Item = (&'a String, &'a Vec<String>)>) -> String {
    versions
        .map(|(version, cases)| format!("{version} ({})", cases.join(", ")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether anything `case` applies or runs for `combination` changes when dimension `name` has no
/// custom image.
///
/// Rendered as `jig render` does, so with undetected cluster facts: a template that reads the image
/// only under a fact that is true on the cluster counts as not reading it.
fn renders_custom_image(
    config: &RunConfig,
    case: &TestCase,
    scenario: &Scenario,
    consts: &HashMap<String, yaml_serde::Value>,
    combination: &HashMap<String, yaml_serde::Value>,
    name: &str,
) -> Result<bool> {
    let render = |dimensions: &HashMap<String, yaml_serde::Value>| -> Result<String> {
        let mut out = String::new();
        crate::render::render(
            case,
            scenario,
            consts,
            dimensions,
            &config.dimensions,
            &CommandLineValues::default(),
            &mut out,
        )
        .with_context(|| {
            format!(
                "failed to render case '{}' to check that it uses --image {name}",
                case.name
            )
        })?;
        Ok(out)
    };
    let mut without = combination.clone();
    if let Some(yaml_serde::Value::Mapping(mapping)) = without.get_mut(name) {
        mapping.insert("custom_image".into(), yaml_serde::Value::Null);
    }
    Ok(render(combination)? != render(&without)?)
}
