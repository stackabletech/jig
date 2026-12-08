//! Reading `jig.yaml` and a case's scenario file, and resolving what one run of a case means.
//!
//! Dimension resolution is the substantial part: a value comes from a `--set`, else the case's own
//! `last`, else the dimension's default, and an `image` dimension is two fields rather than one
//! packed string.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Data the templates read. `Value` rather than `String` because a const is as likely to be a
    /// table as a scalar: see `Scenario::consts`, which shares this namespace.
    #[serde(default)]
    pub consts: HashMap<String, yaml_serde::Value>,

    /// What the suite varies. A case declares which of these it uses. One it does not name does not
    /// expand it.
    #[serde(default)]
    pub dimensions: HashMap<String, DimensionDef>,

    /// Named ways to run the suite, each pinning dimensions and optionally narrowing to some cases.
    #[serde(default)]
    pub presets: HashMap<String, Preset>,

    /// The preset to use when `--preset` is absent. Pins dimensions. Does not turn a plain run into a
    /// matrix run.
    #[serde(default)]
    pub default_preset: Option<String>,

    /// What goes on the namespace jig generates, beyond its own provenance labels.
    #[serde(default)]
    pub namespace: NamespaceConfig,

    /// Objects exempt from the cluster-scoped safeguards. See [`ClusterScopedConfig`].
    #[serde(default)]
    pub cluster_scoped: ClusterScopedConfig,

    /// Kinds the startup check lets through although the cluster does not serve them. See
    /// [`UnservedKindsConfig`].
    #[serde(default)]
    pub unserved_kinds: UnservedKindsConfig,

    /// Whether a teardown that fails costs the combination. A case's own `teardown:` wins.
    #[serde(default)]
    pub teardown: Option<TeardownPolicy>,

    /// The SDP operators the suite needs, as stackablectl names them, and their versions. `jig run`
    /// installs those missing before the first case. See [`crate::suite_operators`].
    #[serde(default)]
    pub operators: BTreeMap<String, String>,
}

/// `jig.yaml` as one run reads it: the file, and beside it what `--add`, `--image` and a `--set`
/// naming a const change, so that anything reporting a combination can say which of its values the
/// files do not declare.
#[derive(Debug, Clone)]
pub struct RunConfig {
    /// `jig.yaml` as loaded. Its `dimensions` lack `--add` and `--image`, so anything the run
    /// selects or expands reads [`RunConfig::dimensions`] instead.
    pub file: Config,
    /// `file.dimensions` with `--add` and `--image` applied.
    pub dimensions: HashMap<String, DimensionDef>,
    /// What the command line supplied. For one case, see [`RunConfig::command_line_for`].
    pub command_line: CommandLineValues,
}

/// A run given no `--add`, `--image` or `--set` naming a const.
impl From<Config> for RunConfig {
    fn from(file: Config) -> Self {
        Self {
            dimensions: file.dimensions.clone(),
            file,
            command_line: CommandLineValues::default(),
        }
    }
}

/// Whether teardown is part of the test.
///
/// A teardown fails when the namespace is still there at `--cleanup-timeout`, or when it stops
/// before deleting the namespace. A delete teardown carries on past is a warning under both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeardownPolicy {
    /// A failed teardown fails the combination. A namespace that will not go is usually a finalizer
    /// nobody removes, which is the operator's bug.
    #[default]
    MustSucceed,
    /// A failed teardown is reported and the combination keeps the verdict its tasks gave it.
    BestEffort,
}

/// The case's `teardown:`, else `jig.yaml`'s, else [`TeardownPolicy::MustSucceed`].
pub fn teardown_policy(config: &Config, scenario: &Scenario) -> TeardownPolicy {
    scenario.teardown.or(config.teardown).unwrap_or_default()
}

/// Kinds something in the run installs in a way the startup check cannot see, such as an operator
/// that registers its own CRDs once a task has deployed it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnservedKindsConfig {
    /// A kind is listed when any entry [matches](KindEntry::matches) it.
    #[serde(default)]
    pub allow: Vec<KindEntry>,
}

/// `kind` is required. An absent `api_version` matches any group and version.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KindEntry {
    pub kind: String,
    #[serde(rename = "apiVersion")]
    pub api_version: Option<String>,
}

impl KindEntry {
    pub fn matches(&self, api_version: &str, kind: &str) -> bool {
        self.kind == kind
            && self
                .api_version
                .as_deref()
                .is_none_or(|want| want == api_version)
    }
}

/// Cluster-scoped objects the run treats as owned elsewhere.
///
/// A listed object is exempt from the startup name check, gets no ownerReference to the run's
/// namespace, and is not deleted at teardown.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterScopedConfig {
    /// An object is listed when any entry [matches](AllowEntry::matches) it.
    #[serde(default)]
    pub allow: Vec<AllowEntry>,
}

/// One exemption. `kind` is required. `api_version` and `name` narrow it when present, and an absent
/// one matches any.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowEntry {
    pub kind: String,
    #[serde(rename = "apiVersion")]
    pub api_version: Option<String>,
    pub name: Option<String>,
}

impl AllowEntry {
    pub fn matches(&self, api_version: &str, kind: &str, name: &str) -> bool {
        self.kind == kind
            && self
                .api_version
                .as_deref()
                .is_none_or(|want| want == api_version)
            && self.name.as_deref().is_none_or(|want| want == name)
    }
}

/// What jig puts on the namespace it generates, beyond its own provenance labels.
///
/// Labels only. jig applies what is declared and decides nothing, so a case wanting `baseline`
/// writes `baseline`.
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
    /// The label key, used as written. jig does not validate it. A key the API server rejects is the
    /// API server's error to report.
    pub name: String,
    /// Rendered like every other string in a jig config, so a label can read a dimension. A label
    /// that silently was not templated would be the surprise.
    pub value: String,
    /// The same expression language as a task's `if:`: cluster facts and dimensions. Absent means
    /// unconditional.
    #[serde(rename = "if")]
    pub if_condition: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Preset {
    /// Dimensions pinned to a value, or to `last`. What this does not name expands across all its
    /// values unless `others` says otherwise.
    pub set: HashMap<String, String>,

    /// Only these cases run. `None` means every case in the directory.
    pub cases: Option<Vec<String>>,
    /// Expression applied to every dimension a case uses that `set:` does not name: `last`, or a
    /// literal value. Without it, unnamed dimensions expand across all their values.
    pub others: Option<String>,
}

impl<'de> Deserialize<'de> for Preset {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(default)]
            set: HashMap<String, String>,
            cases: Option<Vec<String>>,
            others: Option<String>,
            default: Option<serde::de::IgnoredAny>,
        }

        let raw = Raw::deserialize(deserializer)?;
        if raw.default.is_some() {
            return Err(serde::de::Error::custom(
                "a preset takes 'others:', not 'default:', for the dimensions 'set:' does not name",
            ));
        }
        Ok(Self {
            set: raw.set,
            cases: raw.cases,
            others: raw.others,
        })
    }
}

#[derive(Debug, Clone)]
pub struct DimensionDef {
    /// Every value this dimension can take, in the order declared, which is what `last` selects
    /// from, positionally rather than by comparing versions.
    pub values: Vec<yaml_serde::Value>,

    /// The value a plain run uses. Normalised to the same shape as an entry in `values`, so the two
    /// can be compared.
    pub default: yaml_serde::Value,
}

