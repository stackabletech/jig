use std::{
    collections::HashMap,
    io::IsTerminal,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Context;
use clap::{Parser, Subcommand, ValueEnum};
use jig_core::{
    config::{
        Config, RunSelection, Scenario, TEST_DIRECTORY_SEARCH, command_line_overrides,
        discover_test_cases, find_test_directory, parse_duration_str, resolve_dimensions,
        run_combinations, select_run,
    },
    errln,
    events::{Event, MatrixEvent},
    executor::{CleanupMode, RunOptions, Runner},
    kube_reactor::KubeReactor,
    live::{LiveDisplay, UnitState, UnitStatus, short_label, varying_dimensions},
    matrix_runner::{MatrixOptions, MatrixRunner, dimension_pairs},
    out, outln,
    output::{EventFormatter, MatrixFormatter},
    reactor::ProbeFailureKind,
    report::{RunReport, RunSummary, StopSummary},
    style::{ColorChoice, Style},
    telemetry::Telemetry,
};

const WHAT: &str = "What runs";
const HOW: &str = "How it runs";
const CLEANUP: &str = "Cleanup";
const OUTPUT: &str = "Output and reports";
const REFERENCE: &str = concat!(
    "Every flag, and the language of jig.yaml and a case: ",
    env!("CARGO_PKG_REPOSITORY"),
    "/blob/main/docs/reference.md"
);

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
enum Commands {
    /// Run test cases
    #[command(after_help = REFERENCE)]
    Run {
        /// Directory holding jig.yaml and one directory per case (default: the first of ., tests
        /// and tests/jig that has a jig.yaml)
        #[arg(help_heading = WHAT, long)]
        test_directory: Option<PathBuf>,

        /// Path to jig.yaml config (default: jig.yaml inside --test-directory)
        #[arg(help_heading = WHAT, long)]
        config: Option<PathBuf>,

        /// Run a specific test case
        #[arg(help_heading = WHAT, long)]
        case: Option<String>,

        /// Run all dimension combinations
        #[arg(help_heading = WHAT, long)]
        all: bool,

        /// Use a named preset (implies --all for unpinned dimensions)
        #[arg(help_heading = WHAT, long)]
        preset: Option<String>,

        /// Set dimension values. Repeatable, and comma-separated so a whole combination from
        /// `jig list cases --expanded` pastes in one go:
        /// --set use_server_tls=true,zookeeper_version=3.9.4
        #[arg(help_heading = WHAT, long = "set", value_parser = parse_key_value, value_delimiter = ',')]
        sets: Vec<(String, String)>,

        /// Add a value jig.yaml does not declare to a dimension's values for this run. Repeatable:
        /// --add zookeeper_version=3.9.7. It runs wherever the run expands the dimension; add
        /// --set zookeeper_version=3.9.7 to run it alone
        #[arg(help_heading = WHAT, long = "add", value_parser = parse_key_value)]
        adds: Vec<(String, String)>,

        /// Give a `type: image` dimension a custom image, for every version or for one:
        /// --image zookeeper_version=oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev or
        /// --image zookeeper_version=3.9.5=<image>, repeatable
        #[arg(help_heading = WHAT, long = "image", value_parser = parse_key_value)]
        images: Vec<(String, String)>,

        /// Override a detected cluster fact (repeatable, e.g. --fact openshift=true)
        #[arg(help_heading = WHAT, long = "fact", value_parser = parse_key_value)]
        facts: Vec<(String, String)>,

        /// Number of combinations to run at once
        #[arg(help_heading = HOW, long, default_value = "1", value_parser = parse_parallel)]
        parallel: usize,

        /// Run every selected combination N times, each in its own namespace, to measure a flaky
        /// failure
        #[arg(help_heading = HOW, long, value_name = "N", default_value = "1", value_parser = parse_repeat)]
        repeat: usize,

        /// Default task deadline, for tasks that declare no `timeout:` (e.g. 5m, 30s)
        #[arg(help_heading = HOW, long, default_value = "5m", value_parser = parse_duration_arg)]
        timeout: std::time::Duration,

        /// Cap every task deadline, including one a case declares for itself (e.g. 2m). For
        /// checking that something fails at all, not for a real run.
        #[arg(help_heading = HOW, long, value_name = "DUR", value_parser = parse_duration_arg)]
        max_timeout: Option<std::time::Duration>,

        /// Assertion poll interval (e.g. 5s)
        #[arg(help_heading = HOW, long, default_value = "5s", value_parser = parse_duration_arg)]
        poll_interval: std::time::Duration,

        /// Stop on first failure
        #[arg(help_heading = HOW, long)]
        fail_fast: bool,

        /// Disable assertions (demo mode)
        #[arg(help_heading = HOW, long)]
        no_assertions: bool,

        /// When to tear down the test namespace. Defaults to keeping failed namespaces, because
        /// jig runs against throwaway clusters, and a failure is when you want to look at the
        /// pods.
        #[arg(help_heading = CLEANUP, long, default_value = "on-success")]
        cleanup: CleanupArg,

        /// Timeout for the ordered teardown, including waiting for the namespace to go (e.g. 10m)
        #[arg(help_heading = CLEANUP, long, default_value = "10m", value_parser = parse_duration_arg)]
        cleanup_timeout: std::time::Duration,

        /// auto = a live status block when stdout is a terminal; plain = one line per event,
        /// which is what CI wants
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

        /// Which combinations --dump-dir saves: failure = only a combination in which a task
        /// failed; always = every combination, passed ones too, for evidence that a run passed
        /// for the right reason
        #[arg(help_heading = OUTPUT, long, value_enum, default_value = "failure", requires = "dump_dir")]
        dump_on: DumpOnArg,

        /// Export OpenTelemetry spans for this run to an OTLP endpoint (e.g.
        /// http://localhost:4318). Also enabled by OTEL_EXPORTER_OTLP_ENDPOINT, in which case pass
        /// this with no value to use it.
        #[arg(help_heading = OUTPUT, long, value_name = "URL", num_args = 0..=1, default_missing_value = "")]
        otlp: Option<String>,
    },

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

        /// Colour output: auto (a terminal, and NO_COLOR unset), always, or never
        #[arg(long, value_enum, default_value = "auto")]
        color: ColorArg,
    },

    /// List available test cases
    List {
        #[command(subcommand)]
        what: ListCommands,
    },

    /// Check every case for problems that need no cluster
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
    /// Render templates for a test case (dry-run, no cluster needed)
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
        /// --add zookeeper_version=3.9.7. It runs wherever the run expands the dimension; add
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
        .map(|combination| format!(" --set {}", combination.label()))
        .unwrap_or_default();

    format!(
        "To run one combination, paste its line after --set:\n  jig run{directory_flag} --case \
         {}{sets}\n\n",
        case.name
    )
}

