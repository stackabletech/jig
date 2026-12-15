use std::{
    collections::{BTreeMap, HashMap},
    io::IsTerminal,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

mod printer;

use anyhow::Context;
use clap::{Parser, Subcommand, ValueEnum};
use jig_core::{
    config::{
        Config, RunConfig, RunSelection, Scenario, TEST_DIRECTORY_SEARCH, TestCase,
        command_line_overrides, discover_test_cases, find_test_directory, parse_duration_str,
        resolve_dimensions, run_combinations, select_run,
    },
    errln,
    executor::{CleanupMode, RunOptions, Runner},
    facts::ClusterFacts,
    kube_reactor::KubeReactor,
    matrix_runner::{MatrixOptions, MatrixRunner, dimension_pairs},
    operators::RunOperators,
    out, outln,
    reactor::ProbeFailureKind,
    report::{RunReport, RunSummary, StopSummary},
    style::{ColorChoice, Style},
    telemetry::Telemetry,
};
use printer::{MatrixPrinter, SinglePrinter};

const WHAT: &str = "What runs";
const HOW: &str = "How it runs";
const CLEANUP: &str = "Cleanup";
const OUTPUT: &str = "Output and reports";
const REFERENCE: &str = "Every flag, and the language of jig.yaml and a case, as this binary \
                         understands them: `jig docs` for the index, `jig docs <words>` for a section";

#[derive(Parser)]
#[command(
    name = "jig",
    version,
    about = "Kubernetes integration test runner",
    after_help = REFERENCE
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
#[expect(
    clippy::large_enum_variant,
    reason = "clap constructs this once per process from argv; boxing a variant would trade a \
              readable subcommand definition for an allocation nobody measures"
)]
#[expect(
    rustdoc::invalid_html_tags,
    reason = "the doc comments are clap's help text, whose `<image>` placeholder is no HTML tag"
)]
enum Commands {
    /// Run test cases
    #[command(after_help = REFERENCE)]
    Run(RunArgs),

    /// Remove what earlier runs left on the cluster: their namespaces and cluster-scoped objects
    #[command(group = clap::ArgGroup::new("target").required(true).args(["run", "all"]))]
    Cleanup {
        /// The run whose leftovers to remove, as the startup block and a run's last line print it
        #[arg(long, value_name = "ID")]
        run: Option<String>,

        /// Everything jig created on the cluster, including what a run still going is using. Needs
        /// --yes unless --dry-run
        #[arg(long)]
        all: bool,

        /// Confirm --all
        #[arg(long)]
        yes: bool,

        /// List what would be removed, and remove nothing
        #[arg(long)]
        dry_run: bool,

        /// How long to wait for the namespaces, which are torn down at the same time, to go
        #[arg(long, default_value = "10m", value_parser = parse_duration_arg)]
        cleanup_timeout: std::time::Duration,

        /// The kubeconfig context to use rather than its current one. Every command cleanup starts
        /// gets a copy of the kubeconfig pinned to it, so changing the current context meanwhile
        /// changes nothing
        #[arg(long, value_name = "NAME")]
        context: Option<String>,

        /// Colour output: auto (a terminal, and NO_COLOR unset), always, or never
        #[arg(long, value_enum, default_value = "auto")]
        color: ColorArg,
    },

    /// List available test cases
    List {
        #[command(subcommand)]
        what: ListCommands,
    },

    /// Print the suite as one JSON document: its cases, dimensions, presets, operators and `jig run`'s
    /// flags, for a tool that builds command lines. Reads only files under the test directory,
    /// executes nothing and needs no cluster
    #[command(after_help = REFERENCE)]
    Describe {
        /// Directory holding jig.yaml and one directory per case (default: the first of ., tests
        /// and tests/jig that has a jig.yaml)
        #[arg(long)]
        test_directory: Option<PathBuf>,

        /// Path to jig.yaml config (default: jig.yaml inside --test-directory)
        #[arg(long)]
        config: Option<PathBuf>,
    },

    /// Check every case for problems that need no cluster
    #[command(after_help = REFERENCE)]
    Lint {
        /// Directory holding jig.yaml and one directory per case (default: the first of ., tests
        /// and tests/jig that has a jig.yaml)
        #[arg(long)]
        test_directory: Option<PathBuf>,

        /// Path to jig.yaml config (default: jig.yaml inside --test-directory)
        #[arg(long)]
        config: Option<PathBuf>,

        /// Exit non-zero on warnings too, which is what CI usually wants
        #[arg(long)]
        deny_warnings: bool,

        /// Colour output: auto (a terminal, and NO_COLOR unset), always, or never
        #[arg(long, value_enum, default_value = "auto")]
        color: ColorArg,
    },
    /// Print jig's documentation as built into this binary: an index, a whole page, or the
    /// sections whose heading contains the words given
    Docs {
        /// `reference`, `operations`, or words that all occur in a heading, in any order, such as
        /// `jig docs upgrade test`. Without one, the index of both pages
        topic: Vec<String>,
    },

    /// Render templates for a test case (dry-run, no cluster needed)
    #[command(after_help = REFERENCE)]
    Render {
        /// Test case to render
        #[arg(long)]
        case: String,

        /// Path to jig.yaml config (default: jig.yaml inside --test-directory)
        #[arg(long)]
        config: Option<PathBuf>,

        /// Directory holding jig.yaml and one directory per case (default: the first of ., tests
        /// and tests/jig that has a jig.yaml)
        #[arg(long)]
        test_directory: Option<PathBuf>,

        /// Set dimension values. Repeatable, and comma-separated so a whole combination from
        /// `jig list cases --expanded` pastes in one go:
        /// --set use_server_tls=true,zookeeper_version=3.9.4
        #[arg(long = "set", value_parser = parse_key_value, value_delimiter = ',')]
        sets: Vec<(String, String)>,

        /// Add a value jig.yaml does not declare to a dimension's values for this run. Repeatable:
        /// --add zookeeper_version=3.9.7. It runs wherever the run expands the dimension. Add
        /// --set zookeeper_version=3.9.7 to run it alone
        #[arg(long = "add", value_parser = parse_key_value)]
        adds: Vec<(String, String)>,

        /// Give a `type: image` dimension a custom image, for every version or for one:
        /// --image zookeeper_version=oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev or
        /// --image zookeeper_version=3.9.5=<image>, repeatable
        #[arg(long = "image", value_parser = parse_key_value)]
        images: Vec<(String, String)>,
    },
}

#[derive(clap::Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one field per switch on the command line"
)]
#[expect(
    rustdoc::invalid_html_tags,
    reason = "the doc comments are clap's help text, whose `<PATH>`, `<image>`, `<n>` and \
              `<namespace>` placeholders are no HTML tags"
)]
struct RunArgs {
    /// Directory holding jig.yaml and one directory per case (default: the first of ., tests
    /// and tests/jig that has a jig.yaml)
    #[arg(help_heading = WHAT, long)]
    test_directory: Option<PathBuf>,

    /// Path to jig.yaml config (default: jig.yaml inside --test-directory)
    #[arg(help_heading = WHAT, long)]
    config: Option<PathBuf>,

    /// Run only this case. Repeatable to run several, in the suite's order; each runs its
    /// default combination unless --all or --preset is given. An unknown or repeated name, or a
    /// preset with cases:, is refused
    #[arg(help_heading = WHAT, long, value_name = "NAME")]
    case: Vec<String>,

    /// Run all dimension combinations
    #[arg(help_heading = WHAT, long)]
    all: bool,

    /// Use a named preset (implies --all for unpinned dimensions)
    #[arg(help_heading = WHAT, long, value_name = "NAME")]
    preset: Option<String>,

    /// Set dimension values. Repeatable, and comma-separated so a whole combination from
    /// `jig list cases --expanded` pastes in one go:
    /// --set use_server_tls=true,zookeeper_version=3.9.4
    #[arg(help_heading = WHAT, long = "set", value_name = "DIMENSION=VALUE", value_parser = parse_key_value, value_delimiter = ',')]
    sets: Vec<(String, String)>,

    /// Add a value jig.yaml does not declare to a dimension's values for this run. Repeatable:
    /// --add zookeeper_version=3.9.7. It runs wherever the run expands the dimension. Add
    /// --set zookeeper_version=3.9.7 to run it alone
    #[arg(help_heading = WHAT, long = "add", value_name = "DIMENSION=VALUE", value_parser = parse_key_value)]
    adds: Vec<(String, String)>,

    /// Give a `type: image` dimension a custom image, for every version or for one:
    /// --image zookeeper_version=oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev or
    /// --image zookeeper_version=3.9.5=<image>, repeatable
    #[arg(help_heading = WHAT, long = "image", value_name = "DIMENSION=[VERSION=]IMAGE", value_parser = parse_key_value)]
    images: Vec<(String, String)>,

    /// The kubeconfig context to run against rather than its current one. Every command the run
    /// starts gets a copy of the kubeconfig pinned to it, so changing the current context mid-run
    /// changes nothing
    #[arg(help_heading = WHAT, long, value_name = "NAME")]
    context: Option<String>,

    /// Override a detected cluster fact (repeatable, e.g. --fact openshift=true)
    #[arg(help_heading = WHAT, long = "fact", value_name = "FACT=VALUE", value_parser = parse_key_value)]
    facts: Vec<(String, String)>,

    /// Install this version of an operator jig.yaml's `operators:` lists, rather than the one it
    /// names. Repeatable: --operator zookeeper=0.0.0-pr123
    #[arg(help_heading = WHAT, long = "operator", value_name = "NAME=VERSION", value_parser = parse_key_value, conflicts_with = "skip_release")]
    operator_versions: Vec<(String, String)>,

    /// Leave an operator jig.yaml's `operators:` lists to whatever the cluster runs, such as a
    /// local build. Repeatable
    #[arg(help_heading = WHAT, long = "skip-operator", value_name = "NAME", conflicts_with = "skip_release")]
    skip_operators: Vec<String>,

    /// Install none of jig.yaml's `operators:`, and test against what the cluster runs
    #[arg(help_heading = WHAT, long)]
    skip_release: bool,

    /// Install jig.yaml's `operators:` at the versions this SDP release names rather than those
    /// jig.yaml gives: --release 26.11. --operator still replaces one
    #[arg(help_heading = WHAT, long, value_name = "SDP_RELEASE", conflicts_with = "skip_release")]
    release: Option<String>,

    /// Run the i-th of n parts of the run, to spread it over n clusters with the same flags:
    /// --shard 2/4. Every n-th combination, in the order the plan lists them
    #[arg(help_heading = WHAT, long, value_name = "I/N", value_parser = jig_core::shard::Shard::parse)]
    shard: Option<jig_core::shard::Shard>,

    /// Number of combinations to run at once
    #[arg(help_heading = HOW, long, value_name = "N", default_value = "1", value_parser = parse_parallel)]
    parallel: usize,

    /// Run every selected combination N times, each in its own namespace, to measure a flaky
    /// failure
    #[arg(help_heading = HOW, long, value_name = "N", default_value = "1", value_parser = parse_repeat)]
    repeat: usize,

    /// Default task deadline, for tasks that declare no `timeout:` (e.g. 5m, 30s)
    #[arg(help_heading = HOW, long, value_name = "DURATION", default_value = "5m", value_parser = parse_duration_arg)]
    timeout: std::time::Duration,

    /// Cap every task deadline, including one a case declares for itself (e.g. 2m). For
    /// checking that something fails at all, not for a real run.
    #[arg(help_heading = HOW, long, value_name = "DUR", value_parser = parse_duration_arg)]
    max_timeout: Option<std::time::Duration>,

    /// Assertion poll interval (e.g. 5s)
    #[arg(help_heading = HOW, long, value_name = "DURATION", default_value = "5s", value_parser = parse_duration_arg)]
    poll_interval: std::time::Duration,

    /// Stop on first failure
    #[arg(help_heading = HOW, long)]
    fail_fast: bool,

    /// Before a failed combination's teardown, print its namespaces and how to inspect them, and
    /// wait: Enter tears down and goes on, Ctrl+C keeps the namespaces and stops the run. Needs a
    /// terminal on stdin, and --parallel 1
    #[arg(help_heading = HOW, long)]
    pause_on_failure: bool,

    /// Disable assertions (demo mode)
    #[arg(help_heading = HOW, long)]
    no_assertions: bool,

    /// When to tear down the test namespace. Defaults to keeping failed namespaces, because
    /// jig runs against throwaway clusters, and a failure is when you want to look at the
    /// pods.
    #[arg(help_heading = CLEANUP, long, default_value = "on-success")]
    cleanup: CleanupArg,

    /// Timeout for the ordered teardown, including waiting for the namespace to go (e.g. 10m)
    #[arg(help_heading = CLEANUP, long, value_name = "DURATION", default_value = "10m", value_parser = parse_duration_arg)]
    cleanup_timeout: std::time::Duration,

    /// auto: a live status block when stdout is a terminal. plain: one line per event, which is
    /// what CI wants
    #[arg(help_heading = OUTPUT, long, value_enum, default_value = "auto")]
    progress: ProgressArg,

    /// Colour output: auto (a terminal, and NO_COLOR unset), always, or never
    #[arg(help_heading = OUTPUT, long, value_enum, default_value = "auto")]
    color: ColorArg,

    /// Keep output from passing tasks in the failure report
    #[arg(help_heading = OUTPUT, long)]
    verbose: bool,

