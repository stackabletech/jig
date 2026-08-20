//! Reading `jig.yaml` and a case's scenario file, and resolving what one run of a case means.
//!
//! Dimension resolution is the substantial part: a value comes from a `--set`, else the case's own
//! selector, else the dimension's default, and an `image` dimension is two fields rather than one
//! packed string.
use std::{collections::HashMap, path::Path, time::Duration};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Data the templates read. `Value` rather than `String` because a const is as likely to be a
    /// table as a scalar — see `Scenario::consts`, which shares this namespace.
    #[serde(default)]
    pub consts: HashMap<String, serde_yaml::Value>,

    /// What the suite varies. A case declares which of these it uses; one it does not name does not
    /// expand it.
    #[serde(default)]
    pub dimensions: HashMap<String, DimensionDef>,

    /// Named ways to run the suite, each pinning dimensions and optionally narrowing to some cases.
    #[serde(default)]
    pub presets: HashMap<String, Preset>,

    /// The preset to use when `--preset` is absent. Pins dimensions; does not turn a plain run into a
    /// matrix run.
    #[serde(default)]
    pub default_preset: Option<String>,

    /// What goes on the namespace jig generates, beyond its own provenance labels.
    #[serde(default)]
    pub namespace: NamespaceConfig,
}

/// What jig puts on the namespace it generates, beyond its own provenance labels.
///
/// Only labels, because that is what the concrete need is: twelve cases across two operator repos
/// each open with a `kubectl patch` adding `pod-security.kubernetes.io/enforce: privileged` on
/// OpenShift. Declaring it here deletes all twelve without jig deciding anything — a case wanting
/// `baseline` writes `baseline`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamespaceConfig {
    /// Applied in declaration order, before any task runs.
    #[serde(default)]
    pub labels: Vec<NamespaceLabel>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamespaceLabel {
    /// The label key, used as written. jig does not validate it; a key the API server rejects is the
    /// API server's error to report.
    pub name: String,
    /// Rendered like every other string in a jig config, so a label can read a dimension. A label
    /// that silently was not templated would be the surprise.
    pub value: String,
    /// The same expression language as a task's `if:` — cluster facts and dimensions. Absent means
    /// unconditional.
    #[serde(rename = "if")]
    pub if_condition: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    /// Dimensions pinned to a value, or to `last`. What this does not name expands across all its
    /// values unless `default` says otherwise.
    #[serde(default)]
    pub set: HashMap<String, String>,

    /// Only these cases run. `None` means every case in the directory.
    pub cases: Option<Vec<String>>,
    /// Expression applied to every dimension a case uses that `set:` does not name — `last`, or a
    /// literal value. Without it, unnamed dimensions expand across all their values.
    pub default: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DimensionDef {
    /// Every value this dimension can take, in the order declared — which is what `last` selects
    /// from, positionally rather than by comparing versions.
    pub values: Vec<serde_yaml::Value>,

    /// The value a plain run uses. Normalised to the same shape as an entry in `values`, so the two
    /// can be compared.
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

        let def = match raw.dim_type.as_deref() {
            Some("bool") => {
                if raw.values.is_some() {
                    return Err(serde::de::Error::custom(
                        "a bool dimension's values are true and false, so 'values' cannot be set \
                         — drop 'type: bool' and declare 'values' and 'default' explicitly",
                    ));
                }
                let default = match raw.default {
                    None => serde_yaml::Value::Bool(false),
                    Some(serde_yaml::Value::Bool(declared)) => serde_yaml::Value::Bool(declared),
                    Some(_) => {
                        return Err(serde::de::Error::custom(
                            "a bool dimension's 'default' must be true or false",
                        ));
                    }
                };
                Self {
                    values: vec![
                        serde_yaml::Value::Bool(true),
                        serde_yaml::Value::Bool(false),
                    ],
                    default,
                }
            }
            Some("image") => {
                let values = raw.values.ok_or_else(|| {
                    serde::de::Error::custom("image dimension must have 'values'")
                })?;
                let default = raw.default.ok_or_else(|| {
                    serde::de::Error::custom("image dimension must have a 'default'")
                })?;
                let values = values
                    .iter()
                    .map(parse_image_value)
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(serde::de::Error::custom)?;
                let default = parse_image_value(&default).map_err(serde::de::Error::custom)?;
                // An image default names a version; the declared entry supplies its custom image.
                // Resolving it here is what makes `default: "3.9.5"` and `--set x=3.9.5` the same
                // combination rather than two that differ by a null custom_image.
                let default =
                    resolve_image_default(&values, &default).map_err(serde::de::Error::custom)?;
                Self { values, default }
            }
            Some(other) => {
                return Err(serde::de::Error::custom(format!(
                    "unknown dimension type: {other}, expected 'bool' or 'image'"
                )));
            }
            None => {
                let values = raw.values.ok_or_else(|| {
                    serde::de::Error::custom("dimension must have either 'type' or 'values'")
                })?;
                let default = raw.default.ok_or_else(|| {
                    serde::de::Error::custom(
                        "dimension must have a 'default' when using explicit values",
                    )
                })?;
                for value in values.iter().chain(std::iter::once(&default)) {
                    check_plain_value(value).map_err(serde::de::Error::custom)?;
                }
                Self { values, default }
            }
        };

        // A default outside `values` is the one combination a plain run tests and the matrix never
        // covers, so `jig run` and `jig run --all` disagree about what the suite is.
        if !def.values.contains(&def.default) {
            return Err(serde::de::Error::custom(format!(
                "the default is not one of the declared values: {}",
                declared_values(&def.values)
            )));
        }

        Ok(def)
    }
}

