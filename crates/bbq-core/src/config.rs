use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub consts: HashMap<String, String>,
    #[serde(default)]
    pub dimensions: HashMap<String, DimensionDef>,
    #[serde(default)]
    pub presets: HashMap<String, Preset>,
    #[serde(default)]
    pub default_preset: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    #[serde(default)]
    pub set: HashMap<String, String>,
    pub cases: Option<Vec<String>>,
    /// Expression applied to every dimension a case uses that `set:` does not name — `last`, or a
    /// literal value. Without it, unnamed dimensions expand across all their values.
    pub default: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DimensionDef {
    pub values: Vec<serde_yaml::Value>,
    pub default: serde_yaml::Value,
}

/// Merge preset set values with CLI overrides. CLI --set values take priority.
pub fn merge_preset_overrides(
    preset: &Preset,
    cli_overrides: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged = preset.set.clone();
    for (k, v) in cli_overrides {
        merged.insert(k.clone(), v.clone());
    }
    merged
}

impl<'de> Deserialize<'de> for DimensionDef {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(rename = "type")]
            dim_type: Option<String>,
            values: Option<Vec<serde_yaml::Value>>,
            default: Option<serde_yaml::Value>,
        }

        let raw = Raw::deserialize(deserializer)?;

        match raw.dim_type.as_deref() {
            Some("bool") => Ok(DimensionDef {
                values: vec![serde_yaml::Value::Bool(true), serde_yaml::Value::Bool(false)],
                default: serde_yaml::Value::Bool(false),
            }),
            Some("image") => {
                let values = raw.values.ok_or_else(|| {
                    serde::de::Error::custom("image dimension must have 'values'")
                })?;
                let default = raw.default.ok_or_else(|| {
                    serde::de::Error::custom("image dimension must have a 'default'")
                })?;
                Ok(DimensionDef {
                    values: values
                        .iter()
                        .map(parse_image_value)
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(serde::de::Error::custom)?,
                    default: parse_image_value(&default).map_err(serde::de::Error::custom)?,
                })
            }
            Some(other) => Err(serde::de::Error::custom(format!(
                "unknown dimension type: {other}, expected 'bool' or 'image'"
            ))),
            None => {
                let values = raw.values.ok_or_else(|| {
                    serde::de::Error::custom("dimension must have either 'type' or 'values'")
                })?;
                let default = raw.default.ok_or_else(|| {
                    serde::de::Error::custom(
                        "dimension must have a 'default' when using explicit values",
                    )
                })?;
                Ok(DimensionDef { values, default })
            }
        }
    }
}

impl Config {
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config file: {}", path.display()))?;
        let config: Config =
            serde_yaml::from_str(&content).context("failed to parse config file")?;
        config
            .validate()
            .with_context(|| format!("invalid config file: {}", path.display()))?;
        Ok(config)
    }

    /// A name used as both a const and a dimension is a silent false pass: templates reading
    /// `consts.<name>` ignore the dimension entirely, so every combination renders identically
    /// and all N runs pass without testing anything.
    pub fn validate(&self) -> Result<()> {
        for name in self.consts.keys() {
            if self.dimensions.contains_key(name) {
                anyhow::bail!(
                    "'{name}' is declared as both a const and a dimension — templates reading \
                     consts.{name} would ignore the dimension and every combination would be \
                     identical. Remove it from one of the two."
                );
            }
        }
        Ok(())
    }
}