/// Merge preset set values with CLI overrides. CLI --set values take priority.
fn merge_preset_overrides(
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
            values: Option<Vec<yaml_serde::Value>>,
            default: Option<yaml_serde::Value>,
        }

        let raw = Raw::deserialize(deserializer)?;

        let def = match raw.dim_type.as_deref() {
            Some("bool") => {
                if raw.values.is_some() {
                    return Err(serde::de::Error::custom(
                        "a bool dimension's values are true and false, so 'values' cannot be set: \
                         drop 'type: bool' and declare 'values' and 'default' explicitly",
                    ));
                }
                let default = match raw.default {
                    None => yaml_serde::Value::Bool(false),
                    Some(yaml_serde::Value::Bool(declared)) => yaml_serde::Value::Bool(declared),
                    Some(_) => {
                        return Err(serde::de::Error::custom(
                            "a bool dimension's 'default' must be true or false",
                        ));
                    }
                };
                // False first, so `last` is true: the setting that exercises more, which is what
                // a preset pinning everything to `last` is after.
                Self {
                    values: vec![
                        yaml_serde::Value::Bool(false),
                        yaml_serde::Value::Bool(true),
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
                // An image default names a version. The declared entry supplies its custom image.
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
/// `values: [3.9, 3.10]` unquoted are numbers, and YAML reads `3.10` as `3.1`.
fn check_plain_value(value: &yaml_serde::Value) -> std::result::Result<(), String> {
    match value {
        yaml_serde::Value::String(_) | yaml_serde::Value::Bool(_) => Ok(()),
        yaml_serde::Value::Number(number) => Err(format!(
            "dimension values must be strings or true/false, and {number} is a number: quote it, \
             or YAML reads a version like 3.10 as 3.1"
        )),
        yaml_serde::Value::Mapping(_) => Err(
            "a dimension whose values are mappings is an image dimension: declare 'type: image'"
                .to_string(),
        ),
        yaml_serde::Value::Null => {
            Err("dimension values must be strings or true/false, and this one is null".to_string())
        }
        yaml_serde::Value::Sequence(_) => Err(
            "dimension values must be strings or true/false, and this one is a list".to_string(),
        ),
        yaml_serde::Value::Tagged(tagged) => Err(format!(
            "dimension values must be strings or true/false, and this one carries the tag {}",
            tagged.tag
        )),
    }
}

/// Returns the declared image entry whose version the default names.
fn resolve_image_default(
    values: &[yaml_serde::Value],
    default: &yaml_serde::Value,
) -> std::result::Result<yaml_serde::Value, String> {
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
fn declared_values(values: &[yaml_serde::Value]) -> String {
    let rendered: Vec<String> = values.iter().filter_map(pin_string).collect();
    rendered.join(", ")
}

/// Returns the string that pins this value with `--set`, or `None` for a value that cannot be
/// named on the command line.
///
/// An image value is pinned by version alone, since there is no packed string form that carries
/// its custom image.
pub fn pin_string(value: &yaml_serde::Value) -> Option<String> {
    match value {
        yaml_serde::Value::Bool(pinned) => Some(pinned.to_string()),
        yaml_serde::Value::String(pinned) => Some(pinned.clone()),
        mapping if mapping.is_mapping() => mapping
            .get("version")
            .and_then(|version| version.as_str())
            .map(ToString::to_string),
        _ => None,
    }
}

/// Values supplied by `--add`, `--image`, a `--set` naming a const and `--release`, rather than
/// declared in the files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandLineValues {
    /// Dimension name to the values `--add` declared for it, in command-line order.
    pub added: BTreeMap<String, Vec<String>>,
    /// Dimension name to the custom images `--image` gave it.
    pub images: BTreeMap<String, ImageFlag>,
    /// Const name to the value `--set` replaced it with. For one case, see
    /// [`RunConfig::command_line_for`].
    pub consts: BTreeMap<String, String>,
    /// `--release`, which templates read as `{{ release }}`. A template reading it without the
    /// flag fails to render, unless it gives a default.
    pub release: Option<String>,
}

/// The custom images `--image` gave one `type: image` dimension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageFlag {
    /// `--image <dim>=<image>`: one image for every version, so a run selects one version.
    Every(String),
    /// `--image <dim>=<version>=<image>`, once per version. A run selecting a version not in here
    /// is refused.
    PerVersion(BTreeMap<String, String>),
}

impl ImageFlag {
    /// The image `version` runs, if the flag gives it one.
    pub fn for_version(&self, version: &str) -> Option<&str> {
        match self {
            Self::Every(image) => Some(image),
            Self::PerVersion(images) => images.get(version).map(String::as_str),
        }
    }

    /// The `--image` arguments as given, without the flag: `<dim>=<image>`, or one
    /// `<dim>=<version>=<image>` per version.
    pub fn arguments(&self, name: &str) -> Vec<String> {
        match self {
            Self::Every(image) => vec![format!("{name}={image}")],
            Self::PerVersion(images) => images
                .iter()
                .map(|(version, image)| format!("{name}={version}={image}"))
                .collect(),
        }
    }

    /// The `--image` argument a combination selecting `version` needs, in the form it was given.
    pub fn argument_for(&self, name: &str, version: &str) -> Option<String> {
        match self {
            Self::Every(image) => Some(format!("{name}={image}")),
            Self::PerVersion(images) => images
                .get(version)
                .map(|image| format!("{name}={version}={image}")),
        }
    }
}

impl CommandLineValues {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.images.is_empty() && self.consts.is_empty()
    }

    /// Whether `value` of dimension `name` came from `--add`. `value` is the version of an image
    /// dimension, as [`pin_string`] names it.
    pub fn is_added(&self, name: &str, value: &str) -> bool {
        self.added
            .get(name)
            .is_some_and(|values| values.iter().any(|added| added == value))
    }

    /// The `--add` and `--image` flags a combination with these dimensions needs on top of its
    /// `--set`, each with a leading space. Empty when it needs none.
    pub fn flags(&self, dimensions: &[(String, String)]) -> String {
        let added = dimensions
            .iter()
            .filter(|(name, value)| self.is_added(name, value))
            .map(|(name, value)| format!(" --add {name}={value}"));
        let images = dimensions.iter().filter_map(|(name, value)| {
            self.images
                .get(name)?
                .argument_for(name, value)
                .map(|argument| format!(" --image {argument}"))
        });
        added.chain(images).collect()
    }

    /// The custom image of each dimension in `dimensions` that `--image` gave one, for that
    /// combination's version.
    pub fn images_for(&self, dimensions: &[(String, String)]) -> BTreeMap<String, String> {
        dimensions
            .iter()
            .filter_map(|(name, value)| {
                let image = self.images.get(name)?.for_version(value)?;
                Some((name.clone(), image.to_string()))
            })
            .collect()
    }

    /// What the command line changed about this dimension's value, as the flags that did it, or
    /// `None` when its value is the one `jig.yaml` declares.
    pub fn note(&self, name: &str, value: &str) -> Option<String> {
        let added = self.is_added(name, value).then(|| "--add".to_string());
        let image = self
            .images
            .get(name)
            .and_then(|flag| flag.for_version(value))
            .map(|image| format!("--image {image}"));
        match (added, image) {
            (None, None) => None,
            (added, image) => Some(
                added
                    .into_iter()
                    .chain(image)
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        }
    }
}

/// The dimension a `--add` or `--image` names, or an error listing the declared ones.
fn flagged_dimension<'a>(
    dimensions: &'a mut HashMap<String, DimensionDef>,
    flag: &str,
    name: &str,
) -> Result<&'a mut DimensionDef> {
    let mut declared: Vec<String> = dimensions.keys().cloned().collect();
    declared.sort_unstable();
    dimensions.get_mut(name).ok_or_else(|| {
        anyhow::anyhow!(
            "{flag} names '{name}', which is not a dimension declared in jig.yaml. Declared \
             dimensions: {}",
            declared.join(", ")
        )
    })
}

fn is_image_dimension(def: &DimensionDef) -> bool {
    def.values.iter().any(yaml_serde::Value::is_mapping)
}

impl RunConfig {
    /// `file` with `--add` and `--image` applied to `dimensions` and recorded in `command_line`.
    ///
    /// `--add` gives the dimension a value it does not declare, which runs wherever the run expands
    /// the dimension. `--image <dim>=<image>` gives every value of an `image` dimension the custom
    /// image, so a run must select one value of it. `--image <dim>=<version>=<image>` gives one
    /// version an image, so a run must select only versions that have one.
    /// [`plan`](crate::plan::plan) refuses a run that breaks any of these.
    ///
    /// `images` holds each flag split at its first `=`. An image reference contains no `=`, so a
    /// second one always separates a version from its image.
    pub fn new(
        file: &Config,
        adds: &[(String, String)],
        images: &[(String, String)],
    ) -> Result<Self> {
        let mut run = Self::from(file.clone());
        for (name, value) in adds {
            let def = flagged_dimension(&mut run.dimensions, "--add", name)?;
            if run.command_line.is_added(name, value) {
                anyhow::bail!("--add {name}={value} is given twice");
            }
            if def.values.iter().any(yaml_serde::Value::is_bool) {
                anyhow::bail!(
                    "'{name}' is a bool dimension, so its values are true and false and there is \
                     nothing to add"
                );
            }
            if value.is_empty() || value.chars().any(char::is_whitespace) {
                anyhow::bail!(
                    "--add {name}={value:?}: a value must be non-empty and contain no whitespace"
                );
            }
            if value == "last" {
                anyhow::bail!(
                    "--add {name}=last: 'last' means the last declared value, so it cannot be a \
                     value itself"
                );
            }
            if def
                .values
                .iter()
                .any(|declared| pin_string(declared).as_deref() == Some(value))
            {
                anyhow::bail!(
                    "'{value}' is already declared for dimension '{name}', so it needs no --add. \
                     Use --set {name}={value}"
                );
            }
            let image = is_image_dimension(def);
            if value.contains(',') {
                anyhow::bail!(
                    "--add {name}={value}: one value per --add{}",
                    if image {
                        ", and a custom image goes in --image"
                    } else {
                        ""
                    }
                );
            }
            let added = if image {
                parse_image_value(&yaml_serde::Value::String(value.clone()))?
            } else {
                yaml_serde::Value::String(value.clone())
            };
            let added_values = run.command_line.added.entry(name.clone()).or_default();
            // Ahead of the declared values, so `last` keeps naming the last declared one.
            def.values.insert(added_values.len(), added);
            added_values.push(value.clone());
        }

        for (name, argument) in images {
            let def = flagged_dimension(&mut run.dimensions, "--image", name)?;
            if !is_image_dimension(def) {
                anyhow::bail!(
                    "--image names '{name}', which is not a `type: image` dimension, so it has no \
                     custom image to set"
                );
            }
            let (version, image) = match argument.split_once('=') {
                Some((version, image)) => (Some(version), image),
                None => (None, argument.as_str()),
            };
            if image.is_empty()
                || image.contains(['=', ','])
                || image.chars().any(char::is_whitespace)
            {
                anyhow::bail!("--image {name}={argument:?} is not an image reference");
            }
            let Some(version) = version else {
                match run.command_line.images.get(name) {
                    Some(ImageFlag::Every(_)) => anyhow::bail!("--image names '{name}' twice"),
                    Some(ImageFlag::PerVersion(_)) => anyhow::bail!(
                        "--image {name}={image} gives every version of '{name}' one image, and \
                         another --image gives '{name}' an image per version. Use one form"
                    ),
                    None => {}
                }
                for value in def
                    .values
                    .iter_mut()
                    .chain(std::iter::once(&mut def.default))
                {
                    if let yaml_serde::Value::Mapping(mapping) = value {
                        mapping.insert("custom_image".into(), image.into());
                    }
                }
                run.command_line
                    .images
                    .insert(name.clone(), ImageFlag::Every(image.to_string()));
                continue;
            };
            if !def
                .values
                .iter()
                .any(|declared| pin_string(declared).as_deref() == Some(version))
            {
                let mut versions: Vec<String> = def.values.iter().filter_map(pin_string).collect();
                versions.dedup();
                if version == "last" {
                    anyhow::bail!(
                        "--image {name}=last={image}: an image belongs to one build of one \
                         version, so name the version. Its versions: {}",
                        versions.join(", ")
                    );
                }
                anyhow::bail!(
                    "--image {name}={version}={image}: '{version}' is not a version of '{name}'. \
                     Its versions: {}. A version jig.yaml does not declare also needs \
                     --add {name}={version}",
                    versions.join(", ")
                );
            }
            let per_version = match run
                .command_line
                .images
                .entry(name.clone())
                .or_insert_with(|| ImageFlag::PerVersion(BTreeMap::new()))
            {
                ImageFlag::PerVersion(per_version) => per_version,
                ImageFlag::Every(every) => anyhow::bail!(
                    "--image {name}={version}={image} gives one version of '{name}' an image, and \
                     --image {name}={every} gives every version one. Use one form"
                ),
            };
            if per_version.contains_key(version) {
                anyhow::bail!("--image gives {name}={version} two images");
            }
            per_version.insert(version.to_string(), image.to_string());
            for value in def
                .values
                .iter_mut()
                .chain(std::iter::once(&mut def.default))
            {
                if pin_string(value).as_deref() != Some(version) {
                    continue;
                }
                if let yaml_serde::Value::Mapping(mapping) = value {
                    mapping.insert("custom_image".into(), image.into());
                }
            }
        }
        Ok(run)
    }

    /// The command-line values as `scenario` sees them: a `--set` const reaches only a case that
    /// declares it, here or in its own `consts:`.
    pub fn command_line_for(&self, scenario: &Scenario) -> CommandLineValues {
        let mut command_line = self.command_line.clone();
        command_line.consts.retain(|name, _| {
            self.file.consts.contains_key(name) || scenario.consts.contains_key(name)
        });
        command_line
    }
}

impl Config {
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config file: {}", path.display()))?;
        let config: Self = yaml_serde::from_str(&content)
            .with_context(|| format!("failed to parse config file: {}", path.display()))?;
        config
            .validate()
            .with_context(|| format!("invalid config file: {}", path.display()))?;
        Ok(config)
    }

    /// Fails on a const or dimension name a template cannot read, and on a name used as both a
    /// const and a dimension. The second is a silent false pass: templates reading
    /// `consts.<name>` ignore the dimension entirely, so every combination renders identically
    /// and all N runs pass without testing anything.
    pub fn validate(&self) -> Result<()> {
        check_template_names("const", self.consts.keys())?;
        check_template_names("dimension", self.dimensions.keys())?;
        for name in self.consts.keys() {
            if self.dimensions.contains_key(name) {
                anyhow::bail!(
                    "'{name}' is declared as both a const and a dimension: templates reading \
                     consts.{name} would ignore the dimension and every combination would be \
                     identical. Remove it from one of the two."
                );
            }
        }
        Ok(())
    }
}

/// What a run selects before anything is expanded.
pub struct RunSelection {
    /// `jig.yaml` with this run's `--add`, `--image` and `--set` on a const.
    pub config: RunConfig,
    /// `--preset`, or else `default_preset` unless `--all` was given.
    pub preset: Option<String>,
    /// From [`command_line_overrides`].
    pub overrides: HashMap<String, String>,
    /// The preset's `others:`.
    pub others: Option<String>,
    /// The preset's `cases:`. `None` runs every case.
    pub cases: Option<Vec<String>>,
}

impl RunSelection {
    /// Whether `name` is one of the cases this selection runs.
    pub fn runs_case(&self, name: &str) -> bool {
        self.cases
            .as_ref()
            .is_none_or(|cases| cases.iter().any(|case| case == name))
    }
}

/// Resolves the preset in effect and the run's overrides, as `jig run` does and as `jig list`
/// describes. Refuses `case` together with a preset that has `cases:`, and whatever
/// [`command_line_overrides`] refuses.
pub fn select_run(
    config: &Config,
    sets: &[(String, String)],
    adds: &[(String, String)],
    images: &[(String, String)],
    preset: Option<&str>,
    all: bool,
    case: Option<&str>,
) -> Result<RunSelection> {
    let preset = match preset {
        Some(name) => Some(name.to_string()),
        None if !all => config.default_preset.clone(),
        None => None,
    };
    let (run, overrides) = command_line_overrides(config, sets, adds, images, preset.as_deref())?;
    let declared = preset.as_ref().and_then(|name| config.presets.get(name));
    let others = declared.and_then(|p| p.others.clone());
    let cases = declared.and_then(|p| p.cases.clone());
    if cases.is_some() && case.is_some() {
        anyhow::bail!(
            "cannot use --case with a preset that has cases:. Use --set to override individual \
             dimensions instead."
        );
    }
    Ok(RunSelection {
        config: run,
        preset,
        overrides,
        others,
        cases,
    })
}

/// The run's config, `config` with `--add` and `--image` applied, and the run's overrides: `--set`
/// over the named preset's `set:`, resolved by [`resolve_overrides`].
///
/// A `--set` naming no dimension is recorded in the run config's `command_line.consts` instead,
/// unchecked: a case const is not known here, so [`crate::plan::plan`] refuses a name nothing
/// declares.
pub fn command_line_overrides(
    config: &Config,
    sets: &[(String, String)],
    adds: &[(String, String)],
    images: &[(String, String)],
    preset: Option<&str>,
) -> Result<(RunConfig, HashMap<String, String>)> {
    let mut run = RunConfig::new(config, adds, images)?;
    let mut cli: HashMap<String, String> = HashMap::new();
    for (name, value) in sets {
        if let Some(first) = cli.insert(name.clone(), value.clone()) {
            anyhow::bail!(
                "--set names '{name}' twice ({first} and {value}), and a --set pins one value"
            );
        }
    }
    cli.retain(|name, value| {
        if run.dimensions.contains_key(name) {
            return true;
        }
        run.command_line.consts.insert(name.clone(), value.clone());
        false
    });
    let raw = match preset {
        Some(name) => {
            let preset = config
                .presets
                .get(name)
                .ok_or_else(|| anyhow::anyhow!("preset '{name}' not found in config"))?;
            merge_preset_overrides(preset, &cli)
        }
        None => cli,
    };
    let overrides = resolve_overrides(&run.dimensions, &raw)?;
    Ok((run, overrides))
}

/// Resolves every override against the declared dimensions, expanding `last` to the value it
/// names and passing anything else through unchanged.
///
/// An override naming no declared dimension is an error, not a no-op, and so is a value the
/// dimension does not declare.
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

        let value = if value == "last" {
            let last = def
                .values
                .last()
                .ok_or_else(|| anyhow::anyhow!("dimension '{name}' has no values"))?;
            pin_string(last).ok_or_else(|| {
                anyhow::anyhow!("the last value of dimension '{name}' cannot be named with --set")
            })?
        } else {
            value.clone()
        };
        // Here and not only when a case expands the dimension, or a value nothing declares passes
        // in a run whose cases do not use it.
        parse_dimension_value(name, def, &value)?;
        resolved.insert(name.clone(), value);
    }
    Ok(resolved)
}