    /// Write machine-readable results to this path. Kept off stdout so it cannot interleave
    /// with the live output.
    #[arg(help_heading = OUTPUT, long, value_name = "PATH")]
    report_json: Option<PathBuf>,

    /// Write the results as JUnit XML to this path, one testcase per combination, for CI
    /// systems that show test results natively.
    #[arg(help_heading = OUTPUT, long, value_name = "PATH")]
    report_junit: Option<PathBuf>,

    /// Write the results as GitHub-flavoured Markdown to this path, to post on a pull request
    /// or an issue: gh pr comment <n> --body-file <PATH>
    #[arg(help_heading = OUTPUT, long, value_name = "PATH")]
    report_markdown: Option<PathBuf>,

    /// When a combination fails, or for every combination under --dump-on always, write its
    /// namespace's objects, events and container logs to <PATH>/<namespace>/ before teardown.
    /// Secrets are written without their values.
    #[arg(help_heading = OUTPUT, long, value_name = "PATH")]
    dump_dir: Option<PathBuf>,

    /// Which combinations --dump-dir saves. failure: only a combination in which a task failed.
    /// always: every combination, passed ones too, for evidence that a run passed for the right
    /// reason
    #[arg(help_heading = OUTPUT, long, value_enum, default_value = "failure", requires = "dump_dir")]
    dump_on: DumpOnArg,

    /// Export OpenTelemetry spans for this run to an OTLP endpoint (e.g.
    /// http://localhost:4318). Also enabled by OTEL_EXPORTER_OTLP_ENDPOINT, in which case pass
    /// this with no value to use it.
    #[arg(help_heading = OUTPUT, long, value_name = "URL", num_args = 0..=1, default_missing_value = "")]
    otlp: Option<String>,
}

#[derive(Subcommand)]
enum ListCommands {
    /// List test cases
    Cases {
        /// Directory holding jig.yaml and one directory per case (default: the first of ., tests
        /// and tests/jig that has a jig.yaml)
        #[arg(long)]
        test_directory: Option<PathBuf>,

        /// Path to jig.yaml config (default: jig.yaml inside --test-directory)
        #[arg(long)]
        config: Option<PathBuf>,

        /// Filter to a specific test case
        #[arg(long)]
        case: Option<String>,

        /// Show all expanded dimension combinations
        #[arg(long)]
        expanded: bool,

        /// Use a named preset to filter cases and pin dimensions
        #[arg(long)]
        preset: Option<String>,
    },
    /// List dimensions, their values and which cases use them
    Dimensions {
        /// Directory holding jig.yaml and one directory per case (default: the first of ., tests
        /// and tests/jig that has a jig.yaml)
        #[arg(long)]
        test_directory: Option<PathBuf>,

        /// Path to jig.yaml config (default: jig.yaml inside --test-directory)
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

/// Builds the span exporter, if this run was asked to export.
///
/// `--otlp` with no value means "use OTEL_EXPORTER_OTLP_ENDPOINT". A build failure is fatal. An
/// unreachable collector is not detectable here and appears later, from the exporter thread.
fn telemetry_for(otlp: Option<&String>, case: &str) -> anyhow::Result<Option<Arc<Telemetry>>> {
    let Some(endpoint) = otlp else {
        return Ok(None);
    };
    Ok(Some(Arc::new(Telemetry::new(
        case,
        otlp_endpoint(endpoint),
    )?)))
}

fn otlp_endpoint(flag: &str) -> Option<&str> {
    match flag.trim() {
        "" => None,
        url => Some(url),
    }
}

/// The line that turns a listed combination into a command you can run.
///
/// A real combination and not a template, and the *default* one rather than the first.
fn run_hint(plan: &jig_core::plan::Plan, directory_flag: &str) -> String {
    let Some(case) = plan.cases.first() else {
        return String::new();
    };
    let sets: String = case
        .combinations
        .iter()
        .find(|combination| combination.is_default)
        .or_else(|| case.combinations.first())
        .filter(|combination| !combination.dimensions.is_empty())
        .map_or_default(|combination| format!(" --set {}", combination.label()));

    format!(
        "To run one combination, paste its line after --set:\n  jig run{directory_flag} --case \
         {}{sets}\n\n",
        case.name
    )
}

/// A dimension value as a line in a listing.
///
/// An `image` dimension's value is a mapping. Its custom image is shown beside the version.
fn describe_dimension_value(value: &yaml_serde::Value) -> String {
    match value {
        yaml_serde::Value::Mapping(map) => {
            let version = map.get("version").and_then(|v| v.as_str()).unwrap_or("?");
            match map.get("custom_image").and_then(|v| v.as_str()) {
                Some(image) => format!("{version}  (custom image: {image})"),
                None => version.to_string(),
            }
        }
        yaml_serde::Value::String(text) => text.clone(),
        other => yaml_serde::to_string(other)
            .unwrap_or_default()
            .trim()
            .to_string(),
    }
}

/// Defaults to `<test-directory>/jig.yaml`, mirroring where `test-definition.yaml` sits in an
/// operator repo.
fn config_path(config: Option<PathBuf>, test_directory: &Path) -> PathBuf {
    config.unwrap_or_else(|| test_directory.join("jig.yaml"))
}

/// Exits refusing the command when `test_directory` has no `jig.yaml` but is recognisably a case,
/// or holds test directories of its own, saying which directory to pass instead. Does nothing when
/// `--config` names the config, or when neither is true and the missing file is the error.
fn refuse_wrong_test_directory(test_directory: &Path, config: Option<&Path>) {
    if config.is_some() || test_directory.join("jig.yaml").exists() {
        return;
    }
    if let (Some(parent), Some(name)) = (test_directory.parent(), test_directory.file_name())
        && test_directory
            .join(format!("{}.yaml", name.to_string_lossy()))
            .exists()
    {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        errln!(
            "{} is a case. Run it with --test-directory {} --case {}",
            test_directory.display(),
            parent.display(),
            name.to_string_lossy()
        );
        exit(EXIT_REFUSED);
    }
    let inner = test_directories_in(test_directory);
    if inner.is_empty() {
        return;
    }
    errln!(
        "{} has no jig.yaml, so it is not a test directory. These are: {}. Pass one with \
         --test-directory",
        test_directory.display(),
        inner.join(", ")
    );
    exit(EXIT_REFUSED);
}

/// The directories inside `directory` that have a `jig.yaml`, sorted.
fn test_directories_in(directory: &Path) -> Vec<String> {
    let mut inner: Vec<String> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join("jig.yaml").exists())
        .map(|path| path.display().to_string())
        .collect();
    inner.sort();
    inner
}

/// The `--test-directory` a printed command needs to run from the directory jig was run in. A
/// directory found by searching needs none, because the same search finds it again.
fn test_directory_flag(test_directory: &Path, found: bool) -> String {
    if found {
        String::new()
    } else {
        format!(" --test-directory {}", test_directory.display())
    }
}

/// `--test-directory` when it was given, or else the first directory of the search that has a
/// `jig.yaml`, and whether it was found by searching. Exits refusing the command when it was not
/// given and the search finds nothing.
fn test_directory_or_search(flag: Option<PathBuf>) -> (PathBuf, bool) {
    if let Some(directory) = flag {
        return (directory, false);
    }
    if let Some(directory) = find_test_directory(Path::new(".")) {
        return (directory, true);
    }
    let [first, second, third] = TEST_DIRECTORY_SEARCH;
    // The jig repository's own `tests/` holds a test directory per operator.
    let suggestion = match test_directories_in(Path::new("tests")).as_slice() {
        [] => "Pass the directory holding it with --test-directory".to_string(),
        inner => format!(
            "These have one: {}. Pass one with --test-directory",
            inner.join(", ")
        ),
    };
    errln!("No jig.yaml in {first}, {second} or {third}. {suggestion}");
    exit(EXIT_REFUSED);
}

#[derive(Clone, ValueEnum)]
enum CleanupArg {
    Always,
    OnSuccess,
    Never,
}

/// Only reached for the non-default modes, which is why `on-success` says nothing about keeping a
/// failed namespace: that is what the startup block is not printing.
/// Why `--pause-on-failure` cannot run, if it cannot. A run without a terminal on stdin would wait
/// for an Enter nobody can press, which in CI is a job that hangs until its own timeout.
fn pause_refusal(stdin_is_terminal: bool, parallel: usize) -> Option<String> {
    if !stdin_is_terminal {
        return Some(
            "--pause-on-failure waits for Enter, and stdin is not a terminal, so nothing could \
             answer it"
                .to_string(),
        );
    }
    if parallel > 1 {
        return Some(format!(
            "--pause-on-failure pauses one combination at a time, and --parallel {parallel} would \
             run others on while it waits. Use --parallel 1"
        ));
    }
    None
}

/// What the prompt of `--pause-on-failure` says the two keys do under `mode`.
fn pause_prompt(mode: CleanupMode) -> String {
    let enter = match mode {
        CleanupMode::Always => "Enter deletes the namespaces and goes on",
        CleanupMode::OnSuccess => {
            "Enter goes on, and --cleanup on-success keeps the namespaces as it keeps any failed one"
        }
        CleanupMode::Never => "Enter goes on, and --cleanup never keeps the namespaces",
    };
    format!("{enter}. Ctrl+C keeps them and stops the run")
}

fn cleanup_description(mode: CleanupMode) -> &'static str {
    match mode {
        CleanupMode::Always => "always (--cleanup always): failed namespaces are deleted too",
        CleanupMode::OnSuccess => "on-success",
        CleanupMode::Never => "never (--cleanup never): namespaces are left behind",
    }
}