/// Resolve "last" in override values to actual values from dimension definitions.
/// Non-"last" values are passed through unchanged.
pub fn resolve_overrides(
    definitions: &HashMap<String, DimensionDef>,
    raw_overrides: &HashMap<String, String>,
) -> Result<HashMap<String, String>> {
    let mut resolved = HashMap::new();
    for (name, value) in raw_overrides {
        if value == "last" {
            let def = definitions.get(name).ok_or_else(|| {
                anyhow::anyhow!("override references dimension '{name}' which is not defined")
            })?;
            let last = def.values.last().ok_or_else(|| {
                anyhow::anyhow!("dimension '{name}' has no values")
            })?;
            let last_str = match last {
                serde_yaml::Value::Bool(b) => b.to_string(),
                serde_yaml::Value::String(s) => s.clone(),
                mapping if mapping.is_mapping() => image_value_to_string(mapping)
                    .ok_or_else(|| anyhow::anyhow!("dimension '{name}' has a malformed value"))?,
                other => format!("{other:?}"),
            };
            resolved.insert(name.clone(), last_str);
        } else {
            resolved.insert(name.clone(), value.clone());
        }
    }
    Ok(resolved)
}

/// Fill in a preset's `default:` expression for every scenario dimension that is not explicitly
/// pinned, then let the explicit pins win.
///
/// This is beku's unnamed patch (`- expr: last`, no `name`), which pins every dimension of a test
/// at once. Its `smoke-latest` and `openshift` suites are exactly "pin everything to last, then
/// override these few", and bbq's `set:` map alone cannot express that — a map has no order, so
/// there is no "everything else" to apply a fallback to.
///
/// Not implemented, because no operator repo uses either: `expr: first`, and patches scoped to a
/// single test via `test:`.
pub fn apply_preset_default(
    definitions: &HashMap<String, DimensionDef>,
    scenario_dims: &[String],
    explicit_pins: &HashMap<String, String>,
    default_expr: Option<&str>,
) -> Result<HashMap<String, String>> {
    let Some(expr) = default_expr else {
        return Ok(explicit_pins.clone());
    };

    let unpinned: HashMap<String, String> = scenario_dims
        .iter()
        .filter(|name| !explicit_pins.contains_key(*name))
        .map(|name| (name.clone(), expr.to_string()))
        .collect();

    let mut pins = resolve_overrides(definitions, &unpinned)?;
    pins.extend(explicit_pins.clone());
    Ok(pins)
}

pub fn resolve_dimensions(
    definitions: &HashMap<String, DimensionDef>,
    scenario_dims: &[String],
    overrides: &HashMap<String, String>,
) -> Result<HashMap<String, serde_yaml::Value>> {
    let mut resolved = HashMap::new();
    for name in scenario_dims {
        let def = definitions.get(name).ok_or_else(|| {
            anyhow::anyhow!("scenario references dimension '{name}' which is not defined in config")
        })?;

        let value = if let Some(override_str) = overrides.get(name) {
            parse_dimension_value(def, override_str)?
        } else {
            def.default.clone()
        };

        resolved.insert(name.clone(), value);
    }
    Ok(resolved)
}

/// Parse `"3.9.4"` or `"3.9.4,oci.stackable.tech/sdp/zookeeper:..."` into a structured value.
///
/// The comma syntax is what `test-definition.yaml` already declares, so operator repos migrate by
/// copying their values across. Splitting it here is what removes the
/// `find(",")` / `split(',')[0]` / `split(',')[1]` boilerplate from every product manifest.
fn parse_image_value(value: &serde_yaml::Value) -> Result<serde_yaml::Value> {
    let raw = value.as_str().ok_or_else(|| {
        anyhow::anyhow!("image dimension values must be strings, got: {value:?}")
    })?;

    let (version, custom_image) = match raw.split_once(',') {
        Some((version, image)) => (version.trim(), Some(image.trim())),
        None => (raw.trim(), None),
    };

    if version.is_empty() {
        anyhow::bail!("image dimension value '{raw}' has an empty product version");
    }
    if custom_image.is_some_and(str::is_empty) {
        anyhow::bail!("image dimension value '{raw}' has a comma but no custom image");
    }

    let mut mapping = serde_yaml::Mapping::new();
    mapping.insert("version".into(), version.into());
    mapping.insert(
        "custom_image".into(),
        match custom_image {
            // Always present so templates can test it without a defined-check.
            None => serde_yaml::Value::Null,
            Some(image) => image.into(),
        },
    );
    Ok(serde_yaml::Value::Mapping(mapping))
}