/// Fill in a preset's `others:` expression for every scenario dimension that is not explicitly
/// pinned, then let the explicit pins win.
///
/// `expr: first` and patches scoped to a single test via `test:` are not supported.
pub fn apply_preset_others(
    definitions: &HashMap<String, DimensionDef>,
    scenario_dims: &[ScenarioDimension],
    explicit_pins: &HashMap<String, String>,
    others_expr: Option<&str>,
) -> Result<HashMap<String, String>> {
    let Some(expr) = others_expr else {
        return Ok(explicit_pins.clone());
    };

    // A preset `others:` fills in every dimension the run did not pin, including ones a case
    // narrowed itself: the preset is the outer scope and says what the whole run is about.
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
) -> Result<HashMap<String, yaml_serde::Value>> {
    let mut resolved = HashMap::new();
    for dim in scenario_dims {
        let name = &dim.name;
        let def = definitions.get(name).ok_or_else(|| {
            anyhow::anyhow!("scenario references dimension '{name}' which is not defined in config")
        })?;

        // Explicit override, then the case's own `last`, then the dimension's default. A case that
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
/// Two accepted forms, a bare version or a version with a custom image:
///
/// ```yaml
/// values:
///   - "3.9.4"
///   - version: "3.9.5"
///     custom_image: "oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev"
/// ```
///
/// The packed comma-separated form kuttl used is rejected.
fn parse_image_value(value: &yaml_serde::Value) -> Result<yaml_serde::Value> {
    let (version, custom_image) = match value {
        yaml_serde::Value::String(version) => {
            if version.contains(',') {
                anyhow::bail!(
                    "image value '{version}' looks like the packed 'version,image' syntax. \
                     jig does not use it: write `version:` and `custom_image:` instead"
                );
            }
            (version.trim().to_string(), None)
        }
        yaml_serde::Value::Mapping(mapping) => {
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

    let mut mapping = yaml_serde::Mapping::new();
    mapping.insert("version".into(), version.into());
    mapping.insert(
        "custom_image".into(),
        // Always present so templates can test it without a defined-check.
        custom_image.map_or(yaml_serde::Value::Null, Into::into),
    );
    Ok(yaml_serde::Value::Mapping(mapping))
}

pub(crate) fn parse_dimension_value(
    name: &str,
    def: &DimensionDef,
    value_str: &str,
) -> Result<yaml_serde::Value> {
    // Image dimensions are pinned by version alone. The declared entry supplies its custom image.
    if def.values.iter().any(yaml_serde::Value::is_mapping) {
        let wanted = value_str.trim();
        let matching: Vec<&yaml_serde::Value> = def
            .values
            .iter()
            .filter(|v| v.get("version").and_then(|x| x.as_str()) == Some(wanted))
            .collect();

        return match matching.as_slice() {
            [single] => Ok((*single).clone()),
            [] if wanted.contains(',') => anyhow::bail!(
                "'{wanted}' looks like the packed 'version,image' syntax. jig pins image \
                 dimensions by version alone. Declare the custom image in the config instead"
            ),
            [] => anyhow::bail!(
                "dimension '{name}' has no value with version '{wanted}', declared: {}",
                declared_values(&def.values)
            ),
            _ => anyhow::bail!(
                "dimension '{name}' declares version '{wanted}' more than once, so pinning it is \
                 ambiguous"
            ),
        };
    }

    let is_bool = def.values.iter().any(yaml_serde::Value::is_bool);
    if is_bool {
        match value_str {
            "true" => Ok(yaml_serde::Value::Bool(true)),
            "false" => Ok(yaml_serde::Value::Bool(false)),
            other => anyhow::bail!(
                "'{other}' is not a value for bool dimension '{name}', expected 'true' or 'false'"
            ),
        }
    } else {
        // The image and bool branches above both select from `values`, so this is the only branch
        // that can invent one. Checking here rather than in the callers is what keeps the matrix
        // and single-case paths agreeing about which values exist.
        let value = yaml_serde::Value::String(value_str.to_string());
        if !def.values.contains(&value) {
            anyhow::bail!(
                "'{value_str}' is not one of the values declared for dimension '{name}': {}",
                declared_values(&def.values)
            );
        }
        Ok(value)
    }
}

/// Expand the matrix, but pin certain dimensions to specific values.
/// Pinned dimensions are validated: the value must exist in the dimension's values list.
/// Unpinned dimensions expand to all their values.
pub fn expand_matrix_with_pins(
    definitions: &HashMap<String, DimensionDef>,
    scenario_dims: &[ScenarioDimension],
    pins: &HashMap<String, String>,
) -> Result<Vec<HashMap<String, yaml_serde::Value>>> {
    if scenario_dims.is_empty() {
        return Ok(vec![HashMap::new()]);
    }

    let mut combos = vec![HashMap::new()];
    for dim in scenario_dims {
        let name = &dim.name;
        let def = definitions.get(name).ok_or_else(|| {
            anyhow::anyhow!("scenario references dimension '{name}' which is not defined in config")
        })?;

        // A pin from the run wins over the case's `last`: whoever is running is being more specific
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

/// Every combination of one case that a matrix run expands to: the preset's `others:` filled in,
/// explicit pins on top, every other dimension expanded.
pub(crate) fn matrix_combinations(
    config: &RunConfig,
    scenario: &Scenario,
    overrides: &HashMap<String, String>,
    preset_others: Option<&str>,
) -> Result<Vec<HashMap<String, yaml_serde::Value>>> {
    let pins = apply_preset_others(
        &config.dimensions,
        &scenario.dimensions,
        overrides,
        preset_others,
    )?;
    expand_matrix_with_pins(&config.dimensions, &scenario.dimensions, &pins)
}

/// The combinations of one case that this run executes: every one from `matrix_combinations` for
/// a matrix run, otherwise the single combination a plain run resolves.
pub fn run_combinations(
    config: &RunConfig,
    scenario: &Scenario,
    overrides: &HashMap<String, String>,
    preset_others: Option<&str>,
    matrix: bool,
) -> Result<Vec<HashMap<String, yaml_serde::Value>>> {
    if matrix {
        return matrix_combinations(config, scenario, overrides, preset_others);
    }
    let pins = apply_preset_others(
        &config.dimensions,
        &scenario.dimensions,
        overrides,
        preset_others,
    )?;
    Ok(vec![resolve_dimensions(
        &config.dimensions,
        &scenario.dimensions,
        &pins,
    )?])
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "RawScenario")]
pub struct Scenario {
    pub dimensions: Vec<ScenarioDimension>,
    /// Data this case's templates read, in the same `consts.` namespace as `jig.yaml`'s.
    ///
    /// Case-scoped, and visible everywhere the renderer reaches, including `run:` steps. Tera can
    /// iterate a table here with `{% for row in consts.rolegroups %}`.
    pub consts: HashMap<String, yaml_serde::Value>,
    /// Overrides `jig.yaml`'s `teardown:` for this case.
    pub teardown: Option<TeardownPolicy>,
    /// The case changes cluster-wide state, so it runs with no other jig run on the cluster and one
    /// combination at a time. See [`crate::exclusive`].
    pub exclusive: bool,
    /// The names of the namespaces the case has besides the run's own, as declared. Each is at
    /// most [`MAX_NAMESPACE_NAME_LEN`] lowercase letters and digits, starting with a letter, and
    /// none repeats. See [`Self::extra_namespaces`].
    pub namespaces: Vec<String>,
    /// A case-level `operators:` is the first of these, [`INSTALL_OPERATORS_TASK`], which every task
    /// without a `needs:` needs.
    pub tasks: Vec<Task>,
    pub known_defect: Option<KnownDefect>,
}

/// A case's `known_defect:`: a defect outside the test that makes the combinations it covers fail,
/// so a failure there is expected and a pass means the defect may be fixed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KnownDefect {
    /// An issue URL or another name for the defect. Never empty.
    #[serde(rename = "ref")]
    pub reference: String,
    /// One line on what fails. Never empty.
    pub reason: String,
    /// Which combinations the defect covers, in the language of a task's `if:`. Every one when
    /// absent.
    #[serde(rename = "if", default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    /// The task the defect fails. With it, a failure is expected only when this task is the one
    /// that failed. Without it, any failed task is. Always a task of the case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// Refuses an `operator:` step in a case that is not exclusive, a `start:` of an operator no earlier
/// step of the same task stopped, and a second `stop:` of one the task already stopped. A stop
/// ends with its task, so a start in a later task would find the operator running.
fn check_operator_steps(tasks: &[Task], exclusive: bool) -> std::result::Result<(), String> {
    for task in tasks {
        let mut stopped: Vec<&str> = Vec::new();
        for step in &task.steps {
            let Step::Operator(step) = step else {
                continue;
            };
            if !exclusive {
                return Err(format!(
                    "task '{}' stops or starts {}, which every namespace on the cluster depends \
                     on, so the case needs 'exclusive: true'",
                    task.id, step.operator
                ));
            }
            let operator = step.operator.as_str();
            match step.action {
                OperatorAction::Stop if stopped.contains(&operator) => {
                    return Err(format!(
                        "task '{}' stops {operator} twice, with no 'start' between",
                        task.id
                    ));
                }
                OperatorAction::Stop => stopped.push(operator),
                OperatorAction::Start if !stopped.contains(&operator) => {
                    return Err(format!(
                        "task '{}' starts {operator}, which no earlier step of the task stopped: \
                         a stop ends with its task",
                        task.id
                    ));
                }
                OperatorAction::Start => stopped.retain(|name| *name != operator),
            }
        }
    }
    Ok(())
}

/// The task a case-level `operators:` becomes.
pub const INSTALL_OPERATORS_TASK: &str = "install-operators";

/// How long [`INSTALL_OPERATORS_TASK`] may take when the case gives no `timeout:`. Pulling four
/// operator images into an empty node takes a few minutes.
pub const INSTALL_OPERATORS_TIMEOUT: Duration = Duration::from_mins(10);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScenario {
    #[serde(default)]
    dimensions: Vec<ScenarioDimension>,
    #[serde(default)]
    consts: HashMap<String, yaml_serde::Value>,
    #[serde(default)]
    teardown: Option<TeardownPolicy>,
    #[serde(default)]
    exclusive: bool,
    #[serde(default)]
    namespaces: Vec<String>,
    operators: Option<CaseOperators>,
    tasks: Vec<Task>,
    known_defect: Option<KnownDefect>,
}

/// The longest name in a case's `namespaces:`. The generated namespace appends it to the run's,
/// which already takes up to 63 characters for the longest case names, so `jig lint` checks what
/// is left per case.
pub const MAX_NAMESPACE_NAME_LEN: usize = 8;

/// Refuses a `namespaces:` entry that is not a short name both a namespace and a template can
/// carry, a repeated one, and an `as:` naming a namespace the case does not declare.
fn check_namespaces(namespaces: &[String], tasks: &[Task]) -> std::result::Result<(), String> {
    for (index, name) in namespaces.iter().enumerate() {
        let valid = name.len() <= MAX_NAMESPACE_NAME_LEN
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        if !valid {
            return Err(format!(
                "namespace '{name}' in 'namespaces' needs 1 to {MAX_NAMESPACE_NAME_LEN} lowercase \
                 letters and digits, starting with a letter: it ends the generated namespace's \
                 name, and a template reads it as {{{{ namespaces.<name> }}}}"
            ));
        }
        if namespaces[..index].contains(name) {
            return Err(format!(
                "namespace '{name}' is declared twice in 'namespaces'"
            ));
        }
    }
    for task in tasks {
        for step in &task.steps {
            let control_account = match step.command_control().map(|control| &control.identity) {
                Some(ControlIdentity::Account(account)) => Some(account),
                _ => None,
            };
            for account in step.service_account().into_iter().chain(control_account) {
                if let Some(namespace) = &account.namespace
                    && !namespaces.contains(namespace)
                {
                    return Err(format!(
                        "task '{}', {}: 'as' names the namespace '{namespace}', which \
                         'namespaces' does not declare",
                        task.id,
                        step.label()
                    ));
                }
            }
            for (pod, workload) in step.pods() {
                check_pod_namespace(pod, workload, namespaces)
                    .map_err(|why| format!("task '{}', {}: {why}", task.id, step.label()))?;
            }
        }
    }
    Ok(())
}

/// A `pod:` names a namespace only by the name `namespaces:` declares, and never one outside the
/// case, so a step cannot reach into whatever else runs on the cluster.
fn check_pod_namespace(
    pod: &str,
    workload: bool,
    namespaces: &[String],
) -> std::result::Result<(), String> {
    let Some((prefix, rest)) = pod.split_once('/') else {
        return Ok(());
    };
    if prefix.contains("{{") || prefix.contains("{%") {
        return Err(format!(
            "'pod: {pod}' has a template before the '/', and the namespace there is not \
             rendered: write the name 'namespaces' declares, such as 'tenant/<pod>'"
        ));
    }
    let declared = namespaces.iter().any(|name| name == prefix);
    // On an `http:` request, `daemonset/<name>` is a workload in the run's namespace.
    if !declared && workload && !rest.contains('/') && is_exec_kind(prefix) {
        return Ok(());
    }
    if !declared {
        return Err(format!(
            "'pod: {pod}' names the namespace '{prefix}', which 'namespaces' does not declare. A \
             step reaches pods in the case's own namespaces only"
        ));
    }
    if rest.is_empty() || (!workload && rest.contains('/')) {
        return Err(format!(
            "'pod: {pod}' takes '<namespace>/<pod>' with the pod's name after the '/'"
        ));
    }
    Ok(())
}

/// A case's `operators:`: the SDP release the case starts on.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseOperators {
    release: String,
    install: Vec<String>,
    release_file: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_duration")]
    timeout: Option<Duration>,
}

impl TryFrom<RawScenario> for Scenario {
    type Error = String;

    fn try_from(raw: RawScenario) -> std::result::Result<Self, String> {
        let mut tasks = raw.tasks;
        let upgrades = tasks.iter().find(|task| {
            task.steps.iter().any(|step| {
                matches!(
                    step,
                    Step::Operators(OperatorsStep {
                        action: OperatorsAction::Upgrade,
                        ..
                    })
                )
            })
        });
        if let Some(task) = upgrades
            && raw.operators.is_none()
        {
            return Err(format!(
                "task '{}' has an 'operators:' step, which moves the operators the case \
                 installed, and the case has no 'operators:' installing any",
                task.id
            ));
        }
        check_operator_steps(&tasks, raw.exclusive)?;
        check_namespaces(&raw.namespaces, &tasks)?;
        if let Some(defect) = &raw.known_defect {
            if defect.reference.trim().is_empty() {
                return Err(
                    "'known_defect.ref' is empty: name the issue or finding the failure is \
                     expected from, so someone can tell when it is fixed"
                        .to_string(),
                );
            }
            if defect.reason.trim().is_empty() {
                return Err("'known_defect.reason' is empty".to_string());
            }
            if let Some(task) = &defect.task
                && !tasks.iter().any(|t| t.id == *task)
            {
                return Err(format!(
                    "'known_defect.task' names '{task}', which is not a task of the case"
                ));
            }
        }
        if let Some(operators) = raw.operators {
            if operators.install.is_empty() {
                return Err("'operators.install' names no operator".to_string());
            }
            if !raw.exclusive {
                return Err(
                    "'operators:' installs SDP operators cluster-wide, so the case needs \
                     'exclusive: true'"
                        .to_string(),
                );
            }
            if tasks.iter().any(|task| task.id == INSTALL_OPERATORS_TASK) {
                return Err(format!(
                    "task id '{INSTALL_OPERATORS_TASK}' is taken by the case's 'operators:', \
                     which becomes a task of that name"
                ));
            }
            for task in &mut tasks {
                if task.needs.is_empty() {
                    task.needs.push(INSTALL_OPERATORS_TASK.to_string());
                }
            }
            tasks.insert(
                0,
                Task {
                    id: INSTALL_OPERATORS_TASK.to_string(),
                    needs: Vec::new(),
                    timeout: Some(operators.timeout.unwrap_or(INSTALL_OPERATORS_TIMEOUT)),
                    steps: vec![Step::Operators(OperatorsStep {
                        release: operators.release,
                        action: OperatorsAction::Install {
                            operators: operators.install,
                            release_file: operators.release_file,
                        },
                        timeout: None,
                    })],
                    if_condition: None,
                    vars: HashMap::new(),
                },
            );
        }
        Ok(Self {
            dimensions: raw.dimensions,
            consts: raw.consts,
            teardown: raw.teardown,
            exclusive: raw.exclusive,
            namespaces: raw.namespaces,
            tasks,
            known_defect: raw.known_defect,
        })
    }
}

/// The `consts` a case's templates see: `jig.yaml`'s, plus the case's own, with each const a
/// `--set` names replaced by its value. A `--set` name that neither declares is ignored, since it
/// belongs to another case.
///
/// A name declared in both is an error, not a shadow, and so is a `--set` on a const that is not a
/// string.
pub fn merge_consts(
    config: &RunConfig,
    scenario: &Scenario,
) -> Result<HashMap<String, yaml_serde::Value>> {
    let mut merged = config.file.consts.clone();
    for (name, value) in &scenario.consts {
        if config.file.consts.contains_key(name) {
            anyhow::bail!(
                "'{name}' is declared as a const in both jig.yaml and this case. Remove one, \
                 rather than leaving which wins to the reader"
            );
        }
        if config.dimensions.contains_key(name) {
            anyhow::bail!(
                "'{name}' is declared as both a case const and a dimension. Templates reading \
                 consts.{name} would ignore the dimension, so every combination would be \
                 identical. Remove it from one of the two."
            );
        }
        merged.insert(name.clone(), value.clone());
    }
    for (name, value) in &config.command_line.consts {
        let Some(declared) = merged.get_mut(name) else {
            continue;
        };
        // `--set flag=false` would be the string "false", which a template's `if` reads as true.
        if !declared.is_string() {
            anyhow::bail!(
                "--set {name}={value} names a const that is not a string, and --set gives only a \
                 string"
            );
        }
        *declared = yaml_serde::Value::from(value.as_str());
    }
    Ok(merged)
}

/// One entry in a case's `dimensions:` list, either a bare name or a name narrowed with `last`:
///
/// ```yaml
/// dimensions:
///   - zookeeper_version: last   # this case only needs the newest version
///   - openshift                 # every value
/// ```
///
/// `last` lets a case narrow a dimension the config declares once. A `--set` on the command
/// line beats it.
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
        let value = yaml_serde::Value::deserialize(deserializer)?;

        if let Some(name) = value.as_str() {
            return Ok(Self::from(name));
        }

        let mapping = value.as_mapping().ok_or_else(|| {
            serde::de::Error::custom(
                "a dimension entry must be a name, or a name narrowed with 'last' like \
                 '- zookeeper_version: last'",
            )
        })?;

        // One key, or there is no way to tell which name `last` belongs to.
        if mapping.len() != 1 {
            return Err(serde::de::Error::custom(
                "a dimension entry narrowed with 'last' must have exactly one key, e.g. \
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
                "dimension '{name}' can be narrowed only with 'last', got {selector:?}"
            ))
        })?;

        Ok(Self {
            name: name.to_string(),
            selector: Some(selector.to_string()),
        })
    }
}

/// The value a case's `last` narrows a dimension to.
///
/// Anything other than `last` is an error, not a silent "take everything".
fn resolve_selector(name: &str, def: &DimensionDef, selector: &str) -> Result<yaml_serde::Value> {
    match selector {
        "last" => def
            .values
            .last()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("dimension '{name}' has no values")),
        other => {
            anyhow::bail!("dimension '{name}' can be narrowed only with 'last', got '{other}'")
        }
    }
}