impl From<CleanupArg> for CleanupMode {
    fn from(arg: CleanupArg) -> Self {
        match arg {
            CleanupArg::Always => Self::Always,
            CleanupArg::OnSuccess => Self::OnSuccess,
            CleanupArg::Never => Self::Never,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DumpOnArg {
    Failure,
    Always,
}

impl From<DumpOnArg> for jig_core::dump::DumpOn {
    fn from(arg: DumpOnArg) -> Self {
        match arg {
            DumpOnArg::Failure => Self::Failure,
            DumpOnArg::Always => Self::Always,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ProgressArg {
    Auto,
    Plain,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ColorArg {
    Auto,
    Always,
    Never,
}

impl From<ColorArg> for ColorChoice {
    fn from(arg: ColorArg) -> Self {
        match arg {
            ColorArg::Auto => Self::Auto,
            ColorArg::Always => Self::Always,
            ColorArg::Never => Self::Never,
        }
    }
}

/// The files `--report-json`, `--report-junit` and `--report-markdown` name.
struct ReportPaths {
    json: Option<PathBuf>,
    junit: Option<PathBuf>,
    markdown: Option<PathBuf>,
}

impl ReportPaths {
    fn any(&self) -> bool {
        self.json.is_some() || self.junit.is_some() || self.markdown.is_some()
    }
}

/// The reports, written to files rather than stdout so they cannot interleave with the live output
/// of a parallel run.
///
/// Every one is attempted before a failure is returned, so a bad path for one does not cost the
/// others.
fn write_reports(
    paths: &ReportPaths,
    reports: &[RunReport],
    opts: &RunOptions,
    stopped: Option<StopSummary>,
    context: &jig_core::markdown::RunContext,
) -> anyhow::Result<()> {
    let namespace_kept = keeps_failed_namespaces(opts.cleanup);
    let mut failures = Vec::new();
    if let Some(path) = &paths.markdown {
        let markdown = jig_core::markdown::render(reports, stopped.as_ref(), context);
        match write_creating_parents(path, markdown.as_bytes()) {
            Ok(()) => outln!("\n  Markdown written to {}", path.display()),
            Err(e) => failures.push(format!("failed to write {}: {e}", path.display())),
        }
    }
    if let Some(path) = &paths.junit {
        let xml = jig_core::junit::render(
            &opts.run_id,
            reports,
            namespace_kept,
            stopped.as_ref(),
            context.shard.as_deref(),
            context.release.as_deref(),
        );
        match write_creating_parents(path, xml.as_bytes()) {
            Ok(()) => outln!("\n  JUnit XML written to {}", path.display()),
            Err(e) => failures.push(format!("failed to write {}: {e}", path.display())),
        }
    }
    if let Some(path) = &paths.json {
        let mut summary = RunSummary::from_reports(
            &opts.run_id,
            reports,
            namespace_kept,
            stopped,
            context.operators.clone(),
        );
        summary.shard.clone_from(&context.shard);
        summary.release.clone_from(&context.release);
        let json = serde_json::to_string_pretty(&summary)?;
        match write_creating_parents(path, (json + "\n").as_bytes()) {
            Ok(()) => outln!("\n  results written to {}", path.display()),
            Err(e) => failures.push(format!("failed to write {}: {e}", path.display())),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(failures.join("\n")))
    }
}

fn write_creating_parents(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, contents)
}

/// Why the run ended before everything ran, and what it did not run.
fn stop_notice(reason: &str, combinations: usize, cases: usize, style: Style) -> String {
    let not_run: Vec<String> = [(combinations, "combination"), (cases, "case")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}{}", if n == 1 { "" } else { "s" }))
        .collect();
    let not_started = if not_run.is_empty() {
        String::new()
    } else {
        format!(
            "\n  It would fail what is left the same way, so jig did not start {}",
            not_run.join(" and ")
        )
    };
    format!(
        "{} {}{not_started}\n",
        style.red("run stopped:"),
        jig_core::output::sanitize(reason)
    )
}

/// Ctrl+C or a SIGTERM, whichever arrives first.
///
/// SIGTERM as well as SIGINT, because CI kills a run rather than a human pressing anything.
async fn wait_for_stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        // Without SIGTERM we still honour Ctrl+C rather than giving up on both.
        let Ok(mut term) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// How long an interrupted run has, past the latest teardown deadline, to write its reports and
/// exit before the signal handler exits for it. A telemetry flush is the slowest normal step.
const RUN_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Once interrupted, exits 130. Call it after the reports have been written. Returns at once for a
/// run that was not interrupted.
fn exit_if_interrupted() {
    if !jig_core::interrupt::is_interrupted() {
        return;
    }
    jig_core::interrupt::terminate_process_groups();
    exit(130);
}

/// Stops the run on Ctrl+C or SIGTERM and leaves its teardown to the run path, which uninstalls
/// what it installed and keeps what the cleanup mode keeps.
///
/// A second signal exits at once and leaves the namespaces behind, since teardown can hang on the
/// namespace being escaped. Without one, this exits at [`fallback_exit_after`], which covers a run
/// that hangs and cannot cut off a teardown that keeps to its deadline. Either exit first starts
/// the operators this run stopped, since a stopped operator breaks every later run on the cluster.
async fn handle_interrupt(
    opts: RunOptions,
    reactor: Arc<dyn jig_core::reactor::Reactor>,
    style: Style,
) {
    wait_for_stop_signal().await;
    // Read before the flag is set, since the prompt answers as soon as it sees the flag.
    let paused = opts
        .pause_on_failure
        .as_ref()
        .is_some_and(|gate| gate.is_waiting());
    jig_core::interrupt::mark_interrupted();
    // Commands run in their own process groups, so the signal reached only jig. Teardown's keep
    // running to their deadline.
    jig_core::interrupt::terminate_test_process_groups();

    let (run_id, second_reactor) = (opts.run_id.clone(), reactor.clone());
    tokio::spawn(async move {
        wait_for_stop_signal().await;
        leave(&run_id, second_reactor.as_ref(), style).await;
    });

    // The live block repaints on a ticker from the printer task. It stands down as soon as it sees
    // the interrupt flag set above, but that is one tick away: printing before it does means the
    // repaint erases whatever we said.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    if paused || matches!(opts.cleanup, CleanupMode::Never) {
        outln!("\n{}", style.yellow("interrupted"));
    } else {
        outln!(
            "\n{} tearing down: press Ctrl+C again to leave the namespaces behind",
            style.yellow("interrupted,")
        );
    }

    tokio::time::sleep(fallback_exit_after(opts.cleanup, opts.cleanup_timeout)).await;
    leave(&opts.run_id, reactor.as_ref(), style).await;
}

/// How long an exit that cannot wait for the run spends starting the operators the run stopped.
const RESTORE_ON_EXIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Exits 130 without waiting for the run, after sending the patches that start the operators it
/// left stopped. An operator still stopped is named with the `jig cleanup` that starts it.
async fn leave(run_id: &str, reactor: &dyn jig_core::reactor::Reactor, style: Style) -> ! {
    jig_core::interrupt::terminate_process_groups();
    jig_core::kubeconfig::remove_kubeconfigs();
    let restored = tokio::time::timeout(
        RESTORE_ON_EXIT_LIMIT,
        jig_core::operator_stop::restore_run(reactor, run_id),
    )
    .await;
    match restored {
        Ok(Ok(restored)) => {
            for (stopped, result) in restored {
                let deployment = format!("{}/{}", stopped.namespace, stopped.name);
                match result {
                    Ok(_) => outln!(
                        "{} Deployment {deployment}, without waiting for it to be available",
                        style.green("started")
                    ),
                    Err(error) => outln!(
                        "{} Deployment {deployment} stopped: {} (jig cleanup --run {run_id})",
                        style.red("left"),
                        jig_core::output::sanitize(&format!("{error:#}"))
                    ),
                }
            }
        }
        Ok(Err(error)) => outln!(
            "{} whether this run left an operator stopped: {} (jig cleanup --run {run_id} --dry-run)",
            style.red("could not check"),
            jig_core::output::sanitize(&format!("{error:#}"))
        ),
        Err(_) => outln!(
            "{} the operators this run stopped within {}s (jig cleanup --run {run_id})",
            style.red("could not start"),
            RESTORE_ON_EXIT_LIMIT.as_secs()
        ),
    }
    outln!("leaving namespaces behind: jig cleanup --run {run_id}");
    exit(130);
}

/// How long after the signal the handler exits for a run that has not: [`RUN_EXIT_GRACE`] past the
/// teardown deadline, or past the signal when there is no teardown to wait for.
fn fallback_exit_after(
    cleanup: CleanupMode,
    cleanup_timeout: std::time::Duration,
) -> std::time::Duration {
    match cleanup {
        CleanupMode::Never => RUN_EXIT_GRACE,
        CleanupMode::Always | CleanupMode::OnSuccess => cleanup_timeout + RUN_EXIT_GRACE,
    }
}

fn parse_duration_arg(s: &str) -> Result<std::time::Duration, String> {
    parse_duration_str(s).map_err(|error| format!("{error:#}"))
}

/// Zero would start no combination and then wait for one forever.
fn parse_parallel(s: &str) -> Result<usize, String> {
    match s.parse::<usize>() {
        Ok(0) => Err("must be at least 1".to_string()),
        Ok(parallel) => Ok(parallel),
        Err(e) => Err(e.to_string()),
    }
}

/// Every attempt is a whole combination on the cluster, and the plan lists each one, so a mistyped
/// count must not queue hundreds of thousands of them.
const MAX_REPEAT: usize = 100;

/// Zero would run nothing and report a pass.
fn parse_repeat(s: &str) -> Result<usize, String> {
    match s.parse::<usize>() {
        Ok(0) => Err("must be at least 1".to_string()),
        Ok(repeat) if repeat > MAX_REPEAT => Err(format!(
            "must be at most {MAX_REPEAT}: every attempt runs a whole combination on the cluster"
        )),
        Ok(repeat) => Ok(repeat),
        Err(e) => Err(e.to_string()),
    }
}

fn parse_key_value(s: &str) -> Result<(String, String), String> {
    let pos = s
        .find('=')
        .ok_or_else(|| format!("invalid format '{s}', expected key=value"))?;
    Ok((s[..pos].to_string(), s[pos + 1..].to_string()))
}

/// The cases `selection` runs, out of `cases`, narrowed to `named` unless it is empty, in the
/// order of `cases`. Exits refusing the command when a name is given twice, when a name is none
/// of `cases`, or when that leaves none.
fn selected_cases(
    cases: Vec<jig_core::config::TestCase>,
    named: &[&str],
    selection: &RunSelection,
    test_directory: &Path,
) -> Vec<jig_core::config::TestCase> {
    refuse_repeated_cases(named);
    refuse_unknown_cases(named, &cases, test_directory);
    let selected: Vec<_> = cases
        .into_iter()
        .filter(|c| {
            (named.is_empty() || named.contains(&c.name.as_str())) && selection.runs_case(&c.name)
        })
        .collect();
    if selected.is_empty() {
        // A named case is here, and `select_run` refuses it with a preset that has `cases:`.
        match &selection.preset {
            Some(preset) => errln!(
                "The preset '{preset}' selects no case in {}",
                test_directory.display()
            ),
            None => errln!("No test cases found in {}", test_directory.display()),
        }
        exit(EXIT_REFUSED);
    }
    selected
}

/// Exits refusing the command when a name is in `named` more than once, naming each such name.
fn refuse_repeated_cases(named: &[&str]) {
    let mut repeated: Vec<&str> = Vec::new();
    for (i, name) in named.iter().enumerate() {
        if named[..i].contains(name) && !repeated.contains(name) {
            repeated.push(name);
        }
    }
    if repeated.is_empty() {
        return;
    }
    let quoted: Vec<String> = repeated.iter().map(|name| format!("'{name}'")).collect();
    errln!(
        "--case {} given more than once. Name each case once",
        quoted.join(", ")
    );
    exit(EXIT_REFUSED);
}

/// Exits refusing the command when any of `named` is none of `cases`, naming all of them in one
/// error and listing `cases`.
fn refuse_unknown_cases(
    named: &[&str],
    cases: &[jig_core::config::TestCase],
    test_directory: &Path,
) {
    let unknown: Vec<String> = named
        .iter()
        .filter(|name| !cases.iter().any(|c| c.name == **name))
        .map(|name| format!("'{name}'"))
        .collect();
    if unknown.is_empty() {
        return;
    }
    let suite: Vec<&str> = cases.iter().map(|c| c.name.as_str()).collect();
    errln!(
        "No {} {} in {}. Its cases: {}",
        if unknown.len() == 1 { "case" } else { "cases" },
        unknown.join(", "),
        test_directory.display(),
        suite.join(", ")
    );
    exit(EXIT_REFUSED);
}

/// Everything the run decided before it started, in one block with a blank line under it. Cluster
/// identity first because it is the one that makes a run destructive in the wrong place, and
/// `--cleanup`/`--no-assertions` because they silently change what a green run means.
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per line of the block, and they come from different places"
)]
fn print_startup_block(
    cluster: &str,
    opts: &RunOptions,
    facts: &jig_core::facts::ClusterFacts,
    operators: &Result<jig_core::operators::RunOperators, String>,
    planned: &jig_core::plan::Plan,
    preset_line: Option<&str>,
    shard_line: Option<&str>,
    config: &RunConfig,
    test_directory: &Path,
    found: bool,
) {
    outln!("cluster        {cluster}");
    outln!(
        "run            {}",
        jig_core::stamp::run_selector(&opts.run_id)
    );
    outln!("cluster facts  {}", facts.summary());
    match operators {
        Ok(found) => {
            for line in found.startup_lines() {
                outln!("operator       {line}");
            }
        }
        Err(error) => {
            let line = format!("not known: {error}");
            outln!("operator       {line}");
        }
    }
    if found {
        outln!(
            "directory      {} (found jig.yaml)",
            test_directory.display()
        );
    } else {
        outln!("directory      {}", test_directory.display());
    }
    outln!("plan           {}", planned.summary());
    if let Some(shard_line) = shard_line {
        outln!("shard          {shard_line}");
    }
    if let Some(preset_line) = preset_line {
        outln!("preset         {preset_line}");
    }
    for (name, values) in &config.command_line.added {
        for value in values {
            outln!("added          {name}={value} (--add, not declared in jig.yaml)");
        }
    }
    for (name, flag) in &config.command_line.images {
        for argument in flag.arguments(name) {
            outln!("custom image   {argument} (--image)");
        }
    }
    for (name, value) in &config.command_line.consts {
        outln!("const          {name}={value} (--set)");
    }
    if !opts.assertions_enabled {
        outln!("assertions     disabled (--no-assertions)");
    }
    if !matches!(opts.cleanup, CleanupMode::OnSuccess) {
        outln!("cleanup        {}", cleanup_description(opts.cleanup));
    }
    outln!();
}

/// The operators serving the CRDs the run applies, or why they are not known. Never fails the run:
/// it only says which build ran.
async fn find_operators(
    reactor: &dyn jig_core::reactor::Reactor,
    applied: &std::collections::BTreeSet<(String, String)>,
) -> Result<jig_core::operators::RunOperators, String> {
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(10);
    match tokio::time::timeout(LIMIT, jig_core::operators::find(reactor, applied)).await {
        Ok(Ok(found)) => Ok(found),
        Ok(Err(error)) => Err(format!("{error:#}")),
        Err(_) => Err(format!("no answer within {}s", LIMIT.as_secs())),
    }
}

/// Exits refusing the run when it applies a kind the cluster does not serve.
fn refuse_unserved_kinds(missing: &[jig_core::preflight::MissingKind], style: Style) -> bool {
    if missing.is_empty() {
        return false;
    }
    errln!(
        "{}",
        style.red("the cluster does not serve kinds this run applies:")
    );
    for m in missing {
        errln!(
            "  {} ({}) in {} (case {}, task {})",
            m.kind,
            m.api_version,
            m.path,
            m.case,
            m.task
        );
    }
    errln!(
        "Install the operator or CRD that provides each kind, or correct its \
         apiVersion/kind. If the run itself installs it in a way jig cannot see, such \
         as an operator a task deploys, list it under unserved_kinds.allow in jig.yaml."
    );
    true
}

/// Prints the name check's warnings, and the refusal when combinations would share a
/// cluster-scoped object. Returns whether it refused.
fn refuse_shared_names(preflight: &jig_core::preflight::Report, style: Style) -> bool {
    for warning in &preflight.warnings {
        errln!("{} {warning}", style.yellow("warning:"));
    }
    if !preflight.has_violations() {
        return false;
    }
    errln!(
        "{}",
        style.red("cluster-scoped objects with a name that does not vary per combination:")
    );
    for v in &preflight.violations {
        errln!(
            "  {}/{} in {} (case {}, task {})",
            v.kind,
            v.name,
            v.path,
            v.case,
            v.task
        );
    }
    errln!(
        "Every combination would create and delete the same object, so one finishing \
         deletes it under the others. Put {{{{ namespace }}}} in the name, or list it \
         under cluster_scoped.allow if it is owned elsewhere."
    );
    if preflight
        .violations
        .iter()
        .any(|v| v.kind == "CustomResourceDefinition")
    {
        errln!(
            "A CRD's name is <plural>.<group>, so put {{{{ namespace }}}} in its \
             spec.group to give each combination its own, or list the CRD under \
             cluster_scoped.allow to share one across combinations."
        );
    }
    true
}

/// The table of combinations and the counts. `cleanup` is how long the teardown of a run of one
/// combination took, when it ran. `live` is whether the live view was in use, which leaves a record
/// of each case on screen unless the run was interrupted.
fn print_results(
    reports: &[RunReport],
    cleanup: Option<std::time::Duration>,
    live: bool,
    style: Style,
) {
    let failures_only = live && !jig_core::interrupt::is_interrupted();
    out!(
        "{}",
        jig_core::report::render_combinations(reports, failures_only, style)
    );
    out!("{}", jig_core::report::render_repeats(reports, style));
    outln!("\n{}", jig_core::report::render_counts(reports, cleanup));
}

/// Whether a failed combination's namespace stays on the cluster, which the reports say.
fn keeps_failed_namespaces(cleanup: CleanupMode) -> bool {
    !matches!(cleanup, CleanupMode::Always)
}

/// Writes the reports and prints the run's last lines, then exits with the run's code unless it
/// passed.
fn finish_run(
    reports: &[RunReport],
    stopped: Option<StopSummary>,
    all_passed: bool,
    paths: &ReportPaths,
    opts: &RunOptions,
    context: &jig_core::markdown::RunContext,
    style: Style,
) -> anyhow::Result<()> {
    let interrupted = jig_core::interrupt::is_interrupted();
    let code = jig_core::environment::run_exit_code(interrupted, stopped.is_some(), all_passed);
    // The counts end in a blank line. The stop notice and the report lines do not.
    let gap = paths.any() || (interrupted && stopped.is_some());
    let written = write_reports(paths, reports, opts, stopped, context);
    // Last, so the delete command is where the reader's eye ends. An interrupted run printed no
    // failure report for the combinations it abandoned, so it names each namespace instead.
    if interrupted {
        let namespaces: String = reports
            .iter()
            .map(|report| report.render_interrupted(style))
            .collect();
        if !namespaces.is_empty() {
            out!("{}{namespaces}", if gap { "\n" } else { "" });
        }
    } else {
        out!(
            "{}{}",
            if gap { "\n" } else { "" },
            jig_core::report::render_run(
                &opts.run_id,
                reports,
                keeps_failed_namespaces(opts.cleanup),
                style
            )
        );
    }
    written?;
    exit_if_interrupted();

    if code != 0 {
        exit(code);
    }
    Ok(())
}

fn is_run_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 63 && id.chars().all(|c| c.is_ascii_hexdigit())
}

/// Exits 1 when anything could not be removed, or could not be listed and so may still be there.
async fn cleanup_command(
    reactor: &KubeReactor,
    target: &jig_core::cleanup::Target,
    dry_run: bool,
    timeout: std::time::Duration,
    style: Style,
) -> anyhow::Result<()> {
    use jig_core::{cleanup::Progress, output::sanitize};

    let selector = target.selector();
    let found = jig_core::cleanup::find(reactor, target).await?;
    for problem in &found.problems {
        outln!("  {}  {}", style.yellow("not listed"), sanitize(problem));
    }
    for object in &found.not_owned {
        outln!(
            "  {}  {}  (not owned by a run's namespace, as under cluster_scoped.allow)",
            style.dim("left     "),
            sanitize(&object.to_string())
        );
    }
    if found.is_empty() {
        outln!(
            "nothing to remove labelled {selector} on {}",
            reactor.cluster()
        );
        if !found.problems.is_empty() {
            exit(EXIT_FAILED);
        }
        return Ok(());
    }

    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let namespaces = format!(
        "{} namespace{}",
        found.namespaces.len(),
        plural(found.namespaces.len())
    );
    let objects = format!(
        "{} cluster-scoped object{}",
        found.objects.len(),
        plural(found.objects.len())
    );
    let mut parts = vec![namespaces, objects];
    if !found.operators.is_empty() {
        parts.push(format!(
            "{} operator{}",
            found.operators.len(),
            plural(found.operators.len())
        ));
        parts.push("every Stackable CRD".to_string());
    }
    if !found.leases.is_empty() {
        parts.push(format!(
            "{} run Lease{}",
            found.leases.len(),
            plural(found.leases.len())
        ));
    }
    let last = parts.pop().unwrap_or_default();
    let counts = format!("{} and {last}", parts.join(", "));
    let starts = if found.stopped.is_empty() {
        String::new()
    } else {
        format!(
            ", after starting {} operator{} it stopped",
            found.stopped.len(),
            plural(found.stopped.len())
        )
    };
    if dry_run {
        for stopped in &found.stopped {
            let replicas = stopped
                .replicas
                .map_or_else(|| "an unreadable count".to_string(), |n| n.to_string());
            outln!(
                "  {}  {}/{}, stopped by run {}, back to {replicas}",
                style.dim("operator "),
                stopped.namespace,
                stopped.name,
                stopped.run_id
            );
        }
        for namespace in &found.namespaces {
            outln!("  {}  {namespace}", style.dim("namespace"));
        }
        for object in &found.objects {
            outln!(
                "  {}  {}",
                style.dim("cluster  "),
                sanitize(&object.to_string())
            );
        }
        for lease in &found.leases {
            outln!(
                "  {}  {}/{lease}",
                style.dim("lease    "),
                jig_core::exclusive::NAMESPACE
            );
        }
        if !found.operators.is_empty() {
            outln!(
                "  {}  {}, with every Stackable CRD",
                style.dim("operators"),
                found.operators.join(", ")
            );
        }
        let again = match target {
            jig_core::cleanup::Target::Run(_) => "run again without --dry-run",
            jig_core::cleanup::Target::All => "run again with --yes instead of --dry-run",
        };
        outln!(
            "would remove {counts} labelled {selector} from {}{starts}. {again}",
            reactor.cluster()
        );
        if !found.problems.is_empty() {
            exit(EXIT_FAILED);
        }
        return Ok(());
    }

    outln!(
        "removing {counts} labelled {selector} from {}{starts}",
        reactor.cluster()
    );
    let report = |progress: Progress| match progress {
        Progress::NamespaceGone { namespace, took } => outln!(
            "  {}  namespace {namespace} ({:.1}s)",
            style.green("deleted"),
            took.as_secs_f64()
        ),
        Progress::NamespaceFailed {
            namespace,
            error,
            remaining,
        } => {
            outln!(
                "  {}   namespace {namespace}: {}",
                style.red("FAILED"),
                sanitize(&error)
            );
            if let Some(remaining) = remaining {
                out!(
                    "{}",
                    jig_core::report::remaining_lines(&remaining, "           ", style)
                );
            }
        }
        Progress::ObjectDeleted(object) => outln!(
            "  {}  {}",
            style.green("deleted"),
            sanitize(&object.to_string())
        ),
        Progress::OperatorsRemoved { operators, crds } => outln!(
            "  {}  operators {} and {} Stackable CRD{}",
            style.green("removed"),
            operators.join(", "),
            crds.len(),
            plural(crds.len())
        ),
        Progress::OperatorsFailed { operators, error } => outln!(
            "  {}   operators {}, so the Leases stay: {}",
            style.red("FAILED"),
            operators.join(", "),
            sanitize(&error)
        ),
        Progress::OperatorStarted {
            namespace,
            deployment,
            replicas,
            changed,
        } => match changed {
            None => outln!(
                "  {}  Deployment {namespace}/{deployment} (0 → {replicas} replicas)",
                style.green("started"),
            ),
            Some(changed) => outln!(
                "  {}  Deployment {namespace}/{deployment}: something else set it to {changed} \
                 replicas while it was stopped, left as it is",
                style.green("started"),
            ),
        },
        Progress::OperatorStartFailed {
            namespace,
            deployment,
            error,
        } => outln!(
            "  {}   Deployment {namespace}/{deployment}: {}",
            style.red("FAILED"),
            sanitize(&error)
        ),
        Progress::LeaseDeleted(name) => outln!(
            "  {}  Lease {}/{name}",
            style.green("deleted"),
            jig_core::exclusive::NAMESPACE
        ),
        Progress::ObjectFailed { object, error } => outln!(
            "  {}   {}: {}",
            style.red("FAILED"),
            sanitize(&object.to_string()),
            sanitize(&error)
        ),
        Progress::Warning(message) => {
            outln!("  {}  {}", style.yellow("warning"), sanitize(&message));
        }
    };
    // Teardown polls at most once a second, as a run's does.
    let failed = jig_core::cleanup::remove(
        reactor,
        &found,
        timeout,
        std::time::Duration::from_secs(1),
        &report,
    )
    .await;
    if failed > 0 {
        outln!("{failed} could not be removed");
        exit(EXIT_FAILED);
    }
    if !found.problems.is_empty() {
        outln!("removed {counts}. Kinds that could not be listed may hold more");
        exit(EXIT_FAILED);
    }
    outln!("removed {counts}");
    Ok(())
}

/// Whether to expand the dimension matrix.
///
/// `default_preset` is deliberately not consulted. Only `--all` or an explicit `--preset` expands.
fn is_matrix_run(all: bool, explicit_preset: Option<&str>) -> bool {
    all || explicit_preset.is_some()
}

/// The exit code of a command that ran and failed.
const EXIT_FAILED: i32 = 1;

/// The exit code of a command that refused to start, the same one clap uses for a command line it
/// cannot parse.
const EXIT_REFUSED: i32 = 2;

/// Set once a command has read its input and passed its startup checks. An error before that is a
/// refusal and exits [`EXIT_REFUSED`]. After it, the error is the command's result and exits 1.
static STARTED: AtomicBool = AtomicBool::new(false);

#[tokio::main]
async fn main() {
    if let Err(error) = run_command().await {
        errln!("Error: {error:?}");
        let code = if STARTED.load(Ordering::SeqCst) {
            EXIT_FAILED
        } else {
            EXIT_REFUSED
        };
        exit(code);
    }
    jig_core::kubeconfig::remove_kubeconfigs();
}

/// `std::process::exit` after removing the kubeconfigs jig wrote, which hold credentials and which
/// an exit would leave behind, since it runs no destructors.
fn exit(code: i32) -> ! {
    jig_core::kubeconfig::remove_kubeconfigs();
    std::process::exit(code)
}

async fn run_command() -> anyhow::Result<()> {
    // kube-rs logs each failed connection attempt at ERROR before jig reports the failure with its
    // context, so another crate's log needs RUST_LOG. `opentelemetry` stays on, so the export errors
    // `--otlp` reports still show.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("jig=error,opentelemetry=error"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    match Cli::parse().command {
        Commands::Run(args) => run(args).await,
        Commands::List {
            what:
                ListCommands::Cases {
                    test_directory,
                    config,
                    case,
                    expanded,
                    preset,
                },
        } => list_cases(
            test_directory,
            config,
            case.as_deref(),
            expanded,
            preset.as_deref(),
        ),
        Commands::List {
            what:
                ListCommands::Dimensions {
                    test_directory,
                    config,
                },
        } => list_dimensions(test_directory, config),
        // `--all` is the other half of the required group, so no `--run` means it.
        Commands::Cleanup {
            run,
            all: _,
            yes,
            dry_run,
            cleanup_timeout,
            context,
            color,
        } => {
            let target = cleanup_target(run, yes, dry_run);
            let style = Style::new(color.into());
            let reactor = KubeReactor::new(context.as_deref()).await?;
            STARTED.store(true, Ordering::SeqCst);
            // The default handler would leave the reactor's kubeconfig copy behind.
            tokio::select! {
                cleaned = cleanup_command(&reactor, &target, dry_run, cleanup_timeout, style) => cleaned,
                () = wait_for_stop_signal() => {
                    jig_core::interrupt::terminate_process_groups();
                    outln!("\n{}", style.yellow("interrupted"));
                    exit(130);
                }
            }
        }
        Commands::Lint {
            test_directory,
            config,
            deny_warnings,
            color,
        } => lint(test_directory, config, deny_warnings, color),
        Commands::Describe {
            test_directory,
            config,
        } => describe(test_directory, config.as_deref()),
        Commands::Docs { topic } => {
            docs(&topic.join(" "));
            Ok(())
        }
        Commands::Render {
            case,
            config,
            test_directory,
            sets,
            adds,
            images,
        } => render(&case, config, test_directory, &sets, &adds, &images),
    }
}

/// `jig describe`.
fn describe(test_directory: Option<PathBuf>, config: Option<&Path>) -> anyhow::Result<()> {
    let (test_directory, _) = test_directory_or_search(test_directory);
    refuse_wrong_test_directory(&test_directory, config);
    let mut description = jig_core::describe::describe(&test_directory, config)?;
    description.run_flags = run_flags();
    outln!("{}", serde_json::to_string_pretty(&description)?);
    Ok(())
}

/// `jig run`'s flags, read from their definition so the list cannot fall behind it.
fn run_flags() -> Vec<jig_core::describe::Flag> {
    use clap::CommandFactory;
    let cli = Cli::command();
    let Some(run) = cli.find_subcommand("run") else {
        return Vec::new();
    };
    run.get_arguments()
        .filter_map(|arg| {
            let long = arg.get_long()?;
            if long == "help" {
                return None;
            }
            let takes_value = arg.get_action().takes_values();
            Some(jig_core::describe::Flag {
                long: long.to_string(),
                value_name: takes_value.then(|| {
                    arg.get_value_names()
                        .and_then(|names| names.first())
                        .map_or_else(|| arg.get_id().as_str().to_uppercase(), ToString::to_string)
                }),
                repeatable: matches!(arg.get_action(), clap::ArgAction::Append)
                    || arg.get_value_delimiter().is_some(),
                default: Some(
                    arg.get_default_values()
                        .iter()
                        .map(|value| value.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join(","),
                )
                .filter(|default| !default.is_empty()),
                possible_values: if takes_value {
                    arg.get_possible_values()
                } else {
                    Vec::new()
                }
                .iter()
                .filter(|value| !value.is_hide_set())
                .map(|value| value.get_name().to_string())
                .collect(),
                help: arg.get_help().map_or_default(ToString::to_string),
                heading: arg.get_help_heading().map(ToString::to_string),
            })
        })
        .collect()
}

/// `jig docs`.
fn docs(topic: &str) {
    use jig_core::docs;
    let topic = topic.trim();
    if topic.is_empty() {
        out!("{}", docs::index());
        return;
    }
    if let Some(page) = docs::page(topic) {
        outln!("{}", page.text.trim_end());
        return;
    }
    let found = docs::search(topic);
    if found.is_empty() {
        errln!("no heading in jig's documentation contains '{topic}'");
        let closest = docs::closest(topic, 10);
        if !closest.is_empty() {
            errln!("\nclosest headings:");
            for (page, section) in &closest {
                errln!("  {}", docs::location(*page, section));
            }
        }
        errln!("\n'jig docs' lists every heading");
        exit(EXIT_REFUSED);
    }
    for (i, (page, section)) in found.iter().enumerate() {
        if i > 0 {
            outln!();
        }
        outln!("[{}]\n", docs::location(*page, section));
        outln!("{}", section.text);
    }
}

/// `jig list cases`.
fn list_cases(
    test_directory: Option<PathBuf>,
    config: Option<PathBuf>,
    case: Option<&str>,
    expanded: bool,
    preset: Option<&str>,
) -> anyhow::Result<()> {
    let (test_directory, found) = test_directory_or_search(test_directory);
    refuse_wrong_test_directory(&test_directory, config.as_deref());
    let cases = discover_test_cases(&test_directory)?;
    if cases.is_empty() {
        errln!("No test cases found in {}", test_directory.display());
        exit(EXIT_REFUSED);
    }

    let filtered: Vec<_> = if let Some(name) = case {
        refuse_unknown_cases(&[name], &cases, &test_directory);
        cases.into_iter().filter(|c| c.name == name).collect()
    } else {
        cases
    };

    if expanded {
        let config = Config::from_file(&config_path(config, &test_directory))?;

        // Every combination, as `--all` would run them, or the named preset's.
        let listed = select_run(&config, &[], &[], &[], preset, true, case.is_some())?;
        // What the same command without `--all` picks, which is what "(default)" and
        // the example name. It refuses what that run refuses.
        let plain_run = select_run(&config, &[], &[], &[], preset, false, case.is_some())?;

        let cases_to_show = selected_cases(filtered, case.as_slice(), &listed, &test_directory);

        let mut plan = jig_core::plan::plan_with_default(
            &listed.config,
            &cases_to_show,
            &listed.overrides,
            listed.others.as_deref(),
            true,
            &plain_run.overrides,
            plain_run.others.as_deref(),
        )?;
        // A case the plain run leaves out has no combination it picks.
        for case in &mut plan.cases {
            if !plain_run.runs_case(&case.name) {
                for combination in &mut case.combinations {
                    combination.is_default = false;
                }
            }
        }

        // A listed combination is space-separated `name=value` pairs and `--set` takes
        // exactly that, so the transformation is mechanical. Say it once, with a real
        // example instead of a placeholder nobody can paste.
        out!(
            "{}",
            run_hint(&plan, &test_directory_flag(&test_directory, found))
        );

        for case in &plan.cases {
            // The per-case count first: which case is expensive is the thing you are
            // usually here to find out, and counting rows by eye is what this replaces.
            outln!(
                "{} ({} {})",
                case.name,
                case.combinations.len(),
                if case.combinations.len() == 1 {
                    "combination"
                } else {
                    "combinations"
                }
            );
            for combination in &case.combinations {
                let marker = if combination.is_default {
                    "  (default)"
                } else {
                    ""
                };
                outln!("  {}{marker}", combination.label());
            }
        }
        outln!();
        outln!("{}", plan.summary());
    } else {
        for tc in &filtered {
            outln!("{}", tc.name);
        }
        if let Some(first) = filtered.first() {
            outln!();
            outln!(
                "To run one:  jig run{} --case {}",
                test_directory_flag(&test_directory, found),
                first.name
            );
            outln!("Add --expanded to see each case's dimension combinations.");
        }
    }
    Ok(())
}

/// `jig list dimensions`.
fn list_dimensions(test_directory: Option<PathBuf>, config: Option<PathBuf>) -> anyhow::Result<()> {
    let (test_directory, _) = test_directory_or_search(test_directory);
    refuse_wrong_test_directory(&test_directory, config.as_deref());
    let config = Config::from_file(&config_path(config, &test_directory))?;
    if config.dimensions.is_empty() {
        outln!("No dimensions declared in {}", test_directory.display());
        return Ok(());
    }

    // Which cases declare each dimension. A dimension nothing uses is dead weight in the
    // config, and that is worth being able to see.
    let mut users: HashMap<String, Vec<String>> = HashMap::new();
    for tc in discover_test_cases(&test_directory).unwrap_or_default() {
        let Ok(scenario) = Scenario::from_file(&tc.scenario_file) else {
            continue;
        };
        for name in scenario.dimensions.iter().map(|d| &d.name) {
            users.entry(name.clone()).or_default().push(tc.name.clone());
        }
    }

    let mut names: Vec<&String> = config.dimensions.keys().collect();
    names.sort();
    for name in &names {
        let def = &config.dimensions[*name];
        outln!("{name}");
        for value in &def.values {
            let shown = describe_dimension_value(value);
            let marker = if value == &def.default {
                "  (default)"
            } else {
                ""
            };
            outln!("    {shown}{marker}");
        }
        match users.get(*name) {
            Some(cases) => outln!("  used by  {}", cases.join(", ")),
            None => outln!("  used by  no case"),
        }
    }

    outln!();
    outln!(
        "{} dimension{}",
        names.len(),
        if names.len() == 1 { "" } else { "s" }
    );
    Ok(())
}

/// The run `--run` names, or every run. Exits refusing a malformed id, or `--all` without
/// `--yes` or `--dry-run`.
fn cleanup_target(run: Option<String>, yes: bool, dry_run: bool) -> jig_core::cleanup::Target {
    let target = match run {
        Some(id) => {
            if !is_run_id(&id) {
                errln!(
                    "{id:?} is not a run id: a run id is the hex string the startup block \
                     prints as `run  jig.stackable.tech/run=<id>`"
                );
                exit(EXIT_REFUSED);
            }
            jig_core::cleanup::Target::Run(id)
        }
        None => jig_core::cleanup::Target::All,
    };
    // `--all` reaches namespaces of runs still going and of other people's runs on a shared
    // cluster, so it is not something to get by leaving out `--run`.
    if target == jig_core::cleanup::Target::All && !yes && !dry_run {
        errln!(
            "--all removes everything jig created on this cluster, including what a run \
             still going uses. See what that is with `jig cleanup --all --dry-run`, then \
             confirm with --yes"
        );
        exit(EXIT_REFUSED);
    }
    target
}

/// `jig lint`. Exits 1 on an error, or on a warning under `--deny-warnings`.
fn lint(
    test_directory: Option<PathBuf>,
    config: Option<PathBuf>,
    deny_warnings: bool,
    color: ColorArg,
) -> anyhow::Result<()> {
    let (test_directory, _) = test_directory_or_search(test_directory);
    refuse_wrong_test_directory(&test_directory, config.as_deref());
    let config_file = config_path(config, &test_directory);
    let cases = discover_test_cases(&test_directory)?;
    if cases.is_empty() {
        errln!("No test cases found in {}", test_directory.display());
        exit(EXIT_REFUSED);
    }

    // A finding like a scenario that does not load, so one mistake has one exit code
    // wherever it is made. No case can be checked without the config.
    let findings = match Config::from_file(&config_file) {
        Ok(config) => jig_core::lint::lint(&config, &cases),
        Err(error) => vec![jig_core::lint::Finding::error(
            "jig.yaml",
            format!("{error:#}"),
        )],
    };
    let style = Style::new(color.into());

    let mut current = String::new();
    for finding in &findings {
        if finding.location != current {
            current.clone_from(&finding.location);
            outln!("{}", style.bold(&current));
        }
        let label = match finding.severity {
            jig_core::lint::Severity::Error => style.red("error"),
            jig_core::lint::Severity::Warning => style.yellow("warning"),
        };
        outln!("  {label}  {}", finding.message);
    }

    let errors = findings
        .iter()
        .filter(|f| f.severity == jig_core::lint::Severity::Error)
        .count();
    let warnings = findings.len() - errors;

    if findings.is_empty() {
        outln!(
            "{} case{} checked, nothing to report",
            cases.len(),
            if cases.len() == 1 { "" } else { "s" }
        );
    } else {
        outln!();
        outln!(
            "{} error{}, {} warning{} across {} case{}",
            errors,
            if errors == 1 { "" } else { "s" },
            warnings,
            if warnings == 1 { "" } else { "s" },
            cases.len(),
            if cases.len() == 1 { "" } else { "s" }
        );
    }

    // Warnings do not fail by default: a suite that works is not broken because one pattern
    // is lazy. CI can disagree with `--deny-warnings`.
    if errors > 0 || (deny_warnings && warnings > 0) {
        exit(EXIT_FAILED);
    }
    Ok(())
}

/// `jig render`.
fn render(
    case: &str,
    config: Option<PathBuf>,
    test_directory: Option<PathBuf>,
    sets: &[(String, String)],
    adds: &[(String, String)],
    images: &[(String, String)],
) -> anyhow::Result<()> {
    let (test_directory, _) = test_directory_or_search(test_directory);
    refuse_wrong_test_directory(&test_directory, config.as_deref());
    let config = Config::from_file(&config_path(config, &test_directory))?;
    let cases = discover_test_cases(&test_directory)?;
    refuse_unknown_cases(&[case], &cases, &test_directory);
    let tc = cases
        .iter()
        .find(|c| c.name == case)
        .context("an unknown case was refused above")?;

    let scenario = Scenario::from_file(&tc.scenario_file)?;
    // The same resolution the run path uses, so `--set` means one thing across subcommands:
    // `last` expands here too, and a key naming no dimension is an error rather than a
    // preview of something else.
    let (run, overrides) = command_line_overrides(&config, sets, adds, images, None)?;
    // Only for its refusals, such as an `--add` the rendered combination does not select.
    jig_core::plan::plan(&run, std::slice::from_ref(tc), &overrides, None, false)?;
    let dims = resolve_dimensions(&run.dimensions, &scenario.dimensions, &overrides)?;
    let consts = jig_core::config::merge_consts(&run, &scenario)?;

    STARTED.store(true, Ordering::SeqCst);
    let mut out = String::new();
    let rendered = jig_core::render::render(
        tc,
        &scenario,
        &consts,
        &dims,
        &run.dimensions,
        &run.command_line_for(&scenario),
        &mut out,
    );
    out!("{out}");
    rendered?;
    Ok(())
}

/// `jig run`: what it can refuse without a cluster, then the cluster's facts and the preflight
/// checks, then every case, then the results and the reports.
async fn run(args: RunArgs) -> anyhow::Result<()> {
    let RunArgs {
        case,
        cleanup,
        facts: fact_overrides,
        fail_fast,
        config,
        test_directory,
        timeout,
        poll_interval,
        max_timeout,
        cleanup_timeout,
        color,
        verbose,
        progress,
        report_json,
        report_junit,
        report_markdown,
        dump_dir,
        dump_on,
        otlp,
        no_assertions,
        sets,
        adds,
        images,
        all,
        preset,
        parallel,
        repeat,
        shard,
        pause_on_failure,
        operator_versions,
        skip_operators,
        skip_release,
        release,
        context,
    } = args;
    if pause_on_failure
        && let Some(refusal) = pause_refusal(std::io::stdin().is_terminal(), parallel)
    {
        anyhow::bail!(refusal);
    }
    let (test_directory, found) = test_directory_or_search(test_directory);
    refuse_wrong_test_directory(&test_directory, config.as_deref());
    let config_flag = config.clone();
    let config = Config::from_file(&config_path(config, &test_directory))?;

    let mut selection = select_run(
        &config,
        &sets,
        &adds,
        &images,
        preset.as_deref(),
        all,
        !case.is_empty(),
    )?;
    selection.config.command_line.release.clone_from(&release);
    let preset_line = selection.preset.as_ref().map(|name| {
        if preset.is_some() {
            name.clone()
        } else {
            format!("{name} (default)")
        }
    });

    let cases = discover_test_cases(&test_directory)?;
    if cases.is_empty() {
        errln!("No test cases found in {}", test_directory.display());
        exit(EXIT_REFUSED);
    }
    if let Some(refusal) = jig_core::suite_operators::case_refusal(&config, &cases) {
        anyhow::bail!(refusal);
    }
    let mut suite_operators = if skip_release {
        BTreeMap::new()
    } else {
        jig_core::suite_operators::wanted(&config.operators, &operator_versions, &skip_operators)?
    };
    let named: Vec<&str> = case.iter().map(String::as_str).collect();
    let cases = selected_cases(cases, &named, &selection, &test_directory);

    // One id for the whole invocation, so every combination's objects share it and
    // `-l jig.stackable.tech/run=<id>` selects the run rather than one namespace.
    let opts = RunOptions {
        run_id: jig_core::stamp::new_run_id(),
        assertions_enabled: !no_assertions,
        cleanup: cleanup.into(),
        fail_fast,
        cleanup_timeout,
        dump: dump_dir.map(|dir| jig_core::dump::StateDump {
            on: dump_on.into(),
            ..jig_core::dump::StateDump::new(dir)
        }),
        timeout,
        poll_interval,
        max_timeout,
        pause_on_failure: pause_on_failure.then(|| Arc::new(jig_core::pause::PauseGate::default())),
    };

    let report_paths = ReportPaths {
        json: report_json,
        junit: report_junit,
        markdown: report_markdown,
    };

    // Built per case once the run has started, so a bad endpoint has to be refused here.
    if let Some(otlp) = &otlp {
        Telemetry::check_endpoint(otlp_endpoint(otlp))?;
    }

    let is_matrix = is_matrix_run(all, preset.as_deref());
    // `--repeat` turns even one combination into several units, which run through the matrix path
    // so they can run at once. It does not change which combinations run: that is still
    // `is_matrix`.
    let queued = is_matrix || repeat > 1;
    // A run of one combination per case runs nothing at once.
    let parallel = if queued { parallel } else { 1 };
    // Printed even for "1 case, 1 combination", because it says whether `--set` or a preset
    // narrowed things the way you meant. Planned before connecting, so a refused `--add` or
    // `--image` needs no cluster.
    let planned = jig_core::plan::plan(
        &selection.config,
        &cases,
        &selection.overrides,
        selection.others.as_deref(),
        is_matrix,
    )?;
    // Refused on the whole run's cases, so every shard of a run refuses alike, whichever one the
    // exclusive case's combinations fall to.
    let exclusive_cases = exclusive_cases(&cases)?;
    if let Some(refusal) = jig_core::exclusive::parallel_refusal(&exclusive_cases, parallel) {
        anyhow::bail!(refusal);
    }
    let (planned, cases, shard_line) = match shard {
        Some(shard) => {
            let selected = shard.select(&planned);
            let line = format!("{shard} of {}", planned.summary());
            let cases = cases
                .into_iter()
                .filter(|tc| selected.cases.iter().any(|case| case.name == tc.name))
                .collect();
            (selected, cases, Some(line))
        }
        None => (planned, cases, None),
    };
    let exclusive_cases: Vec<String> = exclusive_cases
        .into_iter()
        .filter(|name| cases.iter().any(|tc| tc.name == *name))
        .collect();
    if let Some(refusal) = jig_core::release::stackablectl_refusal(
        &operators_cases(&cases)?,
        std::env::var_os("PATH").as_deref(),
    ) {
        anyhow::bail!(refusal);
    }
    if let Some(refusal) = jig_core::suite_operators::stackablectl_refusal(
        &suite_operators,
        std::env::var_os("PATH").as_deref(),
    ) {
        anyhow::bail!(refusal);
    }

    let style = Style::new(color.into());
    let reactor = Arc::new(KubeReactor::new(context.as_deref()).await?);
    // From here until the first case, which installs the run's own handler. Without it Ctrl+C
    // kills jig with the default handler, which leaves the reactor's kubeconfig copy, and later
    // stackablectl and Helm running in their own process groups and the Lease to expire. A signal
    // arriving between two polls of `stop` waits for the next one.
    let stop = wait_for_stop_signal();
    tokio::pin!(stop);
    let facts = tokio::select! {
        facts = detect_facts(
            &reactor,
            fact_overrides,
            &cases,
            parallel,
            &report_paths,
            &opts,
        ) => facts?,
        () = &mut stop => interrupted_before_first_case(None, None, style).await,
    };

    let mut setup = RunSetup {
        config: selection.config,
        config_flag,
        test_directory,
        found,
        cases,
        overrides: selection.overrides,
        preset_others: selection.others,
        is_matrix,
        opts,
        facts,
        reactor,
        otlp,
        verbose,
        // Never into a pipe, where cursor movement is garbage in the log.
        live_enabled: progress == ProgressArg::Auto && std::io::stdout().is_terminal(),
        style,
        shard: shard.map(|_| planned.clone()),
    };
    refuse_stopped_operators(&setup).await;
    refuse_recorded_installs(&setup).await;
    if let Some(release) = &release {
        let describing = jig_core::suite_operators::wanted_at_release(
            setup.reactor.as_ref(),
            release,
            &setup.config.file.operators,
            &operator_versions,
            &skip_operators,
            &setup.test_directory,
            std::time::Instant::now() + std::time::Duration::from_mins(1),
        );
        let at_release = tokio::select! {
            at_release = describing => at_release,
            () = &mut stop => interrupted_before_first_case(None, None, style).await,
        };
        suite_operators = match at_release {
            Ok(Ok(versions)) => versions,
            Ok(Err(refusal)) => anyhow::bail!(refusal),
            Err(error) => exit(stop_before_start(
                &setup,
                &format!("the versions of release {release} are not known: {error:#}"),
                Some(release),
                parallel,
                &report_paths,
            )),
        };
    }

    // Before the preflight, which needs the CRDs the operators install, so the Lease is released
    // again on every refusal from here until the run starts.
    let lease = {
        let acquiring = acquire_lease(&setup, &exclusive_cases, &suite_operators);
        tokio::pin!(acquiring);
        tokio::select! {
            lease = &mut acquiring => lease,
            // Dropping the acquisition could leave a Lease it had just created, so it finishes
            // first.
            () = &mut stop => {
                let lease = acquiring.await;
                interrupted_before_first_case(lease.as_deref(), None, style).await
            }
        }
    };
    let renewal = lease
        .as_ref()
        .map(jig_core::exclusive::RunLease::keep_renewed);
    let preparing = async {
        if let Some(release) = &release
            && !setup.config.file.operators.is_empty()
        {
            install_line(&format!(
                "jig.yaml's operators at release {release} (--release)"
            ));
        }
        if skip_release && !setup.config.file.operators.is_empty() {
            install_line("none of jig.yaml's operators (--skip-release)");
        }
        for name in &skip_operators {
            install_line(&format!("not {name} (--skip-operator)"));
        }
        if !suite_operators.is_empty()
            && let Err(code) = install_suite_operators(
                &setup,
                &suite_operators,
                &operator_versions,
                release.as_deref(),
                parallel,
                &report_paths,
            )
            .await
        {
            return Ok(Err(code));
        }
        let operators = preflight(
            &setup,
            &planned,
            preset_line.as_deref(),
            shard_line.as_deref(),
        )
        .await?;
        Ok(operators.ok_or(EXIT_REFUSED))
    };
    let prepared: anyhow::Result<Result<_, i32>> = tokio::select! {
        prepared = preparing => prepared,
        () = &mut stop => {
            interrupted_before_first_case(lease.as_deref(), renewal.as_ref(), style).await
        }
    };
    if !matches!(prepared, Ok(Ok(_))) {
        if let Some(renewal) = &renewal {
            renewal.abort();
        }
        if let Some(lease) = &lease {
            release_unless_interrupted(lease, &mut stop, style).await;
        }
    }
    let operators = match prepared {
        Ok(Ok(operators)) => operators,
        Ok(Err(code)) => exit(code),
        Err(error) => return Err(error),
    };
    if let (Some(dump), Ok(found)) = (&mut setup.opts.dump, &operators) {
        dump.operator_pods = found.pods_by_namespace();
    }

    STARTED.store(true, Ordering::SeqCst);
    tokio::spawn(handle_interrupt(
        setup.opts.clone(),
        setup.reactor.clone(),
        style,
    ));
    let run_started = std::time::Instant::now();

    let ended = if queued {
        run_matrix_cases(
            &setup,
            lease.as_deref(),
            &MatrixOptions { parallel, repeat },
        )
        .await
    } else {
        run_single_cases(&setup, lease.as_deref()).await
    };
    if let Some(renewal) = renewal {
        renewal.abort();
    }
    if let Some(lease) = &lease {
        lease.release().await;
    }
    let ended = ended?;

    print_results(&ended.reports, ended.cleanup, setup.live_enabled, style);
    let context = jig_core::markdown::RunContext {
        elapsed: Some(run_started.elapsed()),
        parallel,
        facts: Some(setup.facts.summary()),
        operators: operators.ok(),
        shard: shard.map(|shard| shard.to_string()),
        release: release.clone(),
    };
    finish_run(
        &ended.reports,
        ended.stopped,
        ended.all_passed,
        &report_paths,
        &setup.opts,
        &context,
        style,
    )
}

/// What every case of a run reads, settled before the first one starts.
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent answers about the run, none of them a mode of another"
)]
struct RunSetup {
    config: RunConfig,
    /// `--config` as given, for the reproduce command.
    config_flag: Option<PathBuf>,
    test_directory: PathBuf,
    /// Whether `test_directory` was found by searching rather than given.
    found: bool,
    cases: Vec<TestCase>,
    overrides: HashMap<String, String>,
    preset_others: Option<String>,
    is_matrix: bool,
    opts: RunOptions,
    facts: ClusterFacts,
    reactor: Arc<KubeReactor>,
    otlp: Option<String>,
    verbose: bool,
    live_enabled: bool,
    style: Style,
    /// Under `--shard`, the combinations this shard runs.
    shard: Option<jig_core::plan::Plan>,
}