/// The `version[,custom_image]` string a structured image value came from, so pins round-trip.
fn image_value_to_string(value: &serde_yaml::Value) -> Option<String> {
    let version = value.get("version")?.as_str()?;
    match value.get("custom_image").and_then(|v| v.as_str()) {
        Some(image) => Some(format!("{version},{image}")),
        None => Some(version.to_string()),
    }
}

pub(crate) fn parse_dimension_value(def: &DimensionDef, value_str: &str) -> Result<serde_yaml::Value> {
    if def.values.iter().any(|v| v.is_mapping()) {
        let requested = parse_image_value(&serde_yaml::Value::String(value_str.to_string()))?;
        // Pinning by bare version adopts the declared entry, so its custom image is not lost.
        if requested.get("custom_image").is_some_and(|v| v.is_null()) {
            let wanted = requested.get("version");
            if let Some(declared) = def.values.iter().find(|v| v.get("version") == wanted) {
                return Ok(declared.clone());
            }
        }
        return Ok(requested);
    }

    let is_bool = def.values.iter().any(|v| v.is_bool());
    if is_bool {
        match value_str {
            "true" => Ok(serde_yaml::Value::Bool(true)),
            "false" => Ok(serde_yaml::Value::Bool(false)),
            other => anyhow::bail!(
                "invalid value '{other}' for bool dimension, expected 'true' or 'false'"
            ),
        }
    } else {
        Ok(serde_yaml::Value::String(value_str.to_string()))
    }
}

pub fn expand_matrix(
    definitions: &HashMap<String, DimensionDef>,
    scenario_dims: &[String],
) -> Result<Vec<HashMap<String, serde_yaml::Value>>> {
    if scenario_dims.is_empty() {
        return Ok(vec![HashMap::new()]);
    }

    let mut axes: Vec<(&str, &Vec<serde_yaml::Value>)> = Vec::new();
    for name in scenario_dims {
        let def = definitions.get(name).ok_or_else(|| {
            anyhow::anyhow!("scenario references dimension '{name}' which is not defined in config")
        })?;
        axes.push((name, &def.values));
    }

    let mut combos = vec![HashMap::new()];
    for (name, values) in axes {
        let mut new_combos = Vec::new();
        for combo in &combos {
            for value in values.iter() {
                let mut new_combo = combo.clone();
                new_combo.insert(name.to_string(), value.clone());
                new_combos.push(new_combo);
            }
        }
        combos = new_combos;
    }

    Ok(combos)
}

/// Expand the matrix, but pin certain dimensions to specific values.
/// Pinned dimensions are validated: the value must exist in the dimension's values list.
/// Unpinned dimensions expand to all their values.
pub fn expand_matrix_with_pins(
    definitions: &HashMap<String, DimensionDef>,
    scenario_dims: &[String],
    pins: &HashMap<String, String>,
) -> Result<Vec<HashMap<String, serde_yaml::Value>>> {
    if scenario_dims.is_empty() {
        return Ok(vec![HashMap::new()]);
    }

    let mut combos = vec![HashMap::new()];
    for name in scenario_dims {
        let def = definitions.get(name).ok_or_else(|| {
            anyhow::anyhow!("scenario references dimension '{name}' which is not defined in config")
        })?;

        let values = if let Some(pin_str) = pins.get(name) {
            let pinned = parse_dimension_value(def, pin_str)?;
            if !def.values.contains(&pinned) {
                anyhow::bail!(
                    "pinned value '{pin_str}' for dimension '{name}' is not in the allowed values: {:?}",
                    def.values
                );
            }
            vec![pinned]
        } else {
            def.values.clone()
        };

        let mut new_combos = Vec::new();
        for combo in &combos {
            for value in &values {
                let mut new_combo = combo.clone();
                new_combo.insert(name.to_string(), value.clone());
                new_combos.push(new_combo);
            }
        }
        combos = new_combos;
    }

    Ok(combos)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    #[serde(default)]
    pub dimensions: Vec<String>,
    pub tasks: Vec<Task>,
}