/// A dimension value as a line in a listing.
///
/// An `image` dimension's value is a mapping; its custom image is shown beside the version.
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
        std::process::exit(EXIT_REFUSED);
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
    std::process::exit(EXIT_REFUSED);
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
    std::process::exit(EXIT_REFUSED);
}

#[derive(Clone, ValueEnum)]
enum CleanupArg {
    Always,
    OnSuccess,
    Never,
}

/// Only reached for the non-default modes, which is why `on-success` says nothing about keeping a
/// failed namespace — that is what the startup block is not printing.
fn cleanup_description(mode: CleanupMode) -> &'static str {
    match mode {
        CleanupMode::Always => "always (--cleanup always) — failed namespaces are deleted too",
        CleanupMode::OnSuccess => "on-success",
        CleanupMode::Never => "never (--cleanup never) — namespaces are left behind",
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
    let namespace_kept = !matches!(opts.cleanup, CleanupMode::Always);
    let mut failures = Vec::new();
    if let Some(path) = &paths.markdown {
        let markdown = jig_core::markdown::render(reports, stopped.as_ref(), context);
        match write_creating_parents(path, markdown.as_bytes()) {
            Ok(()) => outln!("\n  Markdown written to {}", path.display()),
            Err(e) => failures.push(format!("failed to write {}: {e}", path.display())),
        }
    }
    if let Some(path) = &paths.junit {
        let xml = jig_core::junit::render(&opts.run_id, reports, namespace_kept, stopped.as_ref());
        match write_creating_parents(path, xml.as_bytes()) {
            Ok(()) => outln!("\n  JUnit XML written to {}", path.display()),
            Err(e) => failures.push(format!("failed to write {}: {e}", path.display())),
        }
    }
    if let Some(path) = &paths.json {
        let summary = RunSummary::from_reports(
            &opts.run_id,
            reports,
            namespace_kept,
            stopped,
            context.operators.clone(),
        );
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

/// Once interrupted, exits 130. Call it after the reports have been written; returns at once for a
/// run that was not interrupted.
fn exit_if_interrupted() {
    if !jig_core::interrupt::is_interrupted() {
        return;
    }
    jig_core::interrupt::terminate_process_groups();
    std::process::exit(130);
}

/// Stops the run on Ctrl+C or SIGTERM and leaves its teardown to the run path, which uninstalls
/// what it installed and keeps what the cleanup mode keeps.
///
/// A second signal exits at once and leaves the namespaces behind, since teardown can hang on the
/// namespace being escaped. Without one, this exits at [`fallback_exit_after`], which covers a run
/// that hangs and cannot cut off a teardown that keeps to its deadline.
async fn handle_interrupt(opts: RunOptions, style: Style) {
    wait_for_stop_signal().await;
    jig_core::interrupt::mark_interrupted();
    // Commands run in their own process groups, so the signal reached only jig. Teardown's keep
    // running to their deadline.
    jig_core::interrupt::terminate_test_process_groups();

    let run_id = opts.run_id.clone();
    let leave = move || {
        jig_core::interrupt::terminate_process_groups();
        outln!("leaving namespaces behind — jig cleanup --run {run_id}");
        std::process::exit(130);
    };
    let on_second_signal = leave.clone();
    tokio::spawn(async move {
        wait_for_stop_signal().await;
        on_second_signal();
    });

    // The live block repaints on a ticker from the printer task. It stands down as soon as it sees
    // the interrupt flag set above, but that is one tick away — printing before it does means the
    // repaint erases whatever we said.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    if matches!(opts.cleanup, CleanupMode::Never) {
        outln!("\n{}", style.yellow("interrupted"));
    } else {
        outln!(
            "\n{} tearing down — press Ctrl+C again to leave the namespaces behind",
            style.yellow("interrupted,")
        );
    }

    tokio::time::sleep(fallback_exit_after(opts.cleanup, opts.cleanup_timeout)).await;
    leave();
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

/// The cases `selection` runs, out of `cases`, narrowed to `case` when one is named. Exits
/// refusing the command when that leaves none.
fn selected_cases(
    cases: Vec<jig_core::config::TestCase>,
    case: Option<&str>,
    selection: &RunSelection,
    test_directory: &Path,
) -> Vec<jig_core::config::TestCase> {
    if let Some(name) = case {
        refuse_unknown_case(name, &cases, test_directory);
    }
    let selected: Vec<_> = cases
        .into_iter()
        .filter(|c| case.is_none_or(|name| c.name == name) && selection.runs_case(&c.name))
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
        std::process::exit(EXIT_REFUSED);
    }
    selected
}

/// Exits refusing the command when `name` is none of `cases`, listing them.
fn refuse_unknown_case(name: &str, cases: &[jig_core::config::TestCase], test_directory: &Path) {
    if cases.iter().any(|c| c.name == name) {
        return;
    }
    let names: Vec<&str> = cases.iter().map(|c| c.name.as_str()).collect();
    errln!(
        "No case '{name}' in {}. Its cases: {}",
        test_directory.display(),
        names.join(", ")
    );
    std::process::exit(EXIT_REFUSED);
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
    config: &Config,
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
fn refuse_unserved_kinds(missing: &[jig_core::preflight::MissingKind], style: Style) {
    if missing.is_empty() {
        return;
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
    std::process::exit(EXIT_REFUSED);
}

/// Prints the name check's warnings, and exits refusing the run when combinations would share a
/// cluster-scoped object.
fn refuse_shared_names(preflight: &jig_core::preflight::Report, style: Style) {
    for warning in &preflight.warnings {
        errln!("{} {warning}", style.yellow("warning:"));
    }
    if !preflight.has_violations() {
        return;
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
    std::process::exit(EXIT_REFUSED);
}

/// The table of combinations and the counts, which an interrupted run has no result for. `cleanup`
/// is how long the teardown of a run of one combination took, when it ran. `live` is whether the
/// live view left a record of each case on screen.
fn print_results(
    reports: &[RunReport],
    cleanup: Option<std::time::Duration>,
    live: bool,
    style: Style,
) {
    if jig_core::interrupt::is_interrupted() {
        return;
    }
    out!(
        "{}",
        jig_core::report::render_combinations(reports, live, style)
    );
    out!("{}", jig_core::report::render_repeats(reports, style));
    outln!("\n{}", jig_core::report::render_counts(reports, cleanup));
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
    // The counts end in a blank line; the stop notice and the report lines do not.
    let gap = paths.any() || (interrupted && stopped.is_some());
    let written = write_reports(paths, reports, opts, stopped, context);
    // Last, so the delete command is where the reader's eye ends. An interrupted run printed no
    // failure report, so it names each namespace instead.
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
                !matches!(opts.cleanup, CleanupMode::Always),
                style
            )
        );
    }
    written?;
    exit_if_interrupted();

    if code != 0 {
        std::process::exit(code);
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
            std::process::exit(1);
        }
        return Ok(());
    }

    let counts = format!(
        "{} namespace{} and {} cluster-scoped object{}",
        found.namespaces.len(),
        if found.namespaces.len() == 1 { "" } else { "s" },
        found.objects.len(),
        if found.objects.len() == 1 { "" } else { "s" },
    );
    if dry_run {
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
        let again = match target {
            jig_core::cleanup::Target::Run(_) => "run again without --dry-run",
            jig_core::cleanup::Target::All => "run again with --yes instead of --dry-run",
        };
        outln!(
            "would remove {counts} labelled {selector} from {}; {again}",
            reactor.cluster()
        );
        if !found.problems.is_empty() {
            std::process::exit(1);
        }
        return Ok(());
    }

    outln!(
        "removing {counts} labelled {selector} from {}",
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
        std::process::exit(1);
    }
    if !found.problems.is_empty() {
        outln!("removed {counts}; kinds that could not be listed may hold more");
        std::process::exit(1);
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

/// The exit code of a command that refused to start, the same one clap uses for a command line it
/// cannot parse.
const EXIT_REFUSED: i32 = 2;

/// Set once a command has read its input and passed its startup checks. An error before that is a
/// refusal and exits [`EXIT_REFUSED`]; after it, the error is the command's result and exits 1.
static STARTED: AtomicBool = AtomicBool::new(false);

#[tokio::main]
async fn main() {
    if let Err(error) = run_command().await {
        errln!("Error: {error:?}");
        let code = if STARTED.load(Ordering::SeqCst) {
            1
        } else {
            EXIT_REFUSED
        };
        std::process::exit(code);
    }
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

    let cli = Cli::parse();

    match cli.command {
        Commands::Run {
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
        } => {
            let (test_directory, found) = test_directory_or_search(test_directory);
            refuse_wrong_test_directory(&test_directory, config.as_deref());
            let config_flag = config.clone();
            let mut config = Config::from_file(&config_path(config, &test_directory))?;

            let selection = select_run(
                &mut config,
                &sets,
                &adds,
                &images,
                preset.as_deref(),
                all,
                case.as_deref(),
            )?;
            let preset_line = selection.preset.as_ref().map(|name| {
                if preset.is_some() {
                    name.clone()
                } else {
                    format!("{name} (default)")
                }
            });
            let overrides = selection.overrides.clone();
            let preset_others = selection.others.clone();

            let cases = discover_test_cases(&test_directory)?;
            if cases.is_empty() {
                errln!("No test cases found in {}", test_directory.display());
                std::process::exit(EXIT_REFUSED);
            }

            let filtered = selected_cases(cases, case.as_deref(), &selection, &test_directory);

            // One id for the whole invocation, so every combination's objects share it and
            // `-l jig.stackable.tech/run=<id>` selects the run rather than one namespace.
            let mut opts = RunOptions {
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
            // `--repeat` turns even one combination into several units, which run through the
            // matrix path so they can run at once. It does not change which combinations run:
            // that is still `is_matrix`.
            let queued = is_matrix || repeat > 1;
            // A run of one combination per case runs nothing at once.
            let parallel = if queued { parallel } else { 1 };
            // Printed even for "1 case, 1 combination", because it says whether `--set` or a
            // preset narrowed things the way you meant. Planned before connecting, so a refused
            // `--add` or `--image` needs no cluster.
            let planned = jig_core::plan::plan(
                &config,
                &filtered,
                &overrides,
                preset_others.as_deref(),
                is_matrix,
            )?;

            let style = Style::new(color.into());
            // Never into a pipe, where cursor movement is garbage in the log.
            let live_enabled = progress == ProgressArg::Auto && std::io::stdout().is_terminal();
            let reactor = Arc::new(KubeReactor::new().await?);

            // Detected once per run: facts describe the cluster, not the test, so they do not vary
            // by case or combination. Printed, so a run that behaves differently says why.
            let groups = match jig_core::reactor::Reactor::api_groups(reactor.as_ref())
                .await
                .with_context(|| format!("cannot use the cluster {}", reactor.cluster()))
            {
                Ok(groups) => groups,
                // Only `/api` or `/apis` failing gets here. A server that answers `/version` but
                // refuses those, a rejected credential or an untrusted certificate would fail a
                // retry the same way, so only the server not answering is the environment's.
                Err(error) => {
                    match jig_core::reactor::Reactor::check_reachable(reactor.as_ref()).await {
                        Ok(()) => return Err(error),
                        Err(failure) if failure.kind == ProbeFailureKind::NoAnswer => {
                            errln!("Error: {error:?}");
                            let stopped = StopSummary {
                                reason: format!("{:#}", failure.error),
                                cases_not_started: filtered
                                    .iter()
                                    .map(|tc| tc.name.clone())
                                    .collect(),
                            };
                            let context = jig_core::markdown::RunContext {
                                elapsed: None,
                                parallel,
                                facts: None,
                                operators: None,
                            };
                            if let Err(e) =
                                write_reports(&report_paths, &[], &opts, Some(stopped), &context)
                            {
                                errln!("Error: {e:?}");
                            }
                            std::process::exit(jig_core::environment::EXIT_STOPPED);
                        }
                        Err(failure) => return Err(failure.error),
                    }
                }
            };
            let mut facts = jig_core::facts::ClusterFacts::detect(&groups);
            facts.apply_overrides(&fact_overrides.into_iter().collect())?;

            let kinds = jig_core::preflight::check_kinds_served(
                &config,
                &filtered,
                &overrides,
                preset_others.as_deref(),
                is_matrix,
                &facts,
                reactor.as_ref(),
            )
            .await?;
            let operators = find_operators(reactor.as_ref(), &kinds.applied).await;
            if let (Some(dump), Ok(found)) = (&mut opts.dump, &operators) {
                dump.operator_pods = found.pods_by_namespace();
            }

            print_startup_block(
                reactor.cluster(),
                &opts,
                &facts,
                &operators,
                &planned,
                preset_line.as_deref(),
                &config,
                &test_directory,
                found,
            );

            // Before any namespace is created, and before the name check, whose warnings about
            // an unresolvable kind would otherwise bury this refusal.
            refuse_unserved_kinds(&kinds.missing, style);

            let preflight = jig_core::preflight::check_cluster_scoped_names(
                &config,
                &filtered,
                &overrides,
                preset_others.as_deref(),
                &facts,
                reactor.as_ref(),
            )
            .await?;
            refuse_shared_names(&preflight, style);

            STARTED.store(true, Ordering::SeqCst);
            tokio::spawn(handle_interrupt(opts.clone(), style));
            let run_started = std::time::Instant::now();

            if queued {
                let matrix_opts = MatrixOptions { parallel, repeat };
                let mut all_passed = true;
                let mut reports = Vec::new();
                let mut stopped = None;

                for (case_index, tc) in filtered.iter().enumerate() {
                    let scenario = Scenario::from_file(&tc.scenario_file)?;
                    // The preset's `others:` has to be applied per case: it pins whatever
                    // dimensions *this* case declares, which the preset cannot know up front.
                    let combinations = run_combinations(
                        &config,
                        &scenario,
                        &overrides,
                        preset_others.as_deref(),
                        is_matrix,
                    )?;

                    // The live block's summary line names the case, live and in the record it
                    // leaves behind. Without it, nothing else in the log does.
                    if !live_enabled {
                        outln!("=== {} ===", tc.name);
                    }

                    // Print matrix events as they arrive; combinations interleave, each line
                    // carries its [i/n].
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                    let case_name = tc.name.clone();
                    // Every combination runs the same scenario, so one task list serves them all.
                    let task_ids: Vec<String> =
                        scenario.tasks.iter().map(|t| t.id.clone()).collect();
                    let telemetry = telemetry_for(otlp.as_ref(), &tc.name)?;
                    let report_dir = test_directory.clone();
                    let command_line = config.command_line_for(&scenario);
                    let report_config = config_flag.clone();
                    let report_facts = facts.clone();
                    let printer = tokio::spawn(async move {
                        let mut formatter = MatrixFormatter::with_style(style);
                        let mut report = RunReport::new(&case_name, &report_dir, verbose)
                            .with_test_directory_given(!found)
                            .with_command_line(&command_line)
                            .with_config(report_config.as_deref())
                            .with_facts(&report_facts)
                            .with_max_timeout(max_timeout);
                        let mut live = LiveDisplay::new(live_enabled, style);
                        let started = std::time::Instant::now();
                        live.set_context(&case_name, started);

                        let mut ticker =
                            tokio::time::interval(std::time::Duration::from_millis(120));
                        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

                        loop {
                            let event = tokio::select! {
                                received = rx.recv() => match received {
                                    Some(event) => event,
                                    None => break,
                                },
                                // Nothing is emitted while a task waits on a resource, so without
                                // a tick the elapsed time would sit frozen for 20 seconds.
                                _ = ticker.tick() => {
                                    live.tick();
                                    live.refresh();
                                    continue;
                                }
                            };
                            match &event {
                                MatrixEvent::Planned {
                                    combinations,
                                    attempts,
                                    repeat,
                                    ..
                                } => {
                                    for (index, dims) in combinations.iter().enumerate() {
                                        report.plan(index, dims.clone());
                                        report.set_attempt(index, attempts[index], *repeat);
                                        if let Some(telemetry) = &telemetry {
                                            telemetry.plan(index, dims.clone());
                                        }
                                    }
                                    let varying = varying_dimensions(combinations);
                                    live.set_units(
                                        combinations
                                            .iter()
                                            .enumerate()
                                            .map(|(index, dims)| UnitState {
                                                tag: format!(
                                                    "[{}/{}]",
                                                    index + 1,
                                                    combinations.len()
                                                ),
                                                label: jig_core::report::with_attempt(
                                                    &short_label(dims, &varying),
                                                    attempts[index],
                                                    *repeat,
                                                ),
                                                status: UnitStatus::Pending,
                                                detail: String::new(),
                                                steps: jig_core::live::task_rows(&task_ids),
                                                elapsed: std::time::Duration::ZERO,
                                                started: None,
                                                progress: None,
                                                namespace: None,
                                            })
                                            .collect(),
                                    );
                                }
                                MatrixEvent::CombinationStarted { index } => {
                                    live.update(*index, |u| {
                                        u.status = UnitStatus::Running;
                                        u.started = Some(std::time::Instant::now());
                                    });
                                }
                                MatrixEvent::Scenario { index, event } => {
                                    report.observe(*index, event);
                                    // Show what it is doing, and for an assertion what it is
                                    // waiting for, which is the most useful thing on screen.
                                    // Just the task: a combination row is the only place the
                                    // task level appears at all, since it has no row of its own.
                                    // Anything finer belongs to the step rows below.
                                    let detail = match event {
                                        Event::TaskStarted { task_id } => Some(task_id.clone()),
                                        Event::StateDumpStarted { .. } => {
                                            Some("saving state".to_string())
                                        }
                                        Event::CleanupStarted => Some("cleaning up".to_string()),
                                        _ => None,
                                    };
                                    if let Some(detail) = detail {
                                        live.update(*index, |u| u.detail = detail);
                                    }
                                    live.update(*index, |u| {
                                        jig_core::live::apply_task_event(u, event);
                                    });
                                }
                                MatrixEvent::CombinationFinished {
                                    index,
                                    passed,
                                    elapsed,
                                } => {
                                    report.finish(*index, *passed, *elapsed);
                                    let status = if *passed {
                                        UnitStatus::Passed
                                    } else {
                                        UnitStatus::Failed
                                    };
                                    let elapsed = *elapsed;
                                    live.update(*index, |u| {
                                        u.status = status;
                                        u.elapsed = elapsed;
                                    });
                                }
                                MatrixEvent::CombinationErrored { index, error } => {
                                    report.error(*index, error);
                                    // Failed rather than a status of its own: the row is an
                                    // outcome and this one did not pass. What kind of not-passing
                                    // it was is the failure report's job, which prints it as
                                    // ERRORED with the error underneath.
                                    live.update(*index, |u| u.status = UnitStatus::Failed);
                                }
                                MatrixEvent::CombinationSkipped { index, reason } => {
                                    report.skip(*index, reason.clone());
                                    let reason = reason.clone();
                                    live.update(*index, |u| {
                                        u.status = UnitStatus::Skipped;
                                        u.detail = reason;
                                    });
                                }
                                // The combination's own outcome already set its row, and the
                                // reason is printed below, before the table.
                                MatrixEvent::Stopped { .. } => {}
                            }
                            if let (
                                Some(telemetry),
                                MatrixEvent::Scenario {
                                    index,
                                    event: inner,
                                },
                            ) = (&telemetry, &event)
                            {
                                telemetry.record(Some(*index), inner);
                            }

                            // A new task starts with a clean pane, so a long assertion polling in
                            // silence is not shown under the previous task's lines.
                            if let MatrixEvent::Scenario {
                                index,
                                event: Event::TaskStarted { task_id },
                            } = &event
                            {
                                let position = task_ids.iter().position(|t| t == task_id);
                                let total = task_ids.len();
                                live.update(*index, |u| {
                                    u.progress = position.map(|p| (p + 1, total));
                                });
                            }

                            // With the live view up, a routine event belongs in its unit's pane,
                            // not scrolling past. Only failures interrupt.
                            let worth_printing = !live.is_enabled()
                                || match &event {
                                    MatrixEvent::Scenario { event, .. } => {
                                        jig_core::live::is_notable(event)
                                    }
                                    MatrixEvent::CombinationErrored { .. }
                                    | MatrixEvent::Stopped { .. } => true,
                                    _ => false,
                                };

                            // Formatted unconditionally, then printed or not: the formatter learns
                            // the combination count from `Planned`, which is never notable.
                            let output_line = formatter.format(&event);
                            if worth_printing {
                                live.log(&output_line);
                            } else {
                                live.refresh();
                            }
                        }

                        for line in live.finish() {
                            outln!("{line}");
                        }
                        if let Some(telemetry) = &telemetry {
                            telemetry.shutdown();
                        }
                        report
                    });

                    let result = MatrixRunner::run(
                        &tc.name,
                        &scenario,
                        &config,
                        &tc.dir,
                        &opts,
                        &matrix_opts,
                        &combinations,
                        &facts,
                        reactor.clone(),
                        tx,
                    )
                    .await?;

                    let report = printer.await?;
                    if jig_core::interrupt::is_interrupted() {
                        reports.push(report);
                        break;
                    }
                    let keeps_failed_namespace = !matches!(opts.cleanup, CleanupMode::Always);
                    // The live record lists combinations, so the report's task lists repeat nothing.
                    out!("{}", report.render(&style, keeps_failed_namespace, true));
                    reports.push(report);

                    if result.failed > 0 {
                        all_passed = false;
                    }

                    if let Some(reason) = result.stopped {
                        all_passed = false;
                        let cases_left = filtered.len() - case_index - 1;
                        out!(
                            "\n{}",
                            stop_notice(&reason, result.skipped, cases_left, style)
                        );
                        stopped = Some(StopSummary {
                            reason,
                            cases_not_started: filtered[case_index + 1..]
                                .iter()
                                .map(|tc| tc.name.clone())
                                .collect(),
                        });
                        break;
                    }
                }

                print_results(&reports, None, live_enabled, style);
                let context = jig_core::markdown::RunContext {
                    elapsed: Some(run_started.elapsed()),
                    parallel,
                    facts: Some(facts.summary()),
                    operators: operators.as_ref().ok().cloned(),
                };
                finish_run(
                    &reports,
                    stopped,
                    all_passed,
                    &report_paths,
                    &opts,
                    &context,
                    style,
                )?;
            } else {
                let runner = Runner::new(reactor.clone());
                let mut all_passed = true;
                let mut reports = Vec::new();
                let mut stopped = None;
                let mut cleanup = None;

                for (case_index, tc) in filtered.iter().enumerate() {
                    let scenario = Scenario::from_file(&tc.scenario_file)?;
                    let dims = run_combinations(
                        &config,
                        &scenario,
                        &overrides,
                        preset_others.as_deref(),
                        false,
                    )?
                    .remove(0);
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

                    let formatter = EventFormatter::with_style(style);
                    // The same failure report as the matrix path: a single run still benefits
                    // from the task timeline, the namespace and a reproduce command.
                    let case_name = tc.name.clone();
                    let report_dims = dimension_pairs(&dims);
                    // One combination would be one uninformative row, so for a single run the
                    // unit is the task: the whole DAG is on screen, including what has not
                    // started yet.
                    let task_ids: Vec<String> =
                        scenario.tasks.iter().map(|t| t.id.clone()).collect();
                    let telemetry = telemetry_for(otlp.as_ref(), &tc.name)?;
                    let report_dir = test_directory.clone();
                    let command_line = config.command_line_for(&scenario);
                    let report_config = config_flag.clone();
                    let report_facts = facts.clone();
                    let printer = tokio::spawn(async move {
                        let mut report = RunReport::new(&case_name, &report_dir, verbose)
                            .with_test_directory_given(!found)
                            .with_command_line(&command_line)
                            .with_config(report_config.as_deref())
                            .with_facts(&report_facts)
                            .with_max_timeout(max_timeout);
                        report.plan(0, report_dims);
                        let mut live = LiveDisplay::new(live_enabled, style);
                        live.set_units(
                            task_ids
                                .iter()
                                .map(|id| UnitState {
                                    tag: id.clone(),
                                    label: String::new(),
                                    status: UnitStatus::Pending,
                                    detail: String::new(),
                                    steps: Vec::new(),
                                    elapsed: std::time::Duration::ZERO,
                                    started: None,
                                    progress: None,
                                    namespace: None,
                                })
                                .collect(),
                        );

                        let index_of = |task_id: &str| task_ids.iter().position(|t| t == task_id);
                        let run_started = std::time::Instant::now();
                        live.set_context(&case_name, run_started);
                        // Namespace creation happens before the first task, so the run starts here
                        // rather than in the DAG.
                        live.set_phase(jig_core::live::Phase::SettingUp);
                        let mut task_started = std::time::Instant::now();

                        let mut ticker =
                            tokio::time::interval(std::time::Duration::from_millis(120));
                        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

                        loop {
                            let event = tokio::select! {
                                received = rx.recv() => match received {
                                    Some(event) => event,
                                    None => break,
                                },
                                _ = ticker.tick() => {
                                    live.tick();
                                    live.refresh();
                                    continue;
                                }
                            };
                            report.observe(0, &event);
                            if let Some(telemetry) = &telemetry {
                                telemetry.record(None, &event);
                            }

                            // Shared with the matrix loop, so the two step lists cannot drift.
                            if let Some(task_id) = event.task_id()
                                && let Some(i) = index_of(task_id)
                            {
                                let elapsed = task_started.elapsed();
                                live.update(i, |u| {
                                    u.elapsed = elapsed;
                                    jig_core::live::apply_step_event(u, &event);
                                });
                            }

                            match &event {
                                Event::ScenarioStarted { namespace, .. } => {
                                    live.set_namespace(namespace);
                                }
                                Event::TaskStarted { task_id } => {
                                    task_started = std::time::Instant::now();
                                    live.set_phase(jig_core::live::Phase::Running);
                                    if let Some(i) = index_of(task_id) {
                                        live.update(i, |u| {
                                            u.status = UnitStatus::Running;
                                            u.started = Some(std::time::Instant::now());
                                        });
                                    }
                                }
                                // Teardown runs after every task row has finished, so without a
                                // phase the summary line sits at "7/7 done" and reads as a hang.
                                Event::StateDumpStarted { .. } => {
                                    live.set_phase(jig_core::live::Phase::SavingState);
                                }
                                Event::CleanupStarted => {
                                    live.set_phase(jig_core::live::Phase::CleaningUp);
                                }
                                Event::ScenarioCompleted {
                                    passed: false,
                                    cancelled: false,
                                    ..
                                } => live.set_scenario_failed(),
                                Event::TaskCompleted { task_id } => {
                                    if let Some(i) = index_of(task_id) {
                                        let elapsed = task_started.elapsed();
                                        live.update(i, |u| {
                                            u.status = UnitStatus::Passed;
                                            u.elapsed = elapsed;
                                        });
                                    }
                                }
                                Event::TaskFailed { task_id, .. } => {
                                    if let Some(i) = index_of(task_id) {
                                        let elapsed = task_started.elapsed();
                                        live.update(i, |u| {
                                            u.status = UnitStatus::Failed;
                                            u.elapsed = elapsed;
                                        });
                                    }
                                }
                                Event::TaskSkipped { task_id, reason } => {
                                    if let Some(i) = index_of(task_id) {
                                        let detail = format!("skipped: {reason}");
                                        live.update(i, |u| {
                                            u.status = UnitStatus::Skipped;
                                            u.detail = detail;
                                        });
                                    }
                                }
                                Event::TaskCancelled { task_id, .. } => {
                                    if let Some(i) = index_of(task_id) {
                                        let elapsed = task_started.elapsed();
                                        live.update(i, |u| {
                                            u.status = UnitStatus::Skipped;
                                            u.detail = "cancelled".to_string();
                                            u.elapsed = elapsed;
                                        });
                                    }
                                }
                                // Only task-level status is set here. A step's own row and detail
                                // come from `apply_step_event` above; the matrix loop uses
                                // `apply_task_event` instead.
                                _ => {}
                            }

                            if !live.is_enabled() || jig_core::live::is_notable(&event) {
                                live.log(&formatter.format(&event));
                            } else {
                                live.refresh();
                            }
                        }

                        for line in live.finish() {
                            outln!("{line}");
                        }
                        if let Some(telemetry) = &telemetry {
                            telemetry.shutdown();
                        }
                        report
                    });

                    let outcome = runner
                        .run_scenario(
                            &tc.name, &scenario, &config, &tc.dir, &opts, &dims, &facts, tx,
                        )
                        .await;

                    let mut report = printer.await?;
                    let interrupted = jig_core::interrupt::is_interrupted();
                    // A scenario that failed before the signal keeps its verdict.
                    if interrupted && !matches!(&outcome, Ok(result) if !result.cancelled) {
                        report.skip(0, "interrupted".to_string());
                        reports.push(report);
                        break;
                    }
                    let stop = jig_core::environment::stop_reason(reactor.as_ref(), &outcome).await;
                    // Recorded as an outcome rather than propagated: unwinding out of the
                    // subcommand happens before the JSON report is written, which would leave the
                    // one run a retry harness most needs to read about with no file at all.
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
                    // An interrupted run names its namespaces in `finish_run` instead.
                    if interrupted {
                        reports.push(report);
                        break;
                    }
                    // The live record above lists the same tasks with the same outcomes.
                    out!(
                        "{}",
                        report.render(
                            &style,
                            !matches!(opts.cleanup, CleanupMode::Always),
                            !live_enabled
                        )
                    );
                    reports.push(report);

                    cleanup = result.as_ref().and_then(|result| result.cleanup_elapsed);
                    if !result.is_some_and(|result| result.passed) {
                        all_passed = false;
                    }

                    if let Some(reason) = stop {
                        let cases_left = filtered.len() - case_index - 1;
                        out!("\n{}", stop_notice(&reason, 0, cases_left, style));
                        stopped = Some(StopSummary {
                            reason,
                            cases_not_started: filtered[case_index + 1..]
                                .iter()
                                .map(|tc| tc.name.clone())
                                .collect(),
                        });
                        break;
                    }
                }

                print_results(&reports, cleanup, live_enabled, style);
                let context = jig_core::markdown::RunContext {
                    elapsed: Some(run_started.elapsed()),
                    parallel,
                    facts: Some(facts.summary()),
                    operators: operators.as_ref().ok().cloned(),
                };
                finish_run(
                    &reports,
                    stopped,
                    all_passed,
                    &report_paths,
                    &opts,
                    &context,
                    style,
                )?;
            }
        }

        Commands::List { what } => match what {
            ListCommands::Cases {
                test_directory,
                config,
                case,
                expanded,
                preset,
            } => {
                let (test_directory, found) = test_directory_or_search(test_directory);
                refuse_wrong_test_directory(&test_directory, config.as_deref());
                let cases = discover_test_cases(&test_directory)?;
                if cases.is_empty() {
                    errln!("No test cases found in {}", test_directory.display());
                    std::process::exit(EXIT_REFUSED);
                }

                let filtered: Vec<_> = if let Some(ref name) = case {
                    refuse_unknown_case(name, &cases, &test_directory);
                    cases.into_iter().filter(|c| c.name == *name).collect()
                } else {
                    cases
                };

                if expanded {
                    let mut config = Config::from_file(&config_path(config, &test_directory))?;

                    // Every combination, as `--all` would run them, or the named preset's.
                    let listed = select_run(
                        &mut config,
                        &[],
                        &[],
                        &[],
                        preset.as_deref(),
                        true,
                        case.as_deref(),
                    )?;
                    // What the same command without `--all` picks, which is what "(default)" and
                    // the example name. It refuses what that run refuses.
                    let plain_run = select_run(
                        &mut config,
                        &[],
                        &[],
                        &[],
                        preset.as_deref(),
                        false,
                        case.as_deref(),
                    )?;

                    let cases_to_show =
                        selected_cases(filtered, case.as_deref(), &listed, &test_directory);

                    let mut plan = jig_core::plan::plan_with_default(
                        &config,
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
            }
            ListCommands::Dimensions {
                test_directory,
                config,
            } => {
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
            }
        },

        // `--all` is the other half of the required group, so no `--run` means it.
        Commands::Cleanup {
            run,
            all: _,
            yes,
            dry_run,
            cleanup_timeout,
            color,
        } => {
            let target = match run {
                Some(id) => {
                    if !is_run_id(&id) {
                        errln!(
                            "{id:?} is not a run id: a run id is the hex string the startup block \
                             prints as `run  jig.stackable.tech/run=<id>`"
                        );
                        std::process::exit(EXIT_REFUSED);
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
                std::process::exit(EXIT_REFUSED);
            }
            let style = Style::new(color.into());
            let reactor = KubeReactor::new().await?;
            STARTED.store(true, Ordering::SeqCst);
            cleanup_command(&reactor, &target, dry_run, cleanup_timeout, style).await?;
        }

        Commands::Lint {
            test_directory,
            config,
            deny_warnings,
            color,
        } => {
            let (test_directory, _) = test_directory_or_search(test_directory);
            refuse_wrong_test_directory(&test_directory, config.as_deref());
            let config_file = config_path(config, &test_directory);
            let cases = discover_test_cases(&test_directory)?;
            if cases.is_empty() {
                errln!("No test cases found in {}", test_directory.display());
                std::process::exit(EXIT_REFUSED);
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
                std::process::exit(1);
            }
        }

        Commands::Render {
            case,
            config,
            test_directory,
            sets,
            adds,
            images,
        } => {
            let (test_directory, _) = test_directory_or_search(test_directory);
            refuse_wrong_test_directory(&test_directory, config.as_deref());
            let mut config = Config::from_file(&config_path(config, &test_directory))?;
            let cases = discover_test_cases(&test_directory)?;
            refuse_unknown_case(&case, &cases, &test_directory);
            let tc = cases
                .iter()
                .find(|c| c.name == case)
                .context("an unknown case was refused above")?;

            let scenario = Scenario::from_file(&tc.scenario_file)?;
            // The same resolution the run path uses, so `--set` means one thing across subcommands:
            // `last` expands here too, and a key naming no dimension is an error rather than a
            // preview of something else.
            let overrides = command_line_overrides(&mut config, &sets, &adds, &images, None)?;
            // Only for its refusals, such as an `--add` the rendered combination does not select.
            jig_core::plan::plan(&config, std::slice::from_ref(tc), &overrides, None, false)?;
            let dims = resolve_dimensions(&config.dimensions, &scenario.dimensions, &overrides)?;
            let consts = jig_core::config::merge_consts(&config, &scenario)?;

            STARTED.store(true, Ordering::SeqCst);
            let mut out = String::new();
            let rendered = jig_core::render::render(
                tc,
                &scenario,
                &consts,
                &dims,
                &config.command_line_for(&scenario),
                &mut out,
            );
            out!("{out}");
            rendered?;
        }
    }

    Ok(())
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
    fn a_default_preset_alone_is_not_a_matrix_run() {
        // A plain local `jig run` should be one run with readable streaming output, even though
        // jig.yaml sets default_preset — not N buffered combinations.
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