impl Scenario {
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read scenario file: {}", path.display()))?;
        let scenario: Self = yaml_serde::from_str(&content)
            .with_context(|| format!("failed to parse scenario file: {}", path.display()))?;
        check_template_names("const", scenario.consts.keys())
            .with_context(|| format!("invalid scenario file: {}", path.display()))?;
        for task in &scenario.tasks {
            let bound = task
                .steps
                .iter()
                .flat_map(Step::binds)
                .map(|bind| &bind.name);
            check_template_names("var", task.vars.keys().chain(bound)).with_context(|| {
                format!(
                    "invalid scenario file: {}, task '{}'",
                    path.display(),
                    task.id
                )
            })?;
        }
        check_bindings(&scenario)
            .with_context(|| format!("invalid scenario file: {}", path.display()))?;
        Ok(scenario)
    }

    /// Each of the case's `namespaces:` with the namespace generated for it in the run whose
    /// namespace is `run_namespace`, `<run_namespace>-<name>`, in declaration order.
    pub fn extra_namespaces(&self, run_namespace: &str) -> Vec<(String, String)> {
        self.namespaces
            .iter()
            .map(|name| (name.clone(), format!("{run_namespace}-{name}")))
            .collect()
    }

    /// Whether the case has an `operators:`, which makes `{{ operators.version }}` readable.
    pub fn installs_operators(&self) -> bool {
        self.tasks.iter().flat_map(|task| &task.steps).any(|step| {
            matches!(
                step,
                Step::Operators(OperatorsStep {
                    action: OperatorsAction::Install { .. },
                    ..
                })
            )
        })
    }

    /// Every task `id` needs, directly or through another task. Excludes `id` itself, and an
    /// unknown `needs:` entry, which the DAG reports.
    pub fn needed_tasks(&self, id: &str) -> HashSet<&str> {
        let mut found = HashSet::new();
        let mut pending = vec![id];
        while let Some(current) = pending.pop() {
            let Some(task) = self.tasks.iter().find(|task| task.id == current) else {
                continue;
            };
            for need in &task.needs {
                if found.insert(need.as_str()) {
                    pending.push(need);
                }
            }
        }
        found.remove(id);
        found
    }

    /// Where each `bind:` name of the case is bound. A name is bound at most once, which
    /// `check_bindings` enforces.
    pub fn bind_sites(&self) -> HashMap<&str, BindSite<'_>> {
        let mut sites = HashMap::new();
        for task in &self.tasks {
            for (index, step) in task.steps.iter().enumerate() {
                for bind in step.binds() {
                    sites.entry(bind.name.as_str()).or_insert(BindSite {
                        task: &task.id,
                        step: index,
                        secret: bind.secret,
                    });
                }
            }
        }
        sites
    }

    /// Fails on a read of a `bind:` name in `text`, a template of task `task_id` used before step
    /// `before_step`, that cannot see the binding: a secret, a name bound later in the same task, or
    /// one bound by a task this one does not need. A name nothing binds is left to the renderer.
    pub fn check_reads(
        &self,
        task_id: &str,
        before_step: usize,
        text: &str,
    ) -> std::result::Result<(), String> {
        let sites = self.bind_sites();
        let needed = self.needed_tasks(task_id);
        for name in template_reads(text) {
            let Some(site) = sites.get(name.as_str()) else {
                continue;
            };
            if site.secret {
                return Err(format!(
                    "'{name}' is a secret binding, and no template renders a secret"
                ));
            }
            site_visible(task_id, before_step, &name, site, &needed)?;
        }
        Ok(())
    }

    /// Fails on a `{var: <name>}` credential of step `step` of task `task_id` that nothing binds,
    /// or whose binding the step cannot see. A secret binding is what it is for.
    pub fn check_bound_read(
        &self,
        task_id: &str,
        step: usize,
        name: &str,
    ) -> std::result::Result<(), String> {
        let sites = self.bind_sites();
        let Some(site) = sites.get(name) else {
            return Err(format!(
                "'{name}' is read with {{var: {name}}}, and no 'bind:' of this case binds it"
            ));
        };
        site_visible(task_id, step, name, site, &self.needed_tasks(task_id))
    }
}

/// Fails when a read in step `before_step` of task `task_id` cannot see the binding at `site`: one
/// later in the same task, or in a task this one does not need.
fn site_visible(
    task_id: &str,
    before_step: usize,
    name: &str,
    site: &BindSite<'_>,
    needed: &HashSet<&str>,
) -> std::result::Result<(), String> {
    if site.task == task_id && site.step >= before_step {
        return Err(format!(
            "'{name}' is read before step {} of this task binds it",
            site.step + 1
        ));
    }
    if site.task != task_id && !needed.contains(site.task) {
        return Err(format!(
            "'{name}' is bound by task '{}', which this task does not need, directly or \
             through another task. Add it to 'needs:'",
            site.task
        ));
    }
    Ok(())
}

/// The task and step a `bind:` name comes from.
#[derive(Debug, Clone, Copy)]
pub struct BindSite<'a> {
    pub task: &'a str,
    /// From 0.
    pub step: usize,
    pub secret: bool,
}

/// The names `text` reads as `vars.<name>`, wherever it does, braces or not, so an `if:` counts.
pub fn template_reads(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for (at, _) in text.match_indices("vars.") {
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
            continue;
        }
        let name: String = text[at + "vars.".len()..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() {
            names.insert(name);
        }
    }
    names
}

/// The `bind:` rules that need the whole case: a name is bound once and is no `vars:` name, and
/// every inline template reads only the bindings it can see. A manifest or values file is read by
/// `jig lint`, which checks it with [`Scenario::check_reads`] too.
fn check_bindings(scenario: &Scenario) -> Result<()> {
    let mut seen: HashMap<&str, &str> = HashMap::new();
    for task in &scenario.tasks {
        for bind in task.steps.iter().flat_map(Step::binds) {
            if let Some(first) = seen.insert(&bind.name, &task.id) {
                anyhow::bail!(
                    "'{}' is bound twice, in task '{first}' and in task '{}'. A name is bound \
                     once per case, so a read has one source",
                    bind.name,
                    task.id
                );
            }
        }
    }
    for task in &scenario.tasks {
        let mut names: Vec<&String> = task.vars.keys().collect();
        names.sort();
        for name in names {
            if let Some(binder) = seen.get(name.as_str()) {
                anyhow::bail!(
                    "task '{}' reads '{name}' in 'vars:', and task '{binder}' binds it with \
                     'bind:'. Rename one, since both are read as {{{{ vars.{name} }}}}",
                    task.id
                );
            }
        }
    }
    for task in &scenario.tasks {
        let mut task_level: Vec<&String> = task.if_condition.iter().collect();
        let mut names: Vec<&String> = task.vars.keys().collect();
        names.sort();
        for name in names {
            let var = &task.vars[name];
            task_level.extend([&var.api_version, &var.kind, &var.name, &var.field]);
        }
        for text in task_level {
            scenario
                .check_reads(&task.id, 0, text)
                .map_err(|why| anyhow::anyhow!("task '{}': {why}", task.id))?;
        }
        for (index, step) in task.steps.iter().enumerate() {
            for text in step.templates() {
                scenario
                    .check_reads(&task.id, index, &text)
                    .map_err(|why| {
                        anyhow::anyhow!("task '{}', {}: {why}", task.id, step.label())
                    })?;
            }
            for name in step.bound_reads() {
                scenario
                    .check_bound_read(&task.id, index, &name)
                    .map_err(|why| {
                        anyhow::anyhow!("task '{}', {}: {why}", task.id, step.label())
                    })?;
            }
        }
    }
    Ok(())
}

