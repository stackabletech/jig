//! What a run will actually do, worked out before it does any of it.
//!
//! Two callers want the same answer: `jig list cases --expanded` lists the combinations, and a run
//! expands them on its way past. Computed in one place so they cannot disagree, and so the *count*
//! is printable — without it, the only way to learn what a change costs in CI time is to spend it.
//!
//! Everything here is derived from `expand_matrix_with_pins`, which the run itself uses, so the
//! plan cannot disagree with what happens next.

use std::collections::HashMap;

use anyhow::{Context, Result};

use crate::{
    config::{
        Config, Scenario, TestCase, apply_preset_default, expand_matrix_with_pins,
        resolve_dimensions,
    },
    matrix_runner::dimension_pairs,
};

/// One combination, as the dimension values that identify it.
///
/// Formatted here rather than carried as raw YAML because every consumer wants the same string, and
/// the two that formatted it separately had already drifted — one printed `487`, the other
/// `Mapping {"version": String("487"), "custom_image": Null}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Combination {
    pub dimensions: Vec<(String, String)>,
    /// True for the combination a plain `jig run` would pick for this case.
    pub is_default: bool,
}

impl Combination {
    /// `trino_version=481,use_internal_tls=false`, or `(no dimensions)` for a case that declares
    /// none — which is a real and unremarkable case, not an error.
    ///
    /// Comma-separated rather than space-separated so the line is exactly what `--set` takes: the
    /// whole combination pastes after `--set` in one go, with no shell quoting and nothing to
    /// transform. That is the entire reason a listing is worth reading.
    pub fn label(&self) -> String {
        if self.dimensions.is_empty() {
            return "(no dimensions)".to_string();
        }
        self.dimensions
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join(",")
    }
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

    /// `6 cases, 13 combinations`, singularised, for the startup block.
    ///
    /// Printed on every run rather than only large ones: the question it answers is "did my
    /// `--set` narrow anything", and that is exactly as worth answering when the answer is one.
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
/// `matrix` mirrors the run's own decision: without it a case contributes the single combination a
/// plain `jig run` would pick, so the plan is not a different question from what happens.
pub fn plan(
    config: &Config,
    cases: &[TestCase],
    overrides: &HashMap<String, String>,
    preset_default: Option<&str>,
    matrix: bool,
) -> Result<Plan> {
    let mut planned = Vec::new();

    for case in cases {
        let scenario = Scenario::from_file(&case.scenario_file)
            .with_context(|| format!("failed to plan case '{}'", case.name))?;

        let default = resolve_dimensions(&config.dimensions, &scenario.dimensions, overrides)?;

        let expanded = if matrix {
            let pins = apply_preset_default(
                &config.dimensions,
                &scenario.dimensions,
                overrides,
                preset_default,
            )?;
            expand_matrix_with_pins(&config.dimensions, &scenario.dimensions, &pins)?
        } else {
            vec![default.clone()]
        };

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

    Ok(Plan { cases: planned })
}