impl RunSetup {
    /// What a printer needs to ask at a `--pause-on-failure` pause.
    fn pause(&self) -> Option<printer::Pause> {
        self.opts
            .pause_on_failure
            .clone()
            .map(|gate| printer::Pause {
                gate,
                prompt: pause_prompt(self.opts.cleanup),
            })
    }

    /// The combinations of `tc` this run executes: those [`run_combinations`] expands, and under
    /// `--shard` only this shard's.
    fn combinations(
        &self,
        tc: &TestCase,
        scenario: &Scenario,
    ) -> anyhow::Result<Vec<HashMap<String, yaml_serde::Value>>> {
        let combinations = run_combinations(
            &self.config,
            scenario,
            &self.overrides,
            self.preset_others.as_deref(),
            self.is_matrix,
        )?;
        Ok(match &self.shard {
            Some(plan) => combinations
                .into_iter()
                .filter(|dims| plan.includes(&tc.name, &dimension_pairs(dims)))
                .collect(),
            None => combinations,
        })
    }

    /// The failure report a case's printer fills in. A single run gets the same one as a matrix
    /// run: it still benefits from the task timeline, the namespace and a reproduce command.
    fn new_report(&self, case: &TestCase, scenario: &Scenario) -> RunReport {
        RunReport::new(&case.name, &self.test_directory, self.verbose)
            .with_test_directory_given(!self.found)
            .with_command_line(&self.config.command_line_for(scenario))
            .with_config(self.config_flag.as_deref())
            .with_facts(&self.facts)
            .with_max_timeout(self.opts.max_timeout)
    }
}