/// Fails on the first name, in sorted order, that a template cannot read as `consts.<name>`,
/// `dimensions.<name>` or `vars.<name>`.
///
/// Tera reads `consts.trino-version` as `consts.trino` minus `version`, which fails at render time
/// as a missing variable nobody declared.
fn check_template_names<'a>(what: &str, names: impl Iterator<Item = &'a String>) -> Result<()> {
    let mut names: Vec<&String> = names.collect();
    names.sort_unstable();
    for name in names {
        if is_template_identifier(name) {
            continue;
        }
        let suggestion = name.replace('-', "_");
        if is_template_identifier(&suggestion) {
            anyhow::bail!(
                "{what} '{name}' cannot be read by a template, which takes the hyphen for a minus \
                 sign. Rename it to '{suggestion}'"
            );
        }
        anyhow::bail!(
            "{what} '{name}' cannot be read by a template. A name takes letters, digits and \
             underscores, and does not start with a digit"
        );
    }
    Ok(())
}

fn is_template_identifier(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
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
/// Read per task, not per scenario, and re-read each time: a value cached across a restart would
/// describe a cluster that no longer exists.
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

impl VarBinding {
    /// Every field rendered, as every other name that reaches the cluster is. A field reading
    /// `vars` does not render: a task's bindings are read before any of them is bound.
    pub fn rendered(&self, renderer: &crate::template::TemplateRenderer) -> Result<Self> {
        Ok(Self {
            api_version: renderer
                .render_string(&self.api_version)
                .context("apiVersion")?,
            kind: renderer.render_string(&self.kind).context("kind")?,
            name: renderer.render_string(&self.name).context("name")?,
            field: renderer.render_string(&self.field).context("field")?,
        })
    }
}

#[derive(Debug, Clone)]
pub enum Step {
    /// Apply manifests and poll any co-located assertions.
    Manifests(ManifestsStep),
    /// Run a command once. Exit 0 passes.
    Run(RunStep),
    /// Run a command until it exits 0 or the deadline passes.
    Check(CheckStep),
    /// Install a helm chart into the test namespace.
    Helm(HelmStep),
    /// Change fields on an object that already exists.
    Patch(PatchStep),
    /// Delete every object a target document describes.
    Delete(DeleteStep),
    /// Install the SDP operators of a release, or move the installed ones to another release.
    Operators(OperatorsStep),
    /// Stop an SDP operator already on the cluster, or start one an earlier step of the task
    /// stopped.
    Operator(OperatorStep),
}

/// `operator: {stop: X}` or `operator: {start: X}`.
#[derive(Debug, Clone)]
pub struct OperatorStep {
    /// The name of the Service its conversion webhook names, such as `commons-operator`. Not
    /// rendered: it names something on the cluster, the same for every combination.
    pub operator: String,
    pub action: OperatorAction,
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorAction {
    Stop,
    Start,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOperatorStep {
    stop: Option<String>,
    start: Option<String>,
}

/// `operators:`, as a step and as the case's [`INSTALL_OPERATORS_TASK`].
#[derive(Debug, Clone)]
pub struct OperatorsStep {
    /// A release name stackablectl knows, from its own list or the release file. Rendered.
    pub release: String,
    pub action: OperatorsAction,
    pub timeout: Option<Duration>,
}

/// The step form's mapping.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOperatorsStep {
    release: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperatorsAction {
    /// The case-level form: `stackablectl release install`, on a cluster without SDP operators.
    Install {
        /// As stackablectl names them: `zookeeper`, `spark-k8s`.
        operators: Vec<String>,
        /// Rendered, relative to the case directory. Every later stackablectl call of the case
        /// passes it too.
        release_file: Option<String>,
    },
    /// The step form: `stackablectl release upgrade` of what the case installed.
    Upgrade,
}

/// A document describing the objects to delete: `apiVersion`, `kind`, and a `metadata` holding
/// `name`, `labels` or both, plus optionally `ownerReferences`.
///
/// `metadata.labels` is a label selector. Every field, labels included, is matched against each
/// candidate the way an assertion matches, so `ownerReferences` narrows the selection to objects
/// carrying those owners. An entry in `ownerReferences` is found by its `kind` and `name`.
#[derive(Debug, Clone)]
pub struct DeleteStep {
    /// Held unrendered, as `PatchStep::body` is.
    pub target: yaml_serde::Value,
    pub timeout: Option<Duration>,
    /// How long each deleted object has to come back under its name, with a new UID and still
    /// matching `target`. `None` deletes and does not wait, not even for the object to go.
    pub recreated: Option<Duration>,
    pub service_account: Option<ServiceAccountRef>,
}

impl DeleteStep {
    /// `Kind/name`, or `Kind -l <selector>`, for output. Best-effort, as `PatchStep::target` is.
    pub fn target(&self) -> String {
        let kind = self
            .target
            .get("kind")
            .and_then(|value| value.as_str())
            .unwrap_or("?");
        if let Some(name) = self.name() {
            return format!("{kind}/{name}");
        }
        format!("{kind} -l {}", self.label_selector().unwrap_or_default())
    }

    pub fn name(&self) -> Option<&str> {
        self.target
            .get("metadata")
            .and_then(|metadata| metadata.get("name"))
            .and_then(|name| name.as_str())
    }

    /// `metadata.labels` as `key=value,...`, in declaration order, or `None` without labels.
    pub fn label_selector(&self) -> Option<String> {
        label_selector(&self.target)
    }
}

/// `metadata.labels` of a delete target as a label selector. Parsing has already checked that every
/// key and value is a string.
pub fn label_selector(target: &yaml_serde::Value) -> Option<String> {
    let labels = target.get("metadata")?.get("labels")?.as_mapping()?;
    Some(
        labels
            .iter()
            .filter_map(|(key, value)| Some(format!("{}={}", key.as_str()?, value.as_str()?)))
            .collect::<Vec<_>>()
            .join(","),
    )
}

/// Checks a delete target's shape, so a mistake fails before the fixtures it would act on are up.
fn validate_delete_target(target: &yaml_serde::Value) -> std::result::Result<(), String> {
    let Some(root) = target.as_mapping() else {
        return Err("'delete' must be an object: the document says what to delete".to_string());
    };
    for key in root.keys() {
        match key.as_str() {
            Some("apiVersion" | "kind" | "metadata") => {}
            other => {
                return Err(format!(
                    "'delete' takes 'apiVersion', 'kind' and 'metadata', not {:?}: the document \
                     only says which objects to delete",
                    other.unwrap_or("a non-string key")
                ));
            }
        }
    }
    for key in ["apiVersion", "kind"] {
        if target.get(key).and_then(|value| value.as_str()).is_none() {
            return Err(format!(
                "'delete' needs a '{key}' to say what kind of object it deletes"
            ));
        }
    }
    let Some(metadata) = target.get("metadata").and_then(|m| m.as_mapping()) else {
        return Err(
            "'delete' needs 'metadata.name' or 'metadata.labels' to say which objects it deletes"
                .to_string(),
        );
    };
    for key in metadata.keys() {
        match key.as_str() {
            Some("name" | "labels" | "ownerReferences" | "namespace") => {}
            other => {
                return Err(format!(
                    "'delete' selects by 'metadata.name', 'metadata.labels' and \
                     'metadata.ownerReferences', in 'metadata.namespace', not {:?}",
                    other.unwrap_or("a non-string key")
                ));
            }
        }
    }
    let name = metadata.get("name");
    if name.is_some_and(|name| name.as_str().is_none()) {
        return Err("'delete' needs 'metadata.name' to be a string".to_string());
    }
    let labels = metadata.get("labels");
    if let Some(labels) = labels {
        let Some(labels) = labels.as_mapping().filter(|labels| !labels.is_empty()) else {
            return Err(
                "'delete' needs 'metadata.labels' to be a mapping of at least one label"
                    .to_string(),
            );
        };
        for (key, value) in labels {
            if key.as_str().is_none() || value.as_str().is_none() {
                return Err(format!(
                    "'delete' takes labels as strings, and {key:?}: {value:?} is not one: quote it, \
                     or YAML reads true or 3 as something else"
                ));
            }
        }
    }
    if name.is_none() && labels.is_none() {
        return Err(
            "'delete' needs 'metadata.name' or 'metadata.labels' to say which objects it deletes, \
             so a missing key cannot delete every object of the kind"
                .to_string(),
        );
    }
    if let Some(owners) = metadata.get("ownerReferences") {
        let Some(owners) = owners.as_sequence() else {
            return Err("'delete' needs 'metadata.ownerReferences' to be a list".to_string());
        };
        for owner in owners {
            if owner.get("kind").and_then(|v| v.as_str()).is_none()
                || owner.get("name").and_then(|v| v.as_str()).is_none()
            {
                return Err(
                    "each entry in a 'delete' target's 'metadata.ownerReferences' needs 'kind' \
                     and 'name', which are what find it among the object's owners"
                        .to_string(),
                );
            }
        }
    }
    Ok(())
}

/// A partial object, sent as a JSON merge patch (RFC 7386).
///
/// The document is both the target and the change: `apiVersion`, `kind` and `metadata.name` say
/// what to patch, everything else is what to set.
///
/// Merge-patch semantics surprise people: a `null` deletes the field, and an array is replaced
/// whole. Not strategic merge patch, which CRDs cannot support.
#[derive(Debug, Clone)]
pub struct PatchStep {
    /// Held unrendered. Scenario files are parsed as YAML before anything templates them, so
    /// `{{ namespace }}` in here is still a literal at this point.
    pub body: yaml_serde::Value,
    pub timeout: Option<Duration>,
    /// The API server has to refuse the patch, with this text.
    pub rejected: Option<Refusal>,
    pub service_account: Option<ServiceAccountRef>,
    /// Sent to the status subresource, so the body is `status` and the object's identity only.
    pub status: bool,
}

impl PatchStep {
    /// `Kind/name` of the unrendered body, so it can hold a template. Once the body is rendered,
    /// [`patch_target`] of the rendered body names what was patched.
    pub fn target(&self) -> String {
        let target = patch_target(&self.body);
        if self.status {
            format!("{target}/status")
        } else {
            target
        }
    }
}

/// `Kind/name` of a patch body for output, best-effort: the body is unvalidated here, and a label
/// is not the place to discover that.
pub fn patch_target(body: &yaml_serde::Value) -> String {
    let field = |key: &str| {
        body.get(key)
            .and_then(|value| value.as_str())
            .unwrap_or("?")
    };
    let name = body
        .get("metadata")
        .and_then(|metadata| metadata.get("name"))
        .and_then(|name| name.as_str())
        .unwrap_or("?");
    format!("{}/{}", field("kind"), name)
}

/// The status subresource takes `status` from a patch and drops every other field without an error,
/// so a body declaring one would pass having changed nothing of it.
fn validate_status_patch(body: &yaml_serde::Value) -> Result<(), String> {
    let keys = |value: Option<&yaml_serde::Value>| -> Vec<String> {
        value
            .and_then(yaml_serde::Value::as_mapping)
            .into_iter()
            .flat_map(|map| map.keys())
            .filter_map(|key| key.as_str().map(ToString::to_string))
            .collect()
    };
    let ignored = keys(Some(body))
        .into_iter()
        .find(|key| !matches!(key.as_str(), "apiVersion" | "kind" | "metadata" | "status"))
        .or_else(|| {
            keys(body.get("metadata"))
                .into_iter()
                .find(|key| !matches!(key.as_str(), "name" | "namespace"))
                .map(|key| format!("metadata.{key}"))
        });
    if let Some(key) = ignored {
        return Err(format!(
            "a patch with 'subresource: status' writes only 'status', and the API server drops \
             '{key}' from it. Patch '{key}' in a step of its own"
        ));
    }
    if body.get("status").is_none() {
        return Err("a patch with 'subresource: status' needs a 'status' to write".to_string());
    }
    Ok(())
}

/// A helm chart the test needs standing up before the thing under test.
///
/// Always `helm upgrade --install`, so it is idempotent. No `wait:`, because an assertion is how
/// readiness is claimed. No `set:`, because the values file is rendered and can carry a
/// `{% if %}`.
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
    /// The step-level `timeout:`. Not read from inside the `helm:` mapping, where it would be a
    /// second spelling of the same key.
    #[serde(skip)]
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct ManifestsStep {
    pub path: String,
    pub timeout: Option<Duration>,
    /// How long every assertion in this file must *keep* matching after it first does.
    ///
    /// The whole file is held at once, so the windows overlap and the claim covers all of it.
    pub remains: Option<Duration>,
    /// The API server has to refuse the file's one document, with this text. Never set together
    /// with `remains`.
    pub rejected: Option<Refusal>,
    /// Never set on a file holding an assertion, which the executor and `jig lint` refuse.
    pub service_account: Option<ServiceAccountRef>,
}

/// A step's `as:`: the ServiceAccount whose token the step's requests and commands use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceAccountRef {
    /// One of the case's `namespaces:` by its declared name, or `None` for the run's namespace.
    pub namespace: Option<String>,
    pub name: String,
}

impl std::fmt::Display for ServiceAccountRef {
    /// As the step writes it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.namespace {
            Some(namespace) => write!(f, "{namespace}/{}", self.name),
            None => write!(f, "{}", self.name),
        }
    }
}