/// Rejects a plain dimension value that YAML has already reshaped, or that belongs to an image
/// dimension.
///
/// `values: [3.9, 3.10]` unquoted are numbers, and YAML reads `3.10` as `3.1` — so the dimension
/// silently tests a version that is not the one written down.
fn check_plain_value(value: &serde_yaml::Value) -> std::result::Result<(), String> {
    match value {
        serde_yaml::Value::String(_) | serde_yaml::Value::Bool(_) => Ok(()),
        serde_yaml::Value::Number(number) => Err(format!(
            "dimension values must be strings or true/false, and {number} is a number — quote it, \
             or YAML reads a version like 3.10 as 3.1"
        )),
        serde_yaml::Value::Mapping(_) => Err(
            "a dimension whose values are mappings is an image dimension — declare 'type: image'"
                .to_string(),
        ),
        serde_yaml::Value::Null => {
            Err("dimension values must be strings or true/false, and this one is null".to_string())
        }
        serde_yaml::Value::Sequence(_) => Err(
            "dimension values must be strings or true/false, and this one is a list".to_string(),
        ),
        serde_yaml::Value::Tagged(tagged) => Err(format!(
            "dimension values must be strings or true/false, and this one carries the tag {}",
            tagged.tag
        )),
    }
}

/// Returns the declared image entry whose version the default names.
fn resolve_image_default(
    values: &[serde_yaml::Value],
    default: &serde_yaml::Value,
) -> std::result::Result<serde_yaml::Value, String> {
    let wanted = default.get("version").and_then(|version| version.as_str());
    let Some(wanted) = wanted else {
        return Err("the default image value has no version".to_string());
    };

    let matching = values
        .iter()
        .find(|value| value.get("version").and_then(|v| v.as_str()) == Some(wanted));

    match matching {
        Some(declared) => Ok(declared.clone()),
        None => Err(format!(
            "the default names version '{wanted}', which is not one of the declared values: {}",
            declared_values(values)
        )),
    }
}

/// Renders a dimension's declared values for an error message, in the form `--set` accepts them.
fn declared_values(values: &[serde_yaml::Value]) -> String {
    let rendered: Vec<String> = values.iter().filter_map(pin_string).collect();
    rendered.join(", ")
}

/// Returns the string that pins this value with `--set`, or `None` for a value that cannot be
/// named on the command line.
///
/// An image value is pinned by version alone, since there is no packed string form that carries
/// its custom image.
pub fn pin_string(value: &serde_yaml::Value) -> Option<String> {
    match value {
        serde_yaml::Value::Bool(pinned) => Some(pinned.to_string()),
        serde_yaml::Value::String(pinned) => Some(pinned.clone()),
        mapping if mapping.is_mapping() => mapping
            .get("version")
            .and_then(|version| version.as_str())
            .map(ToString::to_string),
        _ => None,
    }
}