/// What the case loops hand to the end of the run.
struct RunEnd {
    reports: Vec<RunReport>,
    stopped: Option<StopSummary>,
    all_passed: bool,
    /// How long the teardown of a run of one combination took, when it ran.
    cleanup: Option<std::time::Duration>,
}

/// Why the run stopped, naming the cases it did not start.
fn stop_summary(reason: String, not_started: &[TestCase]) -> StopSummary {
    StopSummary {
        reason,
        cases_not_started: not_started.iter().map(|tc| tc.name.clone()).collect(),
    }
}

/// Detected once per run: facts describe the cluster, not the test, so they do not vary by case
/// or combination. Printed, so a run that behaves differently says why.
///
/// Exits with [`jig_core::environment::EXIT_STOPPED`] when the cluster does not answer, after
/// writing the reports that say so.
async fn detect_facts(
    reactor: &KubeReactor,
    fact_overrides: Vec<(String, String)>,
    cases: &[TestCase],
    parallel: usize,
    report_paths: &ReportPaths,
    opts: &RunOptions,
) -> anyhow::Result<ClusterFacts> {
    let groups = match jig_core::reactor::Reactor::api_groups(reactor)
        .await
        .with_context(|| format!("cannot use the cluster {}", reactor.cluster()))
    {
        Ok(groups) => groups,
        // Only `/api` or `/apis` failing gets here. A server that answers `/version` but refuses
        // those, a rejected credential or an untrusted certificate would fail a retry the same
        // way, so only the server not answering is the environment's.
        Err(error) => match jig_core::reactor::Reactor::check_reachable(reactor).await {
            Ok(()) => return Err(error),
            Err(failure) if failure.kind == ProbeFailureKind::NoAnswer => {
                errln!("Error: {error:?}");
                let stopped = stop_summary(format!("{:#}", failure.error), cases);
                let context = jig_core::markdown::RunContext {
                    elapsed: None,
                    parallel,
                    facts: None,
                    operators: None,
                    shard: None,
                    release: None,
                };
                if let Err(e) = write_reports(report_paths, &[], opts, Some(stopped), &context) {
                    errln!("Error: {e:?}");
                }
                exit(jig_core::environment::EXIT_STOPPED);
            }
            Err(failure) => return Err(failure.error),
        },
    };
    let mut facts = ClusterFacts::detect(&groups);
    facts.apply_overrides(&fact_overrides.into_iter().collect())?;
    Ok(facts)
}