/// `<name>` or `<namespace>/<name>`. Not rendered: both name something the case declares.
fn parse_service_account(text: &str) -> std::result::Result<ServiceAccountRef, String> {
    let (namespace, name) = match text.split_once('/') {
        Some((namespace, name)) => (Some(namespace), name),
        None => (None, text),
    };
    if name.is_empty() || name.contains('/') || namespace.is_some_and(str::is_empty) {
        return Err(format!(
            "'as' takes '<name>' for a ServiceAccount in the run's namespace, or \
             '<namespace>/<name>' for one in a namespace 'namespaces' declares, got {text:?}"
        ));
    }
    Ok(ServiceAccountRef {
        namespace: namespace.map(str::to_string),
        name: name.to_string(),
    })
}

/// What a refusal has to say, from a step's `rejected:`.
#[derive(Debug, Clone)]
pub enum Refusal {
    /// A fixed substring, never empty or only whitespace.
    Text(String),
    /// `{$jig/regex: ...}`, anchored as an assertion's pattern is, so it matches one whole line.
    Line {
        pattern: String,
        compiled: regex::Regex,
    },
}

/// The `rejected:` text that names the authorizer's refusal rather than a substring: PodSecurity,
/// a ResourceQuota, an OpenShift SCC and a terminating namespace refuse with `is forbidden` too.
pub const FORBIDDEN: &str = "forbidden";

impl Refusal {
    /// Whether `message` says what this refusal has to say, as a substring or a line. `forbidden`
    /// is a substring here. [`Self::refused_by`] is what reads it as the authorizer's refusal.
    pub fn found_in(&self, message: &str) -> bool {
        match self {
            Self::Text(text) => message.contains(text.as_str()),
            Self::Line { compiled, .. } => message.lines().any(|line| compiled.is_match(line)),
        }
    }

    /// Whether this is `forbidden`, the authorizer's refusal.
    pub fn is_forbidden(&self) -> bool {
        matches!(self, Self::Text(text) if text.trim() == FORBIDDEN)
    }

    /// Whether `message`, a refusal's `Status` message or a line a command printed, is what this
    /// refusal has to say. `forbidden` takes the sentence the API server's authorizer writes,
    /// `User "..." cannot <verb> resource|path ...`, which no admission refusal carries.
    pub fn refused_by(&self, message: &str) -> bool {
        if self.is_forbidden() {
            return authorizer_refused(message);
        }
        self.found_in(message)
    }

    /// For output: the text quoted, or the pattern as written.
    pub fn describe(&self) -> String {
        match self {
            Self::Text(_) if self.is_forbidden() => {
                format!("{FORBIDDEN:?} by the authorizer")
            }
            Self::Text(text) => format!("{text:?}"),
            Self::Line { pattern, .. } => format!("a line matching '{pattern}'"),
        }
    }

    /// As the scenario declares it, for `--report-json` and `--otlp`: the text unquoted, or the
    /// pattern as `{$jig/regex: '<pattern>'}`.
    pub fn declared(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Line { pattern, .. } => {
                format!("{{{}: '{pattern}'}}", crate::assertion::REGEX_KEY)
            }
        }
    }
}

/// Whether `message` holds the authorizer's refusal, as kube-apiserver's `forbiddenMessage` words
/// it for RBAC, Node and webhook authorizers alike.
fn authorizer_refused(message: &str) -> bool {
    static SENTENCE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"User "[^"]*" cannot \S+ (resource|path) ""#)
            .expect("the authorizer's sentence compiles")
    });
    SENTENCE.is_match(message)
}

fn parse_refusal(value: yaml_serde::Value) -> std::result::Result<Refusal, String> {
    use crate::assertion::REGEX_KEY;
    match value {
        yaml_serde::Value::String(text) if text.trim().is_empty() => Err(
            "'rejected' needs the text the refusal has to show, and an empty one is found in \
             every refusal"
                .to_string(),
        ),
        yaml_serde::Value::String(text) => Ok(Refusal::Text(text)),
        yaml_serde::Value::Mapping(map) if map.len() == 1 => {
            let Some(pattern) = map.get(REGEX_KEY) else {
                return Err(format!(
                    "'rejected' takes a string or {{{REGEX_KEY}: '<pattern>'}}"
                ));
            };
            let Some(pattern) = pattern.as_str() else {
                return Err(format!("'{REGEX_KEY}' under 'rejected' must be a string"));
            };
            let compiled = crate::assertion::compile_pattern(pattern)
                .map_err(|e| format!("'{REGEX_KEY}' pattern {pattern:?} does not compile: {e}"))?;
            if compiled.is_match("") {
                return Err(format!(
                    "'{REGEX_KEY}' pattern {pattern:?} under 'rejected' matches an empty line, \
                     which is in almost every refusal, so it says nothing about why"
                ));
            }
            Ok(Refusal::Line {
                pattern: pattern.to_string(),
                compiled,
            })
        }
        other => Err(format!(
            "'rejected' takes a string or {{{REGEX_KEY}: '<pattern>'}}, got {other:?}"
        )),
    }
}

#[derive(Debug, Clone)]
pub struct RunStep {
    pub command: Command,
    pub timeout: Option<Duration>,
    /// The command has to exit non-zero, with this text in its stdout or stderr.
    pub rejected: Option<Refusal>,
    /// Never set together with `rejected`.
    pub bind: Vec<Bind>,
    /// Only on a shell command.
    pub service_account: Option<ServiceAccountRef>,
    /// Only beside `rejected`, on a shell command or a `program:`.
    pub control: Option<CommandControl>,
}

/// One `bind:` entry: the command's stdout, without one trailing newline, as `{{ vars.<name> }}`
/// for the later steps of the task and every task that needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bind {
    pub name: String,
    /// Never rendered by a template, and replaced in everything jig prints or keeps once bound.
    pub secret: bool,
}

/// `bind:`, a mapping of names to `stdout` or `{from: stdout, secret: true}`, in name order.
fn parse_bind(value: &yaml_serde::Value) -> std::result::Result<Vec<Bind>, String> {
    let Some(map) = value.as_mapping().filter(|map| !map.is_empty()) else {
        return Err(
            "'bind' takes a mapping of names to what they bind, such as \
             'bind: {count: stdout}'"
                .to_string(),
        );
    };
    let mut binds = Vec::new();
    for (name, source) in map {
        let Some(name) = name.as_str() else {
            return Err(format!("'bind' takes names as strings, not {name:?}"));
        };
        let unknown = || {
            format!(
                "'bind' entry '{name}' takes 'stdout' or {{from: stdout, secret: true}}, the only \
                 source a command has, got {source:?}"
            )
        };
        let secret = match source {
            yaml_serde::Value::String(from) if from == "stdout" => false,
            yaml_serde::Value::Mapping(entry) => {
                for key in entry.keys() {
                    if !matches!(key.as_str(), Some("from" | "secret")) {
                        return Err(unknown());
                    }
                }
                if entry.get("from").and_then(|from| from.as_str()) != Some("stdout") {
                    return Err(unknown());
                }
                match entry.get("secret") {
                    None => false,
                    Some(yaml_serde::Value::Bool(secret)) => *secret,
                    Some(_) => {
                        return Err(format!(
                            "'bind' entry '{name}' takes 'secret' as true or false"
                        ));
                    }
                }
            }
            _ => return Err(unknown()),
        };
        binds.push(Bind {
            name: name.to_string(),
            secret,
        });
    }
    if binds.iter().any(|bind| bind.secret) && binds.iter().any(|bind| !bind.secret) {
        return Err(
            "'bind' takes the same stdout for every name, so a secret cannot be bound beside a \
             name that is not, which any template could render"
                .to_string(),
        );
    }
    binds.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(binds)
}

/// What a `run:` or `check:` step executes.
///
/// A string is a shell command on jig's host. A mapping is a program copied into a pod and run
/// there, with `http:` a request sent from a pod, or with `log:` lines read from a container's
/// log. Either way `run:` runs once and `check:` retries.
#[derive(Debug, Clone)]
pub enum Command {
    Shell(String),
    Program(ProgramSpec),
    Http(crate::http::HttpStep),
    Log(crate::log::LogStep),
}

impl Command {
    /// The shell text of a shell command, for tests and for callers that only understand strings.
    pub fn as_shell(&self) -> Option<&str> {
        match self {
            Self::Shell(command) => Some(command),
            Self::Program(_) | Self::Http(_) | Self::Log(_) => None,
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
            Self::Http(http) => http.describe(),
            Self::Log(log) => log.describe(),
        }
    }
}

/// A program jig copies into a pod and runs there.
///
/// A compiled binary is as valid as a shell script: jig marks the file executable and runs it, and
/// never reads its contents.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramSpec {
    /// Resolved against the *case* directory, like `manifests:`, not against jig's working
    /// directory the way a shell command's paths are.
    pub program: String,
    pub pod: String,
    /// Only needed when the pod has more than one container.
    pub container: Option<String>,
    /// A list rather than a string, so nothing has to think about shell quoting.
    #[serde(default)]
    pub args: Vec<String>,
}

/// Whether `kubectl exec` takes `<kind>/<name>` for this kind, by its plural, singular or short name,
/// with or without its API group: the kinds it finds a pod of.
fn is_exec_kind(kind: &str) -> bool {
    const KINDS: &[&str] = &[
        "pod",
        "pods",
        "po",
        "deployment",
        "deployments",
        "deploy",
        "statefulset",
        "statefulsets",
        "sts",
        "daemonset",
        "daemonsets",
        "ds",
        "replicaset",
        "replicasets",
        "rs",
        "replicationcontroller",
        "replicationcontrollers",
        "rc",
        "job",
        "jobs",
        "service",
        "services",
        "svc",
    ];
    let kind = kind.split_once('.').map_or(kind, |(kind, _group)| kind);
    KINDS.contains(&kind.to_ascii_lowercase().as_str())
}

/// A step's `pod:` as the namespace it names, by its declared name, and what `kubectl` takes in it.
///
/// The part before the first `/` is a namespace when `declared` says the case declares it. Anything
/// else is in the run's namespace, which keeps an `http:` request's `daemonset/<name>` a workload.
pub fn pod_namespace(pod: &str, declared: impl Fn(&str) -> bool) -> (Option<&str>, &str) {
    match pod.split_once('/') {
        Some((namespace, rest)) if declared(namespace) => (Some(namespace), rest),
        _ => (None, pod),
    }
}

/// A command's `control:`: the same command, changed, which has to exit 0 before its refusal is
/// believed.
#[derive(Debug, Clone)]
pub struct CommandControl {
    /// The step's command, with the control's `pod`, `container` and `args` in place.
    pub command: Command,
    /// Set for the control only, in name order. Values are rendered.
    pub env: Vec<(String, String)>,
    pub identity: ControlIdentity,
}

/// Whose identity a command's control runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlIdentity {
    /// The step's `as:`, or jig's own for a step without one.
    Step,
    /// `as: null` beside a step with `as:`.
    Jig,
    Account(ServiceAccountRef),
}

const SHELL_CONTROL_KEYS: &[&str] = &["as", "env"];
const PROGRAM_CONTROL_KEYS: &[&str] = &["pod", "container", "args", "env"];