impl Scenario {
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read scenario file: {}", path.display()))?;
        let scenario: Scenario =
            serde_yaml::from_str(&content).context("failed to parse scenario file")?;
        Ok(scenario)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_optional_duration")]
    pub timeout: Option<Duration>,
    pub steps: Vec<Step>,
    #[serde(rename = "if")]
    pub if_condition: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Step {
    /// Apply manifests and poll any co-located assertions.
    Manifests(ManifestsStep),
    /// Run a command once. Exit 0 passes.
    Run(RunStep),
    /// Run a command until it exits 0 or the deadline passes.
    Assert(AssertStep),
}

#[derive(Debug, Clone)]
pub struct ManifestsStep {
    pub path: String,
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct RunStep {
    pub command: String,
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct AssertStep {
    pub command: String,
    pub timeout: Option<Duration>,
}

impl Step {
    /// Per-step timeout override. The task deadline still applies: a step never outlives its task.
    pub fn timeout(&self) -> Option<Duration> {
        match self {
            Step::Manifests(step) => step.timeout,
            Step::Run(step) => step.timeout,
            Step::Assert(step) => step.timeout,
        }
    }
}

impl<'de> Deserialize<'de> for Step {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawStep {
            manifests: Option<String>,
            run: Option<String>,
            assert: Option<String>,
            #[serde(default, deserialize_with = "deserialize_optional_duration")]
            timeout: Option<Duration>,
        }

        let raw = RawStep::deserialize(deserializer)?;
        let timeout = raw.timeout;

        match (raw.manifests, raw.run, raw.assert) {
            (Some(path), None, None) => Ok(Step::Manifests(ManifestsStep { path, timeout })),
            (None, Some(command), None) => Ok(Step::Run(RunStep { command, timeout })),
            (None, None, Some(command)) => Ok(Step::Assert(AssertStep { command, timeout })),
            _ => Err(serde::de::Error::custom(
                "a step must have exactly one of 'manifests', 'run' or 'assert'",
            )),
        }
    }
}

fn deserialize_optional_duration<'de, D>(deserializer: D) -> Result<Option<Duration>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt: Option<String> = Option::deserialize(deserializer)?;
    match opt {
        None => Ok(None),
        Some(s) => parse_duration(&s)
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let mut total_secs: u64 = 0;
    let mut current_num = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            current_num.push(c);
        } else {
            let n: u64 = current_num
                .parse()
                .map_err(|_| format!("invalid duration: {s}"))?;
            current_num.clear();
            match c {
                'h' => total_secs += n * 3600,
                'm' => total_secs += n * 60,
                's' => total_secs += n,
                _ => return Err(format!("unknown duration unit: {c}")),
            }
        }
    }
    if !current_num.is_empty() {
        return Err(format!("trailing number without unit in duration: {s}"));
    }
    Ok(Duration::from_secs(total_secs))
}

#[derive(Debug)]
pub struct TestCase {
    pub name: String,
    pub dir: std::path::PathBuf,
    pub scenario_file: std::path::PathBuf,
}

pub fn discover_test_cases(test_dir: &Path) -> Result<Vec<TestCase>> {
    let mut cases = Vec::new();
    for entry in std::fs::read_dir(test_dir)
        .with_context(|| format!("failed to read test directory: {}", test_dir.display()))?
    {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let scenario_file = entry.path().join(format!("{name}.yaml"));
        if scenario_file.exists() {
            cases.push(TestCase {
                name,
                dir: entry.path(),
                scenario_file,
            });
        }
    }
    cases.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(cases)
}

pub fn parse_duration_str(s: &str) -> Result<Duration> {
    parse_duration(s).map_err(|e| anyhow::anyhow!(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_duration_seconds() {
        assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
    }

    #[test]
    fn test_parse_duration_minutes() {
        assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
    }

    #[test]
    fn test_parse_duration_combined() {
        assert_eq!(parse_duration("1h30m").unwrap(), Duration::from_secs(5400));
    }
}