/// Prints the startup block and refuses the run, returning `None`, when it applies a kind the
/// cluster does not serve or would share a cluster-scoped object between combinations. Returns the
/// operators the run depends on, or why they are not known.
async fn preflight(
    setup: &RunSetup,
    planned: &jig_core::plan::Plan,
    preset_line: Option<&str>,
    shard_line: Option<&str>,
) -> anyhow::Result<Option<Result<RunOperators, String>>> {
    let kinds = jig_core::preflight::check_kinds_served(
        &setup.config,
        &setup.cases,
        &setup.overrides,
        setup.preset_others.as_deref(),
        setup.is_matrix,
        &setup.facts,
        setup.reactor.as_ref(),
    )
    .await?;
    let operators = find_operators(setup.reactor.as_ref(), &kinds.applied).await;

    print_startup_block(
        setup.reactor.cluster(),
        &setup.opts,
        &setup.facts,
        &operators,
        planned,
        preset_line,
        shard_line,
        &setup.config,
        &setup.test_directory,
        setup.found,
    );

    // Before any namespace is created, and before the name check, whose warnings about an
    // unresolvable kind would otherwise bury this refusal.
    if refuse_unserved_kinds(&kinds.missing, setup.style) {
        return Ok(None);
    }

    let names = jig_core::preflight::check_cluster_scoped_names(
        &setup.config,
        &setup.cases,
        &setup.overrides,
        setup.preset_others.as_deref(),
        &setup.facts,
        setup.reactor.as_ref(),
    )
    .await?;
    if refuse_shared_names(&names, setup.style) {
        return Ok(None);
    }
    Ok(Some(operators))
}