/// `control:` beside a shell command or a `program:` with `rejected:`.
fn parse_command_control(
    command: &Command,
    value: &yaml_serde::Value,
    step_account: Option<&ServiceAccountRef>,
) -> std::result::Result<CommandControl, String> {
    let Some(map) = value.as_mapping().filter(|map| !map.is_empty()) else {
        return Err(
            "'control' takes a mapping of what the control changes, and an unchanged command \
             would be refused as the step is"
                .to_string(),
        );
    };
    let (allowed, form) = match command {
        Command::Shell(_) => (SHELL_CONTROL_KEYS, "a shell command"),
        Command::Program(_) => (PROGRAM_CONTROL_KEYS, "a 'program'"),
        Command::Http(_) | Command::Log(_) => {
            unreachable!("an 'http' control is the request's, and a 'log' step takes none")
        }
    };
    for key in map.keys() {
        if !key.as_str().is_some_and(|key| allowed.contains(&key)) {
            let key = key
                .as_str()
                .map_or_else(|| format!("{key:?}"), |key| format!("'{key}'"));
            return Err(format!(
                "'control' beside {form} changes {}, not {key}: the command stays the step's, so \
                 the control runs the same thing",
                allowed.join(", ")
            ));
        }
    }

    let env = match map.get("env") {
        None => Vec::new(),
        Some(yaml_serde::Value::Mapping(env)) if !env.is_empty() => {
            let mut parsed = Vec::new();
            for (name, value) in env {
                let Some(name) = name.as_str().filter(|name| {
                    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                }) else {
                    return Err(format!(
                        "'control' 'env' takes variable names such as CLIENT_CERT, not {name:?}"
                    ));
                };
                let Some(value) = value.as_str() else {
                    return Err(format!(
                        "'control' 'env' takes '{name}' as a string, got {value:?}"
                    ));
                };
                parsed.push((name.to_string(), value.to_string()));
            }
            parsed.sort();
            parsed
        }
        Some(other) => {
            return Err(format!(
                "'control' 'env' takes a mapping of variable names to values, got {other:?}"
            ));
        }
    };

    let identity = match map.get("as") {
        None => ControlIdentity::Step,
        Some(yaml_serde::Value::Null) if step_account.is_none() => {
            return Err(
                "'control' sets 'as: null', which runs it as jig, and the step has no 'as' to \
                 drop"
                    .to_string(),
            );
        }
        Some(yaml_serde::Value::Null) => ControlIdentity::Jig,
        Some(yaml_serde::Value::String(text)) => {
            let account = parse_service_account(text)?;
            if step_account == Some(&account) {
                return Err(format!(
                    "'control' sets 'as: {text}', which is the step's own 'as'"
                ));
            }
            ControlIdentity::Account(account)
        }
        Some(other) => {
            return Err(format!(
                "'control' takes 'as' as a ServiceAccount, or null for jig's own identity, got \
                 {other:?}"
            ));
        }
    };

    let command = match command {
        Command::Program(spec) => {
            let mut spec = spec.clone();
            if let Some(pod) = map.get("pod") {
                spec.pod = pod
                    .as_str()
                    .ok_or_else(|| format!("'control' takes 'pod' as a string, got {pod:?}"))?
                    .to_string();
            }
            match map.get("container") {
                None => {}
                Some(yaml_serde::Value::Null) => spec.container = None,
                Some(yaml_serde::Value::String(container)) => {
                    spec.container = Some(container.clone());
                }
                Some(other) => {
                    return Err(format!(
                        "'control' takes 'container' as a string, or null for the pod's only \
                         one, got {other:?}"
                    ));
                }
            }
            if let Some(args) = map.get("args") {
                spec.args = yaml_serde::from_value(args.clone())
                    .map_err(|_| format!("'control' takes 'args' as a list, got {args:?}"))?;
            }
            Command::Program(spec)
        }
        other => other.clone(),
    };
    Ok(CommandControl {
        command,
        env,
        identity,
    })
}

#[derive(Debug, Clone)]
pub struct CheckStep {
    pub command: Command,
    pub timeout: Option<Duration>,
    /// How long the command must keep exiting 0 after it first does.
    pub remains: Option<Duration>,
    /// An attempt has to exit non-zero, with this text in its stdout or stderr. Never set together
    /// with `remains`.
    pub rejected: Option<Refusal>,
    /// Bound from the attempt that passed. Never set together with `remains` or `rejected`.
    pub bind: Vec<Bind>,
    /// Only on a shell command.
    pub service_account: Option<ServiceAccountRef>,
    /// Only beside `rejected`, on a shell command or a `program:`.
    pub control: Option<CommandControl>,
}

impl Step {
    /// What this step's `bind:` binds, empty for a step without one.
    pub fn binds(&self) -> &[Bind] {
        match self {
            Self::Run(step) => &step.bind,
            Self::Check(step) => &step.bind,
            Self::Manifests(_)
            | Self::Helm(_)
            | Self::Patch(_)
            | Self::Delete(_)
            | Self::Operators(_)
            | Self::Operator(_) => &[],
        }
    }

    /// Every string of the step that is rendered, as written in the scenario file. A file the step
    /// names is not read.
    pub fn templates(&self) -> Vec<String> {
        let command = |command: &Command| match command {
            Command::Shell(shell) => vec![shell.clone()],
            Command::Program(spec) => [&spec.program, &spec.pod]
                .into_iter()
                .chain(&spec.container)
                .chain(&spec.args)
                .cloned()
                .collect(),
            Command::Http(http) => http.templates(),
            Command::Log(log) => log.templates(),
        };
        let yaml = |value: &yaml_serde::Value| yaml_serde::to_string(value).unwrap_or_default();
        let with_control = |step_command: &Command, control: Option<&CommandControl>| {
            let mut texts = command(step_command);
            if let Some(control) = control {
                texts.extend(command(&control.command));
                texts.extend(control.env.iter().map(|(_, value)| value.clone()));
            }
            texts
        };
        match self {
            Self::Manifests(step) => vec![step.path.clone()],
            Self::Run(step) => with_control(&step.command, step.control.as_ref()),
            Self::Check(step) => with_control(&step.command, step.control.as_ref()),
            Self::Helm(step) => [&step.release, &step.chart]
                .into_iter()
                .chain(&step.repo)
                .chain(&step.version)
                .chain(&step.values)
                .cloned()
                .collect(),
            Self::Patch(step) => vec![yaml(&step.body)],
            Self::Delete(step) => vec![yaml(&step.target)],
            Self::Operators(step) => match &step.action {
                OperatorsAction::Install { release_file, .. } => std::iter::once(&step.release)
                    .chain(release_file)
                    .cloned()
                    .collect(),
                OperatorsAction::Upgrade => vec![step.release.clone()],
            },
            Self::Operator(_) => Vec::new(),
        }
    }

    /// A shell command's or a `program:`'s `control:`.
    pub fn command_control(&self) -> Option<&CommandControl> {
        match self {
            Self::Run(step) => step.control.as_ref(),
            Self::Check(step) => step.control.as_ref(),
            _ => None,
        }
    }

    /// Every `pod:` the step names as written, with whether it may be a workload, which only an
    /// `http:` request's may.
    pub fn pods(&self) -> Vec<(&str, bool)> {
        let (command, control) = match self {
            Self::Run(step) => (&step.command, step.control.as_ref()),
            Self::Check(step) => (&step.command, step.control.as_ref()),
            _ => return Vec::new(),
        };
        let mut pods = Vec::new();
        for command in std::iter::once(command).chain(control.map(|control| &control.command)) {
            match command {
                Command::Program(spec) => pods.push((spec.pod.as_str(), false)),
                Command::Http(http) => {
                    for request in std::iter::once(&http.request).chain(&http.control) {
                        if let Some(pod) = request.get("pod").and_then(|pod| pod.as_str()) {
                            pods.push((pod, true));
                        }
                    }
                }
                Command::Shell(_) | Command::Log(_) => {}
            }
        }
        pods
    }

    /// The step's `as:`.
    pub fn service_account(&self) -> Option<&ServiceAccountRef> {
        match self {
            Self::Manifests(step) => step.service_account.as_ref(),
            Self::Run(step) => step.service_account.as_ref(),
            Self::Check(step) => step.service_account.as_ref(),
            Self::Patch(step) => step.service_account.as_ref(),
            Self::Delete(step) => step.service_account.as_ref(),
            Self::Helm(_) | Self::Operators(_) | Self::Operator(_) => None,
        }
    }

    /// What the live view calls this step. Derived from the config rather than from an event, so a
    /// step can be listed before it runs, which is the point of listing them at all.
    ///
    /// Ends in `as <account>` for a step with `as:`.
    pub fn label(&self) -> String {
        match self.service_account() {
            Some(account) => format!("{} as {account}", self.kind_label()),
            None => self.kind_label(),
        }
    }

    fn kind_label(&self) -> String {
        match self {
            Self::Run(RunStep {
                command: Command::Http(http),
                ..
            }) => format!("run {}", http.label()),
            Self::Check(CheckStep {
                command: Command::Http(http),
                ..
            }) => format!("check {}", http.label()),
            Self::Run(RunStep {
                command: Command::Log(log),
                ..
            }) => format!("run {}", log.label()),
            Self::Check(CheckStep {
                command: Command::Log(log),
                ..
            }) => format!("check {}", log.label()),
            Self::Manifests(step) => format!("manifests {}", step.path),
            Self::Run(step) => format!("run {}", short_command(&step.command.describe())),
            Self::Check(step) => format!("check {}", short_command(&step.command.describe())),
            Self::Helm(step) => format!("helm {}", step.release),
            Self::Patch(step) => format!("patch {}", step.target()),
            Self::Delete(step) => format!("delete {}", short_command(&step.target())),
            Self::Operators(step) => match &step.action {
                OperatorsAction::Install { .. } => format!("operators install {}", step.release),
                OperatorsAction::Upgrade => format!("operators upgrade {}", step.release),
            },
            Self::Operator(step) => match step.action {
                OperatorAction::Stop => format!("operator stop {}", step.operator),
                OperatorAction::Start => format!("operator start {}", step.operator),
            },
        }
    }

    /// The `bind:` names an `http:` request reads as a credential, `{var: <name>}`.
    pub fn bound_reads(&self) -> Vec<String> {
        match self {
            Self::Run(RunStep {
                command: Command::Http(http),
                ..
            })
            | Self::Check(CheckStep {
                command: Command::Http(http),
                ..
            }) => http.bound_reads(),
            _ => Vec::new(),
        }
    }