impl Config {
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config file: {}", path.display()))?;
        let config: Self = serde_yaml::from_str(&content).context("failed to parse config file")?;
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

/// Resolves every override against the declared dimensions, expanding `last` to the value it
/// names and passing anything else through unchanged.
///
/// An override naming no declared dimension is an error rather than a no-op. A typo'd `--set` key
/// would otherwise select nothing and still report a pass — and since `jig list cases --expanded`
/// advertises its lines as paste-able after `--set`, a renamed dimension turns every stale paste
/// in a CI job or a runbook into a run of something else.
pub fn resolve_overrides(
    definitions: &HashMap<String, DimensionDef>,
    raw_overrides: &HashMap<String, String>,
) -> Result<HashMap<String, String>> {
    let mut resolved = HashMap::new();
    for (name, value) in raw_overrides {
        let def = definitions.get(name).ok_or_else(|| {
            let mut declared: Vec<&str> = definitions.keys().map(String::as_str).collect();
            declared.sort_unstable();
            anyhow::anyhow!(
                "'{name}' is not a dimension declared in jig.yaml, so setting it would select \
                 nothing. Declared dimensions: {}",
                declared.join(", ")
            )
        })?;

        if value == "last" {
            let last = def
                .values
                .last()
                .ok_or_else(|| anyhow::anyhow!("dimension '{name}' has no values"))?;
            let last_str = pin_string(last).ok_or_else(|| {
                anyhow::anyhow!("the last value of dimension '{name}' cannot be named with --set")
            })?;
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
/// override these few", and jig's `set:` map alone cannot express that — a map has no order, so
/// there is no "everything else" to apply a fallback to.
///
/// Not implemented, because no operator repo uses either: `expr: first`, and patches scoped to a
/// single test via `test:`.
pub fn apply_preset_default(
    definitions: &HashMap<String, DimensionDef>,
    scenario_dims: &[ScenarioDimension],
    explicit_pins: &HashMap<String, String>,
    default_expr: Option<&str>,
) -> Result<HashMap<String, String>> {
    let Some(expr) = default_expr else {
        return Ok(explicit_pins.clone());
    };

    // A preset `default:` fills in every dimension the run did not pin, including ones a case
    // narrowed itself — the preset is the outer scope and says what the whole run is about.
    let unpinned: HashMap<String, String> = scenario_dims
        .iter()
        .map(|dim| &dim.name)
        .filter(|name| !explicit_pins.contains_key(*name))
        .map(|name| (name.clone(), expr.to_string()))
        .collect();

    let mut pins = resolve_overrides(definitions, &unpinned)?;
    pins.extend(explicit_pins.clone());
    Ok(pins)
}

pub fn resolve_dimensions(
    definitions: &HashMap<String, DimensionDef>,
    scenario_dims: &[ScenarioDimension],
    overrides: &HashMap<String, String>,
) -> Result<HashMap<String, serde_yaml::Value>> {
    let mut resolved = HashMap::new();
    for dim in scenario_dims {
        let name = &dim.name;
        let def = definitions.get(name).ok_or_else(|| {
            anyhow::anyhow!("scenario references dimension '{name}' which is not defined in config")
        })?;

        // Explicit override, then the case's own selector, then the dimension's default. A case that
        // asked for "the newest" should get it on a plain run too, not the declared default.
        let value = match (overrides.get(name), dim.selector.as_deref()) {
            (Some(override_str), _) => parse_dimension_value(name, def, override_str)?,
            (None, Some(selector)) => resolve_selector(name, def, selector)?,
            (None, None) => def.default.clone(),
        };

        resolved.insert(name.clone(), value);
    }
    Ok(resolved)
}

/// Normalise an image dimension value.
///
/// Two accepted forms — a bare version, or a version with a custom image:
///
/// ```yaml
/// values:
///   - "3.9.4"
///   - version: "3.9.5"
///     custom_image: "oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev"
/// ```
///
/// kuttl packed both into one comma-separated string, which is why every product manifest carried
/// a `find(",")` / `split(',')` dance. That syntax is rejected rather than supported.
fn parse_image_value(value: &serde_yaml::Value) -> Result<serde_yaml::Value> {
    let (version, custom_image) = match value {
        serde_yaml::Value::String(version) => {
            if version.contains(',') {
                anyhow::bail!(
                    "image value '{version}' looks like the packed 'version,image' syntax. \
                     jig does not use it — write `version:` and `custom_image:` instead"
                );
            }
            (version.trim().to_string(), None)
        }
        serde_yaml::Value::Mapping(mapping) => {
            for key in mapping.keys().filter_map(|k| k.as_str()) {
                if key != "version" && key != "custom_image" {
                    anyhow::bail!(
                        "unknown key '{key}' in image value, expected 'version' or 'custom_image'"
                    );
                }
            }
            let version = value
                .get("version")
                .and_then(|v| v.as_str())
                .context("image value is missing 'version'")?
                .trim()
                .to_string();
            let custom_image = value
                .get("custom_image")
                .and_then(|v| v.as_str())
                .map(|image| image.trim().to_string());
            (version, custom_image)
        }
        other => anyhow::bail!(
            "image value must be a version string or a version/custom_image mapping, got: {other:?}"
        ),
    };

    if version.is_empty() {
        anyhow::bail!("image value has an empty version");
    }
    if custom_image.as_deref().is_some_and(str::is_empty) {
        anyhow::bail!("image value for version '{version}' has an empty custom_image");
    }

    let mut mapping = serde_yaml::Mapping::new();
    mapping.insert("version".into(), version.into());
    mapping.insert(
        "custom_image".into(),
        // Always present so templates can test it without a defined-check.
        custom_image.map_or(serde_yaml::Value::Null, Into::into),
    );
    Ok(serde_yaml::Value::Mapping(mapping))
}

pub(crate) fn parse_dimension_value(
    name: &str,
    def: &DimensionDef,
    value_str: &str,
) -> Result<serde_yaml::Value> {
    // Image dimensions are pinned by version alone; the declared entry supplies its custom image.
    if def.values.iter().any(serde_yaml::Value::is_mapping) {
        let wanted = value_str.trim();
        let matching: Vec<&serde_yaml::Value> = def
            .values
            .iter()
            .filter(|v| v.get("version").and_then(|x| x.as_str()) == Some(wanted))
            .collect();

        return match matching.as_slice() {
            [single] => Ok((*single).clone()),
            [] if wanted.contains(',') => anyhow::bail!(
                "'{wanted}' looks like the packed 'version,image' syntax. jig pins image \
                 dimensions by version alone; declare the custom image in the config instead"
            ),
            [] => {
                let declared: Vec<&str> = def
                    .values
                    .iter()
                    .filter_map(|v| v.get("version").and_then(|x| x.as_str()))
                    .collect();
                anyhow::bail!(
                    "dimension '{name}' has no value with version '{wanted}', declared: {declared:?}"
                )
            }
            _ => anyhow::bail!(
                "dimension '{name}' declares version '{wanted}' more than once, so pinning it is \
                 ambiguous"
            ),
        };
    }

    let is_bool = def.values.iter().any(serde_yaml::Value::is_bool);
    if is_bool {
        match value_str {
            "true" => Ok(serde_yaml::Value::Bool(true)),
            "false" => Ok(serde_yaml::Value::Bool(false)),
            other => anyhow::bail!(
                "'{other}' is not a value for bool dimension '{name}', expected 'true' or 'false'"
            ),
        }
    } else {
        // The image and bool branches above both select from `values`, so this is the only branch
        // that can invent one. Checking here rather than in the callers is what keeps the matrix
        // and single-case paths agreeing about which values exist.
        let value = serde_yaml::Value::String(value_str.to_string());
        if !def.values.contains(&value) {
            anyhow::bail!(
                "'{value_str}' is not one of the values declared for dimension '{name}': {}",
                declared_values(&def.values)
            );
        }
        Ok(value)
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
            for value in values {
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
    scenario_dims: &[ScenarioDimension],
    pins: &HashMap<String, String>,
) -> Result<Vec<HashMap<String, serde_yaml::Value>>> {
    if scenario_dims.is_empty() {
        return Ok(vec![HashMap::new()]);
    }

    let mut combos = vec![HashMap::new()];
    for dim in scenario_dims {
        let name = &dim.name;
        let def = definitions.get(name).ok_or_else(|| {
            anyhow::anyhow!("scenario references dimension '{name}' which is not defined in config")
        })?;

        // A pin from the run wins over the case's selector: whoever is running is being more specific
        // than the case was, and a case asking for "one version" is still satisfied by an older one.
        let values = match (pins.get(name), dim.selector.as_deref()) {
            // `parse_dimension_value` rejects a value this dimension does not declare, on this
            // path and the single-case one alike.
            (Some(pin_str), _) => vec![parse_dimension_value(name, def, pin_str)?],
            (None, Some(selector)) => vec![resolve_selector(name, def, selector)?],
            (None, None) => def.values.clone(),
        };

        let mut new_combos = Vec::new();
        for combo in &combos {
            for value in &values {
                let mut new_combo = combo.clone();
                new_combo.insert(name.clone(), value.clone());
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
    pub dimensions: Vec<ScenarioDimension>,
    /// Data this case's templates read, in the same `consts.` namespace as `jig.yaml`'s.
    ///
    /// Exists because several cases are built around a **table** — four rolegroups against the
    /// resources the operator should compute for each, four pods against the log attribution each
    /// should report — and that table had nowhere to live. Written out per document it appears
    /// three or four times across manifests, assertions and a shell script, with nothing keeping
    /// the copies in step; a number changed in one of them is a test that passes while asserting
    /// something else.
    ///
    /// Case-scoped rather than global because a table is about one case. Tera can iterate it
    /// (`{% for row in consts.rolegroups %}`) from anywhere the renderer reaches, which includes
    /// `run:` steps — the part a manifest-only mechanism could not have covered.
    #[serde(default)]
    pub consts: HashMap<String, serde_yaml::Value>,
    pub tasks: Vec<Task>,
}

/// The `consts` a case's templates see: `jig.yaml`'s, plus the case's own.
///
/// A name in both is an error rather than one shadowing the other. A case quietly overriding a
/// global would make a template's meaning depend on a file the reader is not looking at, which is
/// the same failure the const/dimension collision check exists to prevent.
pub fn merge_consts(
    config: &HashMap<String, serde_yaml::Value>,
    scenario: &HashMap<String, serde_yaml::Value>,
    dimensions: &HashMap<String, DimensionDef>,
) -> Result<HashMap<String, serde_yaml::Value>> {
    let mut merged = config.clone();
    for (name, value) in scenario {
        if config.contains_key(name) {
            anyhow::bail!(
                "'{name}' is declared as a const in both jig.yaml and this case — remove one,                  rather than leaving which wins to the reader"
            );
        }
        if dimensions.contains_key(name) {
            anyhow::bail!(
                "'{name}' is declared as both a case const and a dimension — templates reading                  consts.{name} would ignore the dimension and every combination would be                  identical. Remove it from one of the two."
            );
        }
        merged.insert(name.clone(), value.clone());
    }
    Ok(merged)
}

/// One entry in a case's `dimensions:` list, either a bare name or a name with a selector:
///
/// ```yaml
/// dimensions:
///   - zookeeper_version: last   # this case only needs the newest version
///   - openshift                 # every value
/// ```
///
/// The selector exists so the *case* can narrow a dimension the config declares once. Upstream needs
/// two dimensions for this — `zookeeper` and `zookeeper-latest` — because beku has no way to say it,
/// which puts the newest version in two places that must be bumped together and silently freezes the
/// "latest" cases when one is forgotten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioDimension {
    pub name: String,
    /// `None` takes every value the dimension declares. Currently only `last` is understood.
    pub selector: Option<String>,
}

impl From<&str> for ScenarioDimension {
    fn from(name: &str) -> Self {
        Self {
            name: name.to_string(),
            selector: None,
        }
    }
}

impl<'de> Deserialize<'de> for ScenarioDimension {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_yaml::Value::deserialize(deserializer)?;

        if let Some(name) = value.as_str() {
            return Ok(Self::from(name));
        }

        let mapping = value.as_mapping().ok_or_else(|| {
            serde::de::Error::custom(
                "a dimension entry must be a name, or a name with a selector like \
                 '- zookeeper_version: last'",
            )
        })?;

        // One key, or there is no way to tell which name the selector belongs to.
        if mapping.len() != 1 {
            return Err(serde::de::Error::custom(
                "a dimension entry with a selector must have exactly one key, e.g. \
                 '- zookeeper_version: last'",
            ));
        }

        let (name, selector) = mapping
            .iter()
            .next()
            .expect("the length must be in range, as checked above");
        let name = name
            .as_str()
            .ok_or_else(|| serde::de::Error::custom("a dimension name must be a string"))?;
        let selector = selector.as_str().ok_or_else(|| {
            serde::de::Error::custom(format!(
                "the selector for dimension '{name}' must be a string, got {selector:?}"
            ))
        })?;

        Ok(Self {
            name: name.to_string(),
            selector: Some(selector.to_string()),
        })
    }
}

/// The value a case-scoped selector narrows a dimension to.
///
/// Unknown selectors are an error rather than a silent "take everything", for the same reason a
/// near-miss `$jig/` directive is: a case would quietly test more than it says it does, and the run
/// would look fine.
fn resolve_selector(name: &str, def: &DimensionDef, selector: &str) -> Result<serde_yaml::Value> {
    match selector {
        "last" => def
            .values
            .last()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("dimension '{name}' has no values")),
        other => anyhow::bail!(
            "unknown selector '{other}' on dimension '{name}' — supported selectors are: last"
        ),
    }
}

impl Scenario {
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read scenario file: {}", path.display()))?;
        let scenario: Self =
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
    /// Values read out of the live cluster before this task's steps run, available to them as
    /// `{{ vars.<name> }}`.
    #[serde(default)]
    pub vars: HashMap<String, VarBinding>,
}

/// One `vars:` entry: a field of one live resource.
///
/// Declared per *task* rather than per scenario because re-reading is usually the correct thing.
/// `cluster-operation` needs the same discovery address before and after a restart, and between
/// those two points the pod was destroyed and recreated — a value cached from the first read would
/// be a claim about a cluster that no longer exists.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VarBinding {
    /// Required, as it is on an assertion document. Resolving a bare `kind` the way kubectl does
    /// means searching every API group, and one line of flow-style YAML is not worth that.
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    pub kind: String,
    pub name: String,
    /// Dotted path into the resource, in the syntax jig's diffs already print: quote a segment
    /// containing a dot, index an array with `[n]`. So `data."zoo.cfg"` and
    /// `status.ingressAddresses[0].address`.
    pub field: String,
}

#[derive(Debug, Clone)]
pub enum Step {
    /// Apply manifests and poll any co-located assertions.
    Manifests(ManifestsStep),
    /// Run a command once. Exit 0 passes.
    Run(RunStep),
    /// Run a command until it exits 0 or the deadline passes.
    Assert(AssertStep),
    /// Install a helm chart into the test namespace.
    Helm(HelmStep),
    /// Change fields on an object that already exists.
    Patch(PatchStep),
}

/// A partial object, sent as a JSON merge patch (RFC 7386).
///
/// The document is both the target and the change: `apiVersion`, `kind` and `metadata.name` say
/// what to patch, everything else is what to set. That is the same shape as a manifest and as an
/// assertion, so a reader who can read one can read this. The alternative — a kubectl-style
/// `resource: trinocluster/trino` beside a separate patch body — is shorter to type and a third
/// way of naming an object.
///
/// Merge-patch semantics, which are worth knowing before writing one: a `null` deletes the field,
/// and an array is replaced whole rather than merged. Strategic merge patch is not an option for
/// custom resources — it needs `patchStrategy` metadata that CRDs do not carry.
#[derive(Debug, Clone)]
pub struct PatchStep {
    /// Held unrendered. Scenario files are parsed as YAML before anything templates them, so
    /// `{{ namespace }}` in here is still a literal at this point.
    pub body: serde_yaml::Value,
    pub timeout: Option<Duration>,
}

impl PatchStep {
    /// `Kind/name` for output, best-effort: the body is unrendered and unvalidated here, and a
    /// label is not the place to discover that.
    pub fn target(&self) -> String {
        let field = |key: &str| {
            self.body
                .get(key)
                .and_then(|value| value.as_str())
                .unwrap_or("?")
        };
        let name = self
            .body
            .get("metadata")
            .and_then(|metadata| metadata.get("name"))
            .and_then(|name| name.as_str())
            .unwrap_or("?");
        format!("{}/{}", field("kind"), name)
    }
}

/// A helm chart the test needs standing up before the thing under test.
///
/// Always `helm upgrade --install`: idempotent, and it covers the one upstream case that wanted
/// `upgrade` without a second knob to explain.
///
/// No `wait:`. Assertions already wait, so the chart's readiness is stated where every other
/// readiness claim is, and there is one deadline rather than two that can disagree.
///
/// No `set:` either. The values file is rendered, so a conditional that would otherwise be four
/// `--set` flags threaded through a shell continuation is a `{% if %}` in the values file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelmStep {
    pub release: String,
    pub chart: String,
    /// Omitted for a chart already on disk. Set, and `version` becomes required.
    pub repo: Option<String>,
    /// Required alongside `repo`. An unpinned chart makes the test irreproducible: the fixture
    /// moves under you and a green run goes red with no commit to blame, which costs more than the
    /// debugging session because it teaches everyone to distrust every red.
    pub version: Option<String>,
    /// Rendered as a Tera template like a manifest, then piped to helm on stdin. Nothing reaches
    /// disk, so there is no temp file to clean up and no rendered copy to go stale.
    pub values: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_duration")]
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct ManifestsStep {
    pub path: String,
    pub timeout: Option<Duration>,
    /// How long every assertion in this file must *keep* matching after it first does.
    ///
    /// The whole file is held at once rather than each document in turn: "for the next 30 seconds
    /// all of this stays true" is the claim, and holding three documents in sequence would both
    /// take three times as long and never have their windows overlap.
    pub remains: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct RunStep {
    pub command: Command,
    pub timeout: Option<Duration>,
}

/// What a `run:` or `assert:` step executes.
///
/// A string is a shell command on jig's host, as it always was. A mapping is a program copied into
/// a pod and run there — the same distinction `run:` and `assert:` already draw between running
/// once and retrying stays exactly where it is, which is why this is not a third step type.
#[derive(Debug, Clone)]
pub enum Command {
    Shell(String),
    Program(ProgramSpec),
}

impl Command {
    /// The shell text of a shell command, for tests and for callers that only understand strings.
    pub fn as_shell(&self) -> Option<&str> {
        match self {
            Self::Shell(command) => Some(command),
            Self::Program(_) => None,
        }
    }

    /// For events and error messages, before templating.
    pub fn describe(&self) -> String {
        match self {
            Self::Shell(command) => command.clone(),
            Self::Program(spec) => {
                let mut out = spec.program.clone();
                if !spec.args.is_empty() {
                    out.push(' ');
                    out.push_str(&spec.args.join(" "));
                }
                format!("{out} (in {})", spec.pod)
            }
        }
    }
}

/// A program jig copies into a pod and runs there.
///
/// `program`, not `script`: it is as likely to be a compiled binary as a shell script, and jig does
/// not care — it marks the file executable and runs it, so the kernel picks between a shebang and
/// an ELF header. Nothing reads the file's contents.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramSpec {
    /// Resolved against the *case* directory, like `manifests:` — not against jig's working
    /// directory the way a shell command's paths are.
    pub program: String,
    pub pod: String,
    /// Only needed when the pod has more than one container.
    pub container: Option<String>,
    /// A list rather than a string, so nothing has to think about shell quoting.
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AssertStep {
    pub command: Command,
    pub timeout: Option<Duration>,
    /// How long the command must keep exiting 0 after it first does.
    pub remains: Option<Duration>,
}

impl Step {
    /// What the live view calls this step. Derived from the config rather than from an event, so a
    /// step can be listed before it runs — which is the point of listing them at all.
    pub fn label(&self) -> String {
        match self {
            Self::Manifests(step) => format!("manifests {}", step.path),
            Self::Run(step) => format!("run {}", short_command(&step.command.describe())),
            Self::Assert(step) => format!("assert {}", short_command(&step.command.describe())),
            Self::Helm(step) => format!("helm {}", step.release),
            Self::Patch(step) => format!("patch {}", step.target()),
        }
    }

    /// Per-step timeout override. The task deadline still applies: a step never outlives its task.
    pub fn timeout(&self) -> Option<Duration> {
        match self {
            Self::Manifests(step) => step.timeout,
            Self::Run(step) => step.timeout,
            Self::Assert(step) => step.timeout,
            Self::Helm(step) => step.timeout,
            Self::Patch(step) => step.timeout,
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
            run: Option<serde_yaml::Value>,
            assert: Option<serde_yaml::Value>,
            helm: Option<serde_yaml::Value>,
            patch: Option<serde_yaml::Value>,
            #[serde(default, deserialize_with = "deserialize_optional_duration")]
            timeout: Option<Duration>,
            #[serde(default, deserialize_with = "deserialize_optional_duration")]
            remains: Option<Duration>,
        }

        let raw = RawStep::deserialize(deserializer)?;
        let timeout = raw.timeout;
        let remains = raw.remains;

        // Counted rather than matched as a tuple: with five kinds the tuple arms outnumber the
        // cases they describe, and the "exactly one" rule is the thing worth stating.
        let kinds = [
            raw.manifests.is_some(),
            raw.run.is_some(),
            raw.assert.is_some(),
            raw.helm.is_some(),
            raw.patch.is_some(),
        ];
        if kinds.iter().filter(|present| **present).count() != 1 {
            return Err(serde::de::Error::custom(
                "a step must have exactly one of 'manifests', 'run', 'assert', 'helm' or 'patch'",
            ));
        }

        if let Some(path) = raw.manifests {
            return Ok(Self::Manifests(ManifestsStep {
                path,
                timeout,
                remains,
            }));
        }

        if let Some(value) = raw.assert {
            return Ok(Self::Assert(AssertStep {
                command: parse_command(value)?,
                timeout,
                remains,
            }));
        }

        // `run:` executes once and reports, so there is nothing to keep being true. Rejected rather
        // than ignored: a `remains:` that silently does nothing is the vacuous assertion this whole
        // feature exists to remove. Same for `helm:`, which installs once.
        if let Some(value) = raw.run {
            if remains.is_some() {
                return Err(serde::de::Error::custom(
                    "'remains' is not valid on a 'run' step, which executes once — use 'assert' if \
                     the command should keep passing",
                ));
            }
            return Ok(Self::Run(RunStep {
                command: parse_command(value)?,
                timeout,
            }));
        }

        if let Some(body) = raw.patch {
            if remains.is_some() {
                return Err(serde::de::Error::custom(
                    "'remains' is not valid on a 'patch' step, which applies once — assert what \
                     the patch produced instead",
                ));
            }
            if !body.is_mapping() {
                return Err(serde::de::Error::custom(
                    "'patch' must be an object: the document is both the target and the change",
                ));
            }
            // Identity is checked here rather than at execution: a patch missing its `kind` would
            // otherwise reach the cluster mid-run, after the fixtures it depends on have been
            // stood up.
            for key in ["apiVersion", "kind"] {
                if body.get(key).and_then(|value| value.as_str()).is_none() {
                    return Err(serde::de::Error::custom(format!(
                        "'patch' needs a '{key}' to say what it is patching"
                    )));
                }
            }
            if body
                .get("metadata")
                .and_then(|metadata| metadata.get("name"))
                .and_then(|name| name.as_str())
                .is_none()
            {
                return Err(serde::de::Error::custom(
                    "'patch' needs a 'metadata.name' to say what it is patching",
                ));
            }
            return Ok(Self::Patch(PatchStep { body, timeout }));
        }

        let value = raw
            .helm
            .expect("exactly one kind must be present, as checked above");
        if remains.is_some() {
            return Err(serde::de::Error::custom(
                "'remains' is not valid on a 'helm' step, which installs once — assert what the \
                 chart produced instead",
            ));
        }
        let mut step: HelmStep = serde_yaml::from_value(value).map_err(|e| {
            serde::de::Error::custom(format!(
                "a 'helm' step needs 'release' and 'chart' (optionally 'repo', 'version', \
                 'values'): {e}"
            ))
        })?;
        // Checked here rather than at install time so `jig render` catches it, and because an
        // unpinned chart is the kind of mistake whose cost arrives weeks later.
        if step.repo.is_some() && step.version.is_none() {
            return Err(serde::de::Error::custom(format!(
                "helm release '{}' sets 'repo' but no 'version' — pin the chart, or the test stops \
                 being reproducible the next time the repo publishes",
                step.release
            )));
        }
        step.timeout = step.timeout.or(timeout);
        Ok(Self::Helm(step))
    }
}

/// A string is a shell command; a mapping is a program in a pod.
fn parse_command<E: serde::de::Error>(value: serde_yaml::Value) -> std::result::Result<Command, E> {
    match value {
        serde_yaml::Value::String(command) => Ok(Command::Shell(command)),
        mapping @ serde_yaml::Value::Mapping(_) => serde_yaml::from_value(mapping)
            .map(Command::Program)
            .map_err(|e| {
                serde::de::Error::custom(format!(
                    "a mapping under 'run'/'assert' is a program in a pod and needs 'program' and \
                     'pod' (optionally 'container' and 'args'): {e}"
                ))
            }),
        other => Err(serde::de::Error::custom(format!(
            "'run'/'assert' takes a shell command as a string, or a mapping to run a program in a \
             pod, got {other:?}"
        ))),
    }
}

/// A step label is one row of a subtree, not the command.
///
/// `wont-hold` has a `run:` whose command is a 120-character `setsid bash -c '…'`; printed whole it
/// buries the three steps around it. The first line, cut short — enough to tell which step this is,
/// which is all a label owes anyone. The failure report still prints the command in full.
fn short_command(text: &str) -> String {
    const MAX: usize = 44;
    let line = text.lines().next().unwrap_or(text).trim();
    match line.char_indices().nth(MAX) {
        Some((cut, _)) => format!("{}…", &line[..cut].trim_end()),
        None => line.to_string(),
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
        assert_eq!(parse_duration("10m").unwrap(), Duration::from_mins(10));
    }

    #[test]
    fn test_parse_duration_combined() {
        assert_eq!(parse_duration("1h30m").unwrap(), Duration::from_mins(90));
    }
}