/// The selected cases that are `exclusive: true`.
fn exclusive_cases(cases: &[TestCase]) -> anyhow::Result<Vec<String>> {
    let mut exclusive = Vec::new();
    for tc in cases {
        if Scenario::from_file(&tc.scenario_file)?.exclusive {
            exclusive.push(tc.name.clone());
        }
    }
    Ok(exclusive)
}

fn operators_cases(cases: &[TestCase]) -> anyhow::Result<Vec<String>> {
    let mut installing = Vec::new();
    for tc in cases {
        if Scenario::from_file(&tc.scenario_file)?.installs_operators() {
            installing.push(tc.name.clone());
        }
    }
    Ok(installing)
}

/// Exits refusing the run when an operator Deployment carries an `operator:` step's stop marker,
/// since every result would describe a cluster without that operator. The run that set it is either
/// still going, and keeps the cluster to itself, or was killed before it could start it again.
async fn refuse_stopped_operators(setup: &RunSetup) {
    let stopped = jig_core::operator_stop::find_stopped(
        setup.reactor.as_ref(),
        jig_core::operator_stop::STOPPED_BY_KEY,
    )
    .await;
    let stopped = match stopped {
        Ok(stopped) => stopped,
        // Not a warning on every run of an identity that may not list Deployments across
        // namespaces. The Lease still keeps it out while a run has an operator stopped.
        Err(error) if jig_core::reactor::is_forbidden(&error) => return,
        Err(error) => {
            errln!(
                "{} could not check for operators another run stopped: {error:#}",
                setup.style.yellow("warning:"),
            );
            return;
        }
    };
    if stopped.is_empty() {
        return;
    }
    for operator in &stopped {
        errln!(
            "{} Deployment {}/{} is stopped by run {}. If that run is still going, wait for it, \
             otherwise jig cleanup --run {} starts it",
            setup.style.red("refused:"),
            operator.namespace,
            operator.name,
            operator.run_id,
            operator.run_id,
        );
    }
    exit(EXIT_REFUSED);
}

/// Exits refusing the run while `stackable-operators` carries an `operators:` install record. The
/// run that wrote it either is still going, and keeps the cluster to itself, or was killed before its
/// teardown and left the operators and their CRDs, which its expired Lease no longer guards.
async fn refuse_recorded_installs(setup: &RunSetup) {
    let installs = jig_core::release::recorded_installs(
        setup.reactor.as_ref(),
        jig_core::release::INSTALLED_BY_KEY,
    )
    .await;
    let installs = match installs {
        Ok(installs) => installs,
        // As for the stopped operators: the Lease still keeps it out while a run is installing.
        Err(error) if jig_core::reactor::is_forbidden(&error) => return,
        Err(error) => {
            errln!(
                "{} could not check for operators another run installed: {error:#}",
                setup.style.yellow("warning:"),
            );
            return;
        }
    };
    if installs.is_empty() {
        return;
    }
    for install in &installs {
        errln!("{} {install}", setup.style.red("refused:"));
    }
    exit(EXIT_REFUSED);
}

/// A line about jig.yaml's `operators:`, aligned with the startup block that follows it.
fn install_line(text: &str) {
    outln!("install        {text}");
}