    /// Per-step timeout override. The task deadline still applies: a step never outlives its task.
    pub fn timeout(&self) -> Option<Duration> {
        match self {
            Self::Manifests(step) => step.timeout,
            Self::Run(step) => step.timeout,
            Self::Check(step) => step.timeout,
            Self::Helm(step) => step.timeout,
            Self::Patch(step) => step.timeout,
            Self::Delete(step) => step.timeout,
            Self::Operators(step) => step.timeout,
            Self::Operator(step) => step.timeout,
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
            run: Option<yaml_serde::Value>,
            check: Option<yaml_serde::Value>,
            /// The name `check:` had before 0.1.0, accepted only to say it was renamed.
            assert: Option<serde::de::IgnoredAny>,
            helm: Option<yaml_serde::Value>,
            patch: Option<yaml_serde::Value>,
            delete: Option<yaml_serde::Value>,
            operators: Option<yaml_serde::Value>,
            operator: Option<yaml_serde::Value>,
            #[serde(default, deserialize_with = "deserialize_optional_duration")]
            timeout: Option<Duration>,
            #[serde(default, deserialize_with = "deserialize_optional_duration")]
            remains: Option<Duration>,
            #[serde(default, deserialize_with = "deserialize_optional_duration")]
            recreated: Option<Duration>,
            rejected: Option<yaml_serde::Value>,
            bind: Option<yaml_serde::Value>,
            control: Option<yaml_serde::Value>,
            #[serde(rename = "as")]
            service_account: Option<String>,
            subresource: Option<String>,
        }

        let raw = RawStep::deserialize(deserializer)?;
        if raw.assert.is_some() {
            return Err(serde::de::Error::custom(
                "'assert:' was renamed to 'check:'",
            ));
        }
        let timeout = raw.timeout;
        let remains = raw.remains;
        let rejected = raw
            .rejected
            .map(parse_refusal)
            .transpose()
            .map_err(serde::de::Error::custom)?;
        // `helm:`, `delete:`, `operators:` and `operator:` are left out: none has an answer jig
        // reads as a refusal.
        if rejected.is_some()
            && (raw.helm.is_some()
                || raw.delete.is_some()
                || raw.operators.is_some()
                || raw.operator.is_some())
        {
            return Err(serde::de::Error::custom(
                "'rejected' goes on a 'manifests', 'patch', 'run' or 'check' step",
            ));
        }

        let status = match raw.subresource.as_deref() {
            None => false,
            Some(_) if raw.patch.is_none() => {
                return Err(serde::de::Error::custom(
                    "'subresource' goes on a 'patch' step",
                ));
            }
            Some("status") => true,
            Some(other) => {
                return Err(serde::de::Error::custom(format!(
                    "'subresource: {other}' is not one jig patches. It takes 'status'"
                )));
            }
        };

        let bind = raw
            .bind
            .as_ref()
            .map(parse_bind)
            .transpose()
            .map_err(serde::de::Error::custom)?
            .unwrap_or_default();
        if !bind.is_empty() {
            if raw.run.is_none() && raw.check.is_none() {
                return Err(serde::de::Error::custom(
                    "'bind' goes on a 'run' or 'check' step, whose output it binds",
                ));
            }
            if rejected.is_some() {
                return Err(serde::de::Error::custom(
                    "'bind' and 'rejected' do not go together: the output of a refusal is not a \
                     value worth keeping",
                ));
            }
            if remains.is_some() {
                return Err(serde::de::Error::custom(
                    "'bind' and 'remains' do not go together: a hold has one output per attempt, \
                     and no one of them is the value",
                ));
            }
        }

        // An `http:` request's control is a request, so the request parses it.
        let (http_control, command_control) = match raw.run.as_ref().or(raw.check.as_ref()) {
            Some(value) if value.get("http").is_some() => (raw.control, None),
            _ => (None, raw.control),
        };
        let command = match raw.run.as_ref().or(raw.check.as_ref()) {
            Some(value) => Some(parse_command(
                value.clone(),
                http_control,
                rejected.as_ref(),
            )?),
            None if command_control.is_some() => {
                return Err(serde::de::Error::custom(
                    "'control' goes on a 'run' or 'check' step, beside an 'http' request or a \
                     command with 'rejected'",
                ));
            }
            None => None,
        };
        if let Some(Command::Log(_)) = &command
            && !bind.is_empty()
        {
            return Err(serde::de::Error::custom(
                "'bind' binds a command's stdout, and a 'log' step has none",
            ));
        }
        if let Some(Command::Http(_)) = &command {
            if !bind.is_empty() {
                return Err(serde::de::Error::custom(
                    "'bind' binds a command's stdout, and an 'http' request has none",
                ));
            }
            if remains.is_some() && rejected.is_some() {
                return Err(serde::de::Error::custom(
                    "'remains' and 'rejected' contradict each other: a request that gets no \
                     answer has nothing to keep matching",
                ));
            }
        }

        // Counted rather than matched as a tuple: the tuple arms would outnumber the cases they
        // describe, and what the reader needs is the "exactly one" rule.
        let kinds = [
            raw.manifests.is_some(),
            raw.run.is_some(),
            raw.check.is_some(),
            raw.helm.is_some(),
            raw.patch.is_some(),
            raw.delete.is_some(),
            raw.operators.is_some(),
            raw.operator.is_some(),
        ];
        if kinds.iter().filter(|present| **present).count() != 1 {
            return Err(serde::de::Error::custom(
                "a step must have exactly one of 'manifests', 'run', 'check', 'helm', 'patch', \
                 'delete', 'operators' or 'operator'",
            ));
        }

        let service_account = raw
            .service_account
            .as_deref()
            .map(parse_service_account)
            .transpose()
            .map_err(serde::de::Error::custom)?;
        if service_account.is_some() {
            if raw.helm.is_some() || raw.operators.is_some() || raw.operator.is_some() {
                return Err(serde::de::Error::custom(
                    "'as' goes on a 'manifests', 'patch', 'delete', 'run' or 'check' step, whose \
                     requests or command jig can make with another identity",
                ));
            }
            match &command {
                Some(Command::Program(_)) => {
                    return Err(serde::de::Error::custom(
                        "'as' does not go on a 'program', which runs as its pod's ServiceAccount: \
                         jig's kubectl exec is not the identity under test. Set \
                         'serviceAccountName' on the pod instead",
                    ));
                }
                Some(Command::Http(_)) => {
                    return Err(serde::de::Error::custom(
                        "'as' does not go on an 'http' request, which is sent from its pod: the \
                         request carries the credentials the step gives it, not jig's",
                    ));
                }
                Some(Command::Log(_)) => {
                    return Err(serde::de::Error::custom(
                        "'as' does not go on a 'log' step: a log jig may not read would look \
                         like a log without the lines",
                    ));
                }
                Some(Command::Shell(_)) | None => {}
            }
        }

        let control = match (&command, command_control) {
            (_, None) => None,
            (Some(Command::Log(_)), Some(_)) => {
                return Err(serde::de::Error::custom(
                    "'control' does not go on a 'log' step, which reads and sends nothing",
                ));
            }
            (Some(command), Some(_)) if rejected.is_none() => {
                return Err(serde::de::Error::custom(format!(
                    "'control' beside a command goes with 'rejected': it is the changed command \
                     that has to succeed before the refusal of '{}' is believed. A command that \
                     has to succeed shows that itself",
                    short_command(&command.describe())
                )));
            }
            (Some(command), Some(value)) => Some(
                parse_command_control(command, &value, service_account.as_ref())
                    .map_err(serde::de::Error::custom)?,
            ),
            (None, Some(_)) => unreachable!("a control without a command was refused above"),
        };

        if let Some(value) = raw.operators {
            if remains.is_some() {
                return Err(serde::de::Error::custom(
                    "'remains' is not valid on an 'operators' step, which changes the operators \
                     once",
                ));
            }
            if raw.recreated.is_some() {
                return Err(serde::de::Error::custom(
                    "'recreated' is only valid on a 'delete' step, which records what it deleted",
                ));
            }
            if value.get("install").is_some() {
                return Err(serde::de::Error::custom(
                    "'install' goes on the case's 'operators:'. The step moves the operators the \
                     case installed to another release",
                ));
            }
            let parsed: RawOperatorsStep = yaml_serde::from_value(value).map_err(|e| {
                serde::de::Error::custom(format!("an 'operators' step needs 'release': {e}"))
            })?;
            return Ok(Self::Operators(OperatorsStep {
                release: parsed.release,
                action: OperatorsAction::Upgrade,
                timeout,
            }));
        }

        if let Some(target) = raw.delete {
            if remains.is_some() {
                return Err(serde::de::Error::custom(
                    "'remains' is not valid on a 'delete' step, which deletes once: 'recreated' \
                     says the objects have to come back",
                ));
            }
            validate_delete_target(&target).map_err(serde::de::Error::custom)?;
            if raw.recreated.is_some_and(|window| window.is_zero()) {
                return Err(serde::de::Error::custom(
                    "'recreated: 0s' leaves no time for anything to come back",
                ));
            }
            return Ok(Self::Delete(DeleteStep {
                target,
                timeout,
                recreated: raw.recreated,
                service_account,
            }));
        }
        if raw.recreated.is_some() {
            return Err(serde::de::Error::custom(
                "'recreated' is only valid on a 'delete' step, which records what it deleted",
            ));
        }

        if let Some(value) = raw.operator {
            if remains.is_some() {
                return Err(serde::de::Error::custom(
                    "'remains' is not valid on an 'operator' step, which stops or starts the \
                     operator once",
                ));
            }
            let parsed: RawOperatorStep = yaml_serde::from_value(value).map_err(|e| {
                serde::de::Error::custom(format!(
                    "an 'operator' step is 'stop: <operator>' or 'start: <operator>': {e}"
                ))
            })?;
            let (operator, action) = match (parsed.stop, parsed.start) {
                (Some(operator), None) => (operator, OperatorAction::Stop),
                (None, Some(operator)) => (operator, OperatorAction::Start),
                _ => {
                    return Err(serde::de::Error::custom(
                        "an 'operator' step has exactly one of 'stop' or 'start'",
                    ));
                }
            };
            if operator.is_empty() {
                return Err(serde::de::Error::custom(
                    "an 'operator' step names no operator",
                ));
            }
            return Ok(Self::Operator(OperatorStep {
                operator,
                action,
                timeout,
            }));
        }

        if let Some(path) = raw.manifests {
            if remains.is_some() && rejected.is_some() {
                return Err(serde::de::Error::custom(
                    "'remains' and 'rejected' contradict each other: a refused object is not there \
                     to keep matching",
                ));
            }
            return Ok(Self::Manifests(ManifestsStep {
                path,
                timeout,
                remains,
                rejected,
                service_account,
            }));
        }

        if raw.check.is_some() {
            if remains.is_some() && rejected.is_some() {
                return Err(serde::de::Error::custom(
                    "'remains' and 'rejected' contradict each other: a check that has to be \
                     refused has nothing to keep passing",
                ));
            }
            return Ok(Self::Check(CheckStep {
                command: command.expect("a 'check' step has its command parsed above"),
                timeout,
                remains,
                rejected,
                bind,
                service_account,
                control,
            }));
        }

        // `run:` executes once and reports, so there is nothing to keep being true. Rejected rather
        // than ignored: a `remains:` that silently does nothing is the vacuous assertion this whole
        // feature exists to remove. Same for `helm:`, which installs once.
        if raw.run.is_some() {
            if remains.is_some() {
                return Err(serde::de::Error::custom(
                    "'remains' is not valid on a 'run' step, which executes once: use 'check' if \
                     the command should keep passing",
                ));
            }
            return Ok(Self::Run(RunStep {
                command: command.expect("a 'run' step has its command parsed above"),
                timeout,
                rejected,
                bind,
                service_account,
                control,
            }));
        }

        if let Some(body) = raw.patch {
            if remains.is_some() {
                return Err(serde::de::Error::custom(
                    "'remains' is not valid on a 'patch' step, which applies once: assert what \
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
            if status {
                validate_status_patch(&body).map_err(serde::de::Error::custom)?;
            }
            return Ok(Self::Patch(PatchStep {
                body,
                timeout,
                rejected,
                service_account,
                status,
            }));
        }

        let value = raw
            .helm
            .expect("exactly one kind must be present, as checked above");
        if remains.is_some() {
            return Err(serde::de::Error::custom(
                "'remains' is not valid on a 'helm' step, which installs once: assert what the \
                 chart produced instead",
            ));
        }
        if value.get("timeout").is_some() {
            return Err(serde::de::Error::custom(
                "'timeout' goes beside 'helm:', as on every other step, not inside it",
            ));
        }
        let mut step: HelmStep = yaml_serde::from_value(value).map_err(|e| {
            serde::de::Error::custom(format!(
                "a 'helm' step needs 'release' and 'chart' (optionally 'repo', 'version', \
                 'values'): {e}"
            ))
        })?;
        // Checked here rather than at install time so `jig render` catches it, and because an
        // unpinned chart is the kind of mistake whose cost arrives weeks later.
        if step.repo.is_some() && step.version.is_none() {
            return Err(serde::de::Error::custom(format!(
                "helm release '{}' sets 'repo' but no 'version': pin the chart, or the test stops \
                 being reproducible the next time the repo publishes",
                step.release
            )));
        }
        step.timeout = timeout;
        Ok(Self::Helm(step))
    }
}

/// A string is a shell command. A mapping is a program in a pod, with `http:` a request, or with
/// `log:` a container's log.
fn parse_command<E: serde::de::Error>(
    value: yaml_serde::Value,
    control: Option<yaml_serde::Value>,
    rejected: Option<&Refusal>,
) -> std::result::Result<Command, E> {
    if value.get("log").is_some() {
        if value.get("http").is_some() || value.get("program").is_some() {
            return Err(serde::de::Error::custom(
                "'log' reads a container's log, and does not go together with 'http' or 'program'",
            ));
        }
        return crate::log::LogStep::parse(&value, rejected)
            .map(Command::Log)
            .map_err(serde::de::Error::custom);
    }
    if value.get("http").is_some() {
        return crate::http::HttpStep::parse(value, control, rejected)
            .map(Command::Http)
            .map_err(serde::de::Error::custom);
    }
    match value {
        yaml_serde::Value::String(command) => Ok(Command::Shell(command)),
        mapping @ yaml_serde::Value::Mapping(_) => yaml_serde::from_value(mapping)
            .map(Command::Program)
            .map_err(|e| {
                serde::de::Error::custom(format!(
                    "a mapping under 'run'/'check' is a program in a pod and needs 'program' and \
                     'pod' (optionally 'container' and 'args'), a request with 'http', or a log \
                     with 'log': {e}"
                ))
            }),
        other => Err(serde::de::Error::custom(format!(
            "'run'/'check' takes a shell command as a string, or a mapping to run a program in a \
             pod, got {other:?}"
        ))),
    }
}

/// A step label is one row of a subtree, not the command.
///
/// The first line, cut short: enough to tell which step this is. The failure report prints the
/// command in full.
fn short_command(text: &str) -> String {
    const MAX: usize = 44;
    let line = text.lines().next().unwrap_or(text).trim();
    match line.char_indices().nth(MAX) {
        Some((cut, _)) => format!("{}…", line[..cut].trim_end()),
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
    if s.is_empty() {
        return Err("empty duration".to_string());
    }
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
            // Checked: a config-supplied number times 3600 overflows a u64, which panics in a
            // debug build and wraps to a nonsense deadline in a release one.
            let seconds = match c {
                'h' => n.checked_mul(3600),
                'm' => n.checked_mul(60),
                's' => Some(n),
                _ => return Err(format!("unknown duration unit: {c}")),
            };
            total_secs = seconds
                .and_then(|seconds| total_secs.checked_add(seconds))
                .ok_or_else(|| format!("duration is too large: {s}"))?;
        }
    }
    if !current_num.is_empty() {
        return Err(format!("trailing number without unit in duration: {s}"));
    }
    Ok(Duration::from_secs(total_secs))
}

#[derive(Debug, Clone)]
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

/// Where `--test-directory` is looked for when it is not given, in order: the current directory, an
/// operator repository's `tests/` beside kuttl's `test-definition.yaml`, and a `tests/jig/` kept
/// apart from the kuttl suite.
pub const TEST_DIRECTORY_SEARCH: [&str; 3] = [".", "tests", "tests/jig"];

/// The first of [`TEST_DIRECTORY_SEARCH`] that has a `jig.yaml` under `base`, spelled as it is
/// there, so relative to `base` rather than joined to it.
pub fn find_test_directory(base: &Path) -> Option<PathBuf> {
    TEST_DIRECTORY_SEARCH
        .iter()
        .map(PathBuf::from)
        .find(|directory| base.join(directory).join("jig.yaml").is_file())
}

pub fn parse_duration_str(s: &str) -> Result<Duration> {
    parse_duration(s).map_err(|e| anyhow::anyhow!(e))
}