/// Installs those of jig.yaml's `operators:` the cluster lacks and waits until each runs its
/// version. Returns the exit code when the run cannot start, having said why: 2 when it refused,
/// and 3 when the install failed, which stops the run as a cluster that does not answer does,
/// after writing the reports that say so.
async fn install_suite_operators(
    setup: &RunSetup,
    wanted: &BTreeMap<String, String>,
    overrides: &[(String, String)],
    release: Option<&str>,
    parallel: usize,
    report_paths: &ReportPaths,
) -> Result<(), i32> {
    use jig_core::suite_operators::{Outcome, ensure};

    const TIMEOUT: std::time::Duration = std::time::Duration::from_mins(10);
    let listed = |operators: &BTreeMap<String, String>| {
        operators
            .iter()
            .map(|(name, version)| {
                if overrides.iter().any(|(overridden, _)| overridden == name) {
                    format!("{name}={version} (--operator)")
                } else {
                    format!("{name}={version}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let cluster = setup.reactor.cluster().to_string();
    let on_install = |missing: &BTreeMap<String, String>| {
        install_line(&format!("{} on {cluster}", listed(missing)));
    };
    let started = std::time::Instant::now();
    let outcome = ensure(
        setup.reactor.as_ref(),
        wanted,
        &setup.test_directory,
        started + TIMEOUT,
        setup.opts.poll_interval,
        &on_install,
    )
    .await;
    match outcome {
        Ok(Outcome::Ready { installed, present }) => {
            if installed.is_empty() {
                install_line(&format!("none, installed already: {}", listed(&present)));
            } else if present.is_empty() {
                install_line(&format!("ready after {}s", started.elapsed().as_secs()));
            } else {
                install_line(&format!(
                    "ready after {}s, installed already: {}",
                    started.elapsed().as_secs(),
                    listed(&present)
                ));
            }
            Ok(())
        }
        Ok(Outcome::Refused(mismatches)) => {
            for mismatch in &mismatches {
                errln!("{} {mismatch}", setup.style.red("refused:"));
            }
            errln!(
                "{}",
                jig_core::suite_operators::mismatch_advice(&mismatches)
            );
            Err(EXIT_REFUSED)
        }
        Err(error) => Err(stop_before_start(
            setup,
            &format!("jig.yaml's operators were not installed: {error:#}"),
            release,
            parallel,
            report_paths,
        )),
    }
}

/// Stops a run before its first case for a failure of the cluster or of a tool, as a cluster that
/// does not answer does: says why, writes the reports, and returns the exit code.
fn stop_before_start(
    setup: &RunSetup,
    reason: &str,
    release: Option<&str>,
    parallel: usize,
    report_paths: &ReportPaths,
) -> i32 {
    errln!(
        "{} {}",
        setup.style.red("run stopped:"),
        jig_core::output::sanitize(reason)
    );
    let context = jig_core::markdown::RunContext {
        elapsed: None,
        parallel,
        facts: Some(setup.facts.summary()),
        operators: None,
        shard: None,
        release: release.map(str::to_string),
    };
    let stopped = stop_summary(reason.to_string(), &setup.cases);
    if let Err(e) = write_reports(report_paths, &[], &setup.opts, Some(stopped), &context) {
        errln!("Error: {e:?}");
    }
    jig_core::environment::EXIT_STOPPED
}

/// Ctrl+C or SIGTERM before the first case: stops the commands running, deletes the run's Lease
/// and exits 130, without reports.
async fn interrupted_before_first_case(
    lease: Option<&jig_core::exclusive::RunLease>,
    renewal: Option<&tokio::task::JoinHandle<()>>,
    style: Style,
) -> ! {
    jig_core::interrupt::mark_interrupted();
    jig_core::interrupt::terminate_process_groups();
    if let Some(renewal) = renewal {
        renewal.abort();
    }
    if let Some(lease) = lease {
        release_unless_interrupted(lease, wait_for_stop_signal(), style).await;
    }
    outln!(
        "\n{} before the first case. Operators installed so far stay installed",
        style.yellow("interrupted")
    );
    exit(130);
}

/// Deletes the run's Lease before its first case, unless `stop` resolves first, which exits 130
/// and leaves the Lease to expire. Deleting it waits on the API server, which may not answer.
async fn release_unless_interrupted(
    lease: &jig_core::exclusive::RunLease,
    stop: impl std::future::Future<Output = ()>,
    style: Style,
) {
    tokio::select! {
        () = lease.release() => {}
        () = stop => {
            jig_core::interrupt::terminate_process_groups();
            outln!(
                "\n{} leaving the run's Lease to expire within {}s",
                style.yellow("interrupted,"),
                jig_core::exclusive::LEASE_DURATION.as_secs()
            );
            exit(130);
        }
    }
}

/// Writes this run's Lease, marked exclusive when the first case is, and exits refusing the run
/// when another run's Lease forbids it. `None` when this identity may not have a Lease and the run
/// needs none.
async fn acquire_lease(
    setup: &RunSetup,
    exclusive_cases: &[String],
    suite_operators: &BTreeMap<String, String>,
) -> Option<Arc<jig_core::exclusive::RunLease>> {
    use jig_core::exclusive::{NAMESPACE, RunLease, lease_name};

    let first_exclusive = setup
        .cases
        .first()
        .map(|tc| tc.name.as_str())
        .filter(|name| exclusive_cases.iter().any(|case| case == name));
    let reactor: Arc<dyn jig_core::reactor::Reactor> = setup.reactor.clone();
    match RunLease::acquire_with_operators(
        reactor,
        &setup.opts.run_id,
        first_exclusive,
        suite_operators,
    )
    .await
    {
        Ok(Ok((lease, acquired))) => {
            for other in &acquired.taken_over {
                let renewed = other
                    .renewed
                    .map_or_else(|| "never".to_string(), |time| time.to_string());
                outln!(
                    "{} took over the expired Lease {NAMESPACE}/{} of run {}, last renewed {renewed}. \
                     What that run left: jig cleanup --run {} --dry-run",
                    setup.style.yellow("lease"),
                    lease_name(&other.run_id),
                    other.run_id,
                    other.run_id,
                );
            }
            Some(Arc::new(lease))
        }
        // Without a Lease an exclusive case cannot have the cluster to itself, and any failure but
        // a 403 is the API server's, which the other startup checks refuse too.
        Err(error) if exclusive_cases.is_empty() && jig_core::reactor::is_forbidden(&error) => {
            errln!(
                "{} running without a Lease, so a jig run with an exclusive case cannot see this \
                 one and may change cluster-wide state under it: {error:#}",
                setup.style.yellow("warning:"),
            );
            None
        }
        Ok(Err(conflict)) => {
            errln!("{} {conflict}", setup.style.red("refused:"));
            exit(EXIT_REFUSED);
        }
        Err(error) if jig_core::reactor::is_forbidden(&error) => {
            errln!(
                "{} {} exclusive, which takes a Lease in {NAMESPACE} that this identity may not \
                 have: {error:#}",
                setup.style.red("refused:"),
                if exclusive_cases.len() == 1 {
                    format!("case {} is", exclusive_cases[0])
                } else {
                    format!("cases {} are", exclusive_cases.join(", "))
                },
            );
            exit(EXIT_REFUSED);
        }
        Err(error) => {
            errln!("Error: {error:?}");
            exit(EXIT_REFUSED);
        }
    }
}

/// Marks the Lease for an exclusive case. Returns why the case cannot start, which stops the run.
async fn begin_exclusive(
    lease: Option<&jig_core::exclusive::RunLease>,
    case: &str,
    style: Style,
) -> Option<String> {
    // A run holds no Lease only when it has no exclusive case.
    let Some(lease) = lease else {
        return Some(format!(
            "case {case} is exclusive, and this run holds no Lease"
        ));
    };
    let reason = match lease.begin_exclusive(case).await {
        Ok(Ok(())) => {
            outln!(
                "{} {case} has the cluster to itself: no other jig run starts until it ends",
                style.dim("exclusive")
            );
            return None;
        }
        Ok(Err(conflict)) => conflict.to_string(),
        Err(error) => format!("{error:#}"),
    };
    Some(reason)
}

/// Ends an exclusive case: keeps the Lease when the case left `kept_operators` installed, and
/// unmarks it otherwise. Returns why the run has to stop, when the Lease lapsed while the case ran.
async fn end_exclusive(
    lease: Option<&jig_core::exclusive::RunLease>,
    case: &str,
    kept_operators: &[String],
    run_id: &str,
    style: Style,
) -> Option<String> {
    let lease = lease?;
    let lapsed = lease.lapsed().await;
    if kept_operators.is_empty() {
        if let Err(error) = lease.end_exclusive().await {
            errln!("{} {error:#}", style.yellow("warning:"));
        }
    } else {
        match lease.keep(case, kept_operators).await {
            Ok(()) => outln!(
                "{} {case} left the operators {} installed, and no jig run starts until `jig \
                 cleanup --run {run_id}` removes them",
                style.yellow("lease kept"),
                kept_operators.join(", "),
            ),
            Err(error) => errln!(
                "{} {case} left the operators {} installed, and its Lease could not be kept, so \
                 the next run is not refused: {error:#}",
                style.yellow("warning:"),
                kept_operators.join(", "),
            ),
        }
    }
    lapsed
}

/// The notice for a run stopped because an exclusive case could not have the cluster.
fn exclusive_stop_notice(reason: &str, cases: usize, style: Style) -> String {
    format!(
        "{} {}\n  jig did not start {cases} case{}\n",
        style.red("run stopped:"),
        jig_core::output::sanitize(reason),
        if cases == 1 { "" } else { "s" }
    )
}

/// Runs each case's combinations through the matrix runner, several at once under `--parallel`.
async fn run_matrix_cases(
    setup: &RunSetup,
    lease: Option<&jig_core::exclusive::RunLease>,
    matrix_opts: &MatrixOptions,
) -> anyhow::Result<RunEnd> {
    let style = setup.style;
    let mut end = RunEnd {
        reports: Vec::new(),
        stopped: None,
        all_passed: true,
        cleanup: None,
    };

    for (case_index, tc) in setup.cases.iter().enumerate() {
        let scenario = Scenario::from_file(&tc.scenario_file)?;
        // The preset's `others:` has to be applied per case: it pins whatever dimensions *this*
        // case declares, which the preset cannot know up front.
        let combinations = setup.combinations(tc, &scenario)?;

        if scenario.exclusive
            && let Some(reason) = begin_exclusive(lease, &tc.name, style).await
        {
            let cases_left = &setup.cases[case_index..];
            out!(
                "\n{}",
                exclusive_stop_notice(&reason, cases_left.len(), style)
            );
            end.all_passed = false;
            end.stopped = Some(stop_summary(reason, cases_left));
            break;
        }

        // The live block's summary line names the case, live and in the record it leaves behind.
        // Without it, nothing else in the log does.
        if !setup.live_enabled {
            outln!("=== {} ===", tc.name);
        }

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let printer = MatrixPrinter::new(
            &tc.name,
            setup.new_report(tc, &scenario),
            telemetry_for(setup.otlp.as_ref(), &tc.name)?,
            task_ids(&scenario),
            setup.live_enabled,
            style,
            std::time::Instant::now(),
        )
        .with_pause(setup.pause());
        let printer = tokio::spawn(printer.print(rx));

        let result = MatrixRunner::run(
            &tc.name,
            &scenario,
            &setup.config,
            &tc.dir,
            &setup.opts,
            matrix_opts,
            &combinations,
            &setup.facts,
            setup.reactor.clone(),
            tx,
        )
        .await;
        let lapsed = if scenario.exclusive {
            let kept = result
                .as_ref()
                .map_or_default(|result| result.kept_operators.clone());
            end_exclusive(lease, &tc.name, &kept, &setup.opts.run_id, style).await
        } else {
            None
        };
        let lapsed = match lease {
            Some(lease) if lapsed.is_none() => lease.deleted().await,
            _ => lapsed,
        };
        let result = result?;

        let report = printer.await?;
        if jig_core::interrupt::is_interrupted() {
            // Only what failed before the signal: an abandoned combination is skipped, not failed.
            out!(
                "{}",
                report.render(&style, keeps_failed_namespaces(setup.opts.cleanup), true)
            );
            end.reports.push(report);
            let cases_left = &setup.cases[case_index + 1..];
            skip_cases(
                setup,
                cases_left,
                matrix_opts.repeat,
                "interrupted",
                &mut end,
            )?;
            break;
        }
        // The live record lists combinations, so the report's task lists repeat nothing.
        out!(
            "{}",
            report.render(&style, keeps_failed_namespaces(setup.opts.cleanup), true)
        );
        end.reports.push(report);

        if result.failed > 0 {
            end.all_passed = false;
        }

        if let Some(reason) = result.stopped.or(lapsed) {
            end.all_passed = false;
            let cases_left = &setup.cases[case_index + 1..];
            out!(
                "\n{}",
                stop_notice(&reason, result.skipped, cases_left.len(), style)
            );
            end.stopped = Some(stop_summary(reason, cases_left));
            break;
        }

        if result.failed > 0 && setup.opts.fail_fast {
            let cases_left = &setup.cases[case_index + 1..];
            skip_cases(setup, cases_left, matrix_opts.repeat, "fail-fast", &mut end)?;
            break;
        }
    }
    Ok(end)
}

/// Runs each case's one combination, with its tasks as the live rows.
async fn run_single_cases(
    setup: &RunSetup,
    lease: Option<&jig_core::exclusive::RunLease>,
) -> anyhow::Result<RunEnd> {
    let style = setup.style;
    let runner = Runner::new(setup.reactor.clone());
    let mut end = RunEnd {
        reports: Vec::new(),
        stopped: None,
        all_passed: true,
        cleanup: None,
    };

    for (case_index, tc) in setup.cases.iter().enumerate() {
        let scenario = Scenario::from_file(&tc.scenario_file)?;
        let dims = run_combinations(
            &setup.config,
            &scenario,
            &setup.overrides,
            setup.preset_others.as_deref(),
            false,
        )?
        .remove(0);

        if scenario.exclusive
            && let Some(reason) = begin_exclusive(lease, &tc.name, style).await
        {
            let cases_left = &setup.cases[case_index..];
            out!(
                "\n{}",
                exclusive_stop_notice(&reason, cases_left.len(), style)
            );
            end.all_passed = false;
            end.stopped = Some(stop_summary(reason, cases_left));
            break;
        }

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut report = setup.new_report(tc, &scenario);
        report.plan(0, dimension_pairs(&dims));
        let printer = SinglePrinter::new(
            &tc.name,
            report,
            telemetry_for(setup.otlp.as_ref(), &tc.name)?,
            task_ids(&scenario),
            setup.live_enabled,
            style,
            std::time::Instant::now(),
        )
        .with_pause(setup.pause());
        let printer = tokio::spawn(printer.print(rx));

        let outcome = runner
            .run_scenario(
                &tc.name,
                &scenario,
                &setup.config,
                &tc.dir,
                &setup.opts,
                &dims,
                &setup.facts,
                tx,
            )
            .await;
        let lapsed = if scenario.exclusive {
            let kept = outcome
                .as_ref()
                .map_or_default(|result| result.kept_operators.clone());
            end_exclusive(lease, &tc.name, &kept, &setup.opts.run_id, style).await
        } else {
            None
        };
        let lapsed = match lease {
            Some(lease) if lapsed.is_none() => lease.deleted().await,
            _ => lapsed,
        };

        let mut report = printer.await?;
        let interrupted = jig_core::interrupt::is_interrupted();
        // A scenario that failed before the signal keeps its verdict.
        if interrupted && !matches!(&outcome, Ok(result) if !result.cancelled) {
            report.skip(0, "interrupted".to_string());
            end.reports.push(report);
            skip_cases(
                setup,
                &setup.cases[case_index + 1..],
                1,
                "interrupted",
                &mut end,
            )?;
            break;
        }
        let stop = jig_core::environment::stop_reason(setup.reactor.as_ref(), &outcome)
            .await
            .or(lapsed);
        // Recorded as an outcome rather than propagated: unwinding out of the subcommand happens
        // before the JSON report is written, which would leave the one run a retry harness most
        // needs to read about with no file at all.
        let result = match outcome {
            Ok(result) => {
                report.finish(0, result.passed, result.elapsed);
                Some(result)
            }
            Err(error) => {
                errln!("{} {error:#}", style.red("error:"));
                report.error(0, &format!("{error:#}"));
                None
            }
        };
        // Failed before the signal. The live block stood down without leaving its record, so the
        // report carries the task list in either view.
        if interrupted {
            out!(
                "{}",
                report.render(&style, keeps_failed_namespaces(setup.opts.cleanup), true)
            );
            end.reports.push(report);
            skip_cases(
                setup,
                &setup.cases[case_index + 1..],
                1,
                "interrupted",
                &mut end,
            )?;
            break;
        }
        // The live record above lists the same tasks with the same outcomes.
        out!(
            "{}",
            report.render(
                &style,
                keeps_failed_namespaces(setup.opts.cleanup),
                !setup.live_enabled
            )
        );
        end.reports.push(report);

        end.cleanup = result.as_ref().and_then(|result| result.cleanup_elapsed);
        let passed = result.is_some_and(|result| result.passed);
        if !passed {
            end.all_passed = false;
        }

        if let Some(reason) = stop {
            let cases_left = &setup.cases[case_index + 1..];
            out!("\n{}", stop_notice(&reason, 0, cases_left.len(), style));
            end.stopped = Some(stop_summary(reason, cases_left));
            break;
        }

        if !passed && setup.opts.fail_fast {
            let cases_left = &setup.cases[case_index + 1..];
            skip_cases(setup, cases_left, 1, "fail-fast", &mut end)?;
            break;
        }
    }
    Ok(end)
}

/// Records every combination of `cases` as skipped for `reason`, each attempt under `--repeat`,
/// and says how many cases that is. Without them the counts and the reports would leave out what
/// the run planned and did not start.
fn skip_cases(
    setup: &RunSetup,
    cases: &[TestCase],
    repeat: usize,
    reason: &str,
    end: &mut RunEnd,
) -> anyhow::Result<()> {
    for tc in cases {
        let scenario = Scenario::from_file(&tc.scenario_file)?;
        let combinations = setup.combinations(tc, &scenario)?;
        let mut report = setup.new_report(tc, &scenario);
        // Numbered as `MatrixRunner` numbers them: every combination once per attempt.
        let units =
            (1..=repeat).flat_map(|attempt| combinations.iter().map(move |dims| (dims, attempt)));
        for (index, (dims, attempt)) in units.enumerate() {
            report.plan(index, dimension_pairs(dims));
            report.set_attempt(index, attempt, repeat);
            report.skip(index, reason.to_string());
        }
        end.reports.push(report);
    }
    if !cases.is_empty() {
        out!(
            "\n{} jig did not start {} case{}\n",
            setup.style.yellow(&format!("{reason}:")),
            cases.len(),
            if cases.len() == 1 { "" } else { "s" }
        );
    }
    Ok(())
}

fn task_ids(scenario: &Scenario) -> Vec<String> {
    scenario.tasks.iter().map(|t| t.id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing is torn down under `never`, so a hung run has no teardown deadline to wait out.
    #[test]
    fn a_run_that_keeps_its_namespaces_is_given_up_on_after_the_grace_alone() {
        let ten_minutes = std::time::Duration::from_mins(10);
        assert_eq!(
            fallback_exit_after(CleanupMode::Never, ten_minutes),
            RUN_EXIT_GRACE
        );
        assert_eq!(
            fallback_exit_after(CleanupMode::OnSuccess, ten_minutes),
            ten_minutes + RUN_EXIT_GRACE
        );
    }

    #[test]
    fn pause_on_failure_needs_a_terminal_and_one_combination_at_a_time() {
        assert_eq!(pause_refusal(true, 1), None);
        assert!(pause_refusal(false, 1).is_some_and(|r| r.contains("not a terminal")));
        assert!(pause_refusal(true, 2).is_some_and(|r| r.contains("--parallel 2")));
    }

    /// Enter does what the cleanup mode does, so the prompt has to say which that is.
    #[test]
    fn the_pause_prompt_says_what_enter_does_under_each_cleanup_mode() {
        assert!(pause_prompt(CleanupMode::Always).starts_with("Enter deletes the namespaces"));
        assert!(pause_prompt(CleanupMode::OnSuccess).contains("--cleanup on-success keeps"));
        assert!(pause_prompt(CleanupMode::Never).contains("--cleanup never keeps"));
        for mode in [
            CleanupMode::Always,
            CleanupMode::OnSuccess,
            CleanupMode::Never,
        ] {
            assert!(pause_prompt(mode).ends_with("Ctrl+C keeps them and stops the run"));
        }
    }

    #[test]
    fn a_default_preset_alone_is_not_a_matrix_run() {
        // A plain local `jig run` should be one run with readable streaming output, even though
        // jig.yaml sets default_preset, not N buffered combinations.
        assert!(!is_matrix_run(false, None));
    }

    #[test]
    fn an_explicit_preset_is_a_matrix_run() {
        assert!(is_matrix_run(false, Some("nightly")));
    }

    #[test]
    fn all_is_a_matrix_run() {
        assert!(is_matrix_run(true, None));
    }
}
