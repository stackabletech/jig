use std::{
    collections::HashMap,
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
        Config, Scenario, command_line_overrides, discover_test_cases, matrix_combinations,
        parse_duration_str, resolve_dimensions, resolve_overrides, run_combinations,
    },
    errln,
    eventlog::EventLog,
    events::{Event, MatrixEvent},
    executor::{CleanupMode, RunOptions, Runner},
    kube_reactor::KubeReactor,
    live::{LiveDisplay, UnitState, UnitStatus, short_label, varying_dimensions},
    manifest::parse_manifest_documents,
    matrix_runner::{MatrixOptions, MatrixRunner, dimension_pairs},
    out, outln,
    output::{EventFormatter, MatrixFormatter},
    reactor::ProbeFailureKind,
    report::{RunReport, RunSummary, StopSummary},
    style::{ColorChoice, Style},
    telemetry::Telemetry,
    template::TemplateRenderer,
};

#[derive(Parser)]
#[command(name = "jig", version, about = "Kubernetes integration test runner")]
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
    Run {
        /// Run a specific test case
        #[arg(long)]
        case: Option<String>,

        /// When to tear down the test namespace. Defaults to keeping failed namespaces, because
        /// jig runs against throwaway clusters, and a failure is when you want to look at the
        /// pods.
        #[arg(long, default_value = "on-success")]
        cleanup: CleanupArg,

        /// Stop on first failure
        #[arg(long)]
        fail_fast: bool,

        /// Path to jig.yaml config (default: jig.yaml inside --test-directory)
        #[arg(long)]
        config: Option<PathBuf>,

        /// Path to test directory
        #[arg(long, default_value = "tests")]
        test_directory: PathBuf,

        /// Default task deadline, for tasks that declare no `timeout:` (e.g. 5m, 30s)
        #[arg(long, default_value = "5m")]
        timeout: String,

        /// Assertion poll interval (e.g. 5s)
        #[arg(long, default_value = "5s")]
        poll_interval: String,

        /// Cap every task deadline, including one a case declares for itself (e.g. 2m). For
        /// checking that something fails at all, not for a real run.
        #[arg(long, value_name = "DUR")]
        max_timeout: Option<String>,

        /// Timeout for the ordered teardown, including waiting for the namespace to go (e.g. 10m)
        #[arg(long, default_value = "10m")]
        cleanup_timeout: String,

        /// Colour output: auto (a terminal, and NO_COLOR unset), always, or never
        #[arg(long, value_enum, default_value = "auto")]
        color: ColorArg,

        /// Keep output from passing tasks in the failure report
        #[arg(long)]
        verbose: bool,

        /// auto = a live status block when stdout is a terminal; plain = one line per event,
        /// which is what CI wants
        #[arg(long, value_enum, default_value = "auto")]
        progress: ProgressArg,

        /// Write machine-readable results to this path. Kept off stdout so it cannot interleave
        /// with the live output.
        #[arg(long, value_name = "PATH")]
        report_json: Option<PathBuf>,

        /// Write the results as JUnit XML to this path, one testcase per combination, for CI
        /// systems that show test results natively.
        #[arg(long, value_name = "PATH")]
        report_junit: Option<PathBuf>,

        /// When a combination fails, write its namespace's objects, events and container logs to
        /// <PATH>/<namespace>/ before teardown. Secrets are written without their values.
        #[arg(long, value_name = "PATH")]
        dump_dir: Option<PathBuf>,

        /// Append one JSON object per event to this path (NDJSON). Readable by lnav and jq, and
        /// unlike the in-memory failure report it keeps everything.
        #[arg(long, value_name = "PATH")]
        log_json: Option<PathBuf>,

        /// Export OpenTelemetry spans for this run to an OTLP endpoint (e.g.
        /// http://localhost:4318). Also enabled by OTEL_EXPORTER_OTLP_ENDPOINT, in which case pass
        /// this with no value to use it.
        #[arg(long, value_name = "URL", num_args = 0..=1, default_missing_value = "")]
        otlp: Option<String>,

        /// Disable assertions (demo mode)
        #[arg(long)]
        no_assertions: bool,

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

        /// Give a `type: image` dimension a custom image. Repeatable, one dimension each:
        /// --image zookeeper_version=oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev
        #[arg(long = "image", value_parser = parse_key_value)]
        images: Vec<(String, String)>,

        /// Override a detected cluster fact (repeatable, e.g. --fact openshift=true)
        #[arg(long = "fact", value_parser = parse_key_value)]
        facts: Vec<(String, String)>,

        /// Run all dimension combinations
        #[arg(long)]
        all: bool,

        /// Use a named preset (implies --all for unpinned dimensions)
        #[arg(long)]
        preset: Option<String>,

        /// Number of parallel combinations (default: 1)
        #[arg(long, default_value = "1")]
        parallel: usize,
    },

    /// List available test cases
    List {
        #[command(subcommand)]
        what: ListCommands,
    },

    /// Check every case for problems that need no cluster
    Lint {
        #[arg(long, default_value = "tests")]
        test_directory: PathBuf,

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

        /// Path to test directory
        #[arg(long, default_value = "tests")]
        test_directory: PathBuf,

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

        /// Give a `type: image` dimension a custom image. Repeatable, one dimension each:
        /// --image zookeeper_version=oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev
        #[arg(long = "image", value_parser = parse_key_value)]
        images: Vec<(String, String)>,
    },
}

#[derive(Subcommand)]
enum ListCommands {
    /// List test cases
    Cases {
        #[arg(long, default_value = "tests")]
        test_directory: PathBuf,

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
        #[arg(long, default_value = "tests")]
        test_directory: PathBuf,

        /// Path to jig.yaml config (default: jig.yaml inside --test-directory)
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

/// Show what a step will execute, and check what can be checked without a cluster.
///
/// A `program:` is checked for existence only: nothing reads the file, and a compiled binary is as
/// valid as a script.
fn render_command(
    command: &jig_core::config::Command,
    renderer: &TemplateRenderer,
    case_dir: &Path,
) -> anyhow::Result<()> {
    match command {
        jig_core::config::Command::Shell(shell) => {
            outln!("{}", renderer.render_string(shell)?);
        }
        jig_core::config::Command::Program(spec) => {
            let program = renderer.render_string(&spec.program)?;
            let path = case_dir.join(&program);
            if !path.exists() {
                anyhow::bail!(
                    "program '{program}' does not exist at {} — the path is relative to the case \
                     directory",
                    path.display()
                );
            }
            let mut args = Vec::new();
            for arg in &spec.args {
                args.push(renderer.render_string(arg)?);
            }
            outln!(
                "{} {} (in {}{})",
                path.display(),
                args.join(" "),
                renderer.render_string(&spec.pod)?,
                match &spec.container {
                    Some(c) => format!(", container {}", renderer.render_string(c)?),
                    None => String::new(),
                }
            );
        }
    }
    Ok(())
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
fn run_hint(plan: &jig_core::plan::Plan, test_directory: &std::path::Path) -> String {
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
        "To run one combination, paste its line after --set:\n  jig run --test-directory {} \
         --case {}{sets}\n\n",
        test_directory.display(),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ProgressArg {
    Auto,
    Plain,
    Tty,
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

/// `--report-json` and `--report-junit`, written to files rather than stdout so they cannot
/// interleave with the live output of a parallel run.
///
/// Both are attempted before either failure is returned, so a bad path for one does not cost the
/// other.
fn write_reports(
    json: Option<&std::path::Path>,
    junit: Option<&std::path::Path>,
    reports: &[RunReport],
    opts: &RunOptions,
    stopped: Option<StopSummary>,
) -> anyhow::Result<()> {
    let namespace_kept = !matches!(opts.cleanup, CleanupMode::Always);
    let mut failures = Vec::new();
    if let Some(path) = junit {
        let xml = jig_core::junit::render(&opts.run_id, reports, namespace_kept, stopped.as_ref());
        match std::fs::write(path, xml) {
            Ok(()) => outln!("\n  JUnit XML written to {}", path.display()),
            Err(e) => failures.push(format!("failed to write {}: {e}", path.display())),
        }
    }
    if let Some(path) = json {
        let mut summary = RunSummary::from_reports(&opts.run_id, reports, namespace_kept);
        // A run stopped at startup has no combination, which `from_reports` reads as all passed.
        summary.passed &= stopped.is_none();
        summary.stopped = stopped;
        let json = serde_json::to_string_pretty(&summary)?;
        match std::fs::write(path, json + "\n") {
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

/// How long the signal handler waits, after its teardown, for the run path to write its report and
/// exit before exiting itself. Covers a run that hangs; a telemetry flush is the slowest normal step.
const RUN_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Once interrupted, waits for the signal handler's teardown and exits 130. Call it after the
/// report has been written; returns at once for a run that was not interrupted.
async fn exit_if_interrupted() {
    if !jig_core::interrupt::is_interrupted() {
        return;
    }
    while !jig_core::interrupt::is_teardown_finished() {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    jig_core::interrupt::terminate_process_groups();
    std::process::exit(130);
}

/// Tear down whatever this run created, then exit.
///
/// A second Ctrl+C exits immediately, since teardown can hang on the namespace being escaped.
async fn handle_interrupt(reactor: Arc<KubeReactor>, opts: RunOptions, style: Style) {
    wait_for_stop_signal().await;
    jig_core::interrupt::mark_interrupted();
    // Commands run in their own process groups, so the signal reached only jig.
    jig_core::interrupt::terminate_process_groups();

    // The live block repaints on a ticker from the printer task. It stands down as soon as it sees
    // the interrupt flag set above, but that is one tick away — printing before it does means the
    // repaint erases whatever we said.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let namespaces = jig_core::interrupt::outstanding_namespaces();
    if namespaces.is_empty() {
        outln!("\n{}", style.yellow("interrupted"));
        exit_after_grace().await;
    }

    outln!(
        "\n{} tearing down {} namespace(s) — press Ctrl+C again to leave them",
        style.yellow("interrupted,"),
        namespaces.len()
    );

    let selector = jig_core::stamp::run_selector(&opts.run_id);
    tokio::spawn(async move {
        wait_for_stop_signal().await;
        jig_core::interrupt::terminate_process_groups();
        outln!("leaving namespaces behind — kubectl delete ns -l {selector}");
        std::process::exit(130);
    });

    for namespace in namespaces {
        let deadline = std::time::Instant::now() + opts.cleanup_timeout;
        // The case directory is only the working directory for a `helm uninstall`, and by here the
        // run is already over. `.` keeps the interrupt path from needing state it does not have.
        let warn = |message: String| outln!("  {} {message}", style.yellow("warning:"));
        match jig_core::teardown::ordered_teardown(
            reactor.as_ref(),
            &namespace,
            &[],
            deadline,
            opts.poll_interval,
            &warn,
        )
        .await
        {
            Ok(()) => outln!("  {} {namespace}", style.green("removed")),
            Err(e) => match e.downcast_ref::<jig_core::teardown::StillTerminating>() {
                Some(still) => outln!(
                    "  {} {namespace}  {}",
                    style.yellow("deleting"),
                    jig_core::report::left_behind(&namespace, Some(&still.conditions))
                ),
                None => outln!("  {} {namespace}: {e:#}", style.red("left behind")),
            },
        }
    }

    exit_after_grace().await;
}

/// Lets the run path write its report and exit first, and exits 130 only if it has not.
async fn exit_after_grace() -> ! {
    jig_core::interrupt::mark_teardown_finished();
    tokio::time::sleep(RUN_EXIT_GRACE).await;
    // A step that spawned a command after the first terminate would otherwise outlive jig.
    jig_core::interrupt::terminate_process_groups();
    std::process::exit(130);
}

fn parse_key_value(s: &str) -> Result<(String, String), String> {
    let pos = s
        .find('=')
        .ok_or_else(|| format!("invalid format '{s}', expected key=value"))?;
    Ok((s[..pos].to_string(), s[pos + 1..].to_string()))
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
    tracing_subscriber::fmt::init();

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
            log_json,
            dump_dir,
            otlp,
            no_assertions,
            sets,
            adds,
            images,
            all,
            preset,
            parallel,
        } => {
            let mut config = Config::from_file(&config_path(config, &test_directory))?;

            // Resolve preset: explicit --preset > default_preset (unless --all)
            let effective_preset = if preset.is_some() {
                preset.clone()
            } else if !all {
                config.default_preset.clone()
            } else {
                None
            };

            let preset_line = effective_preset.as_ref().map(|name| {
                if preset.is_some() {
                    name.clone()
                } else {
                    format!("{name} (default)")
                }
            });

            let overrides = command_line_overrides(
                &mut config,
                &sets,
                &adds,
                &images,
                effective_preset.as_deref(),
            )?;
            let preset_default = effective_preset
                .as_ref()
                .and_then(|name| config.presets.get(name))
                .and_then(|p| p.default.clone());
            let preset_cases = match effective_preset
                .as_ref()
                .and_then(|name| config.presets.get(name))
            {
                Some(p) => {
                    if p.cases.is_some() && case.is_some() {
                        anyhow::bail!(
                            "cannot use --case with a preset that has cases:. \
                             Use --set to override individual dimensions instead."
                        );
                    }
                    p.cases.clone()
                }
                None => None,
            };

            let cases = discover_test_cases(&test_directory)?;
            if cases.is_empty() {
                errln!("No test cases found in {}", test_directory.display());
                std::process::exit(EXIT_REFUSED);
            }

            let filtered: Vec<_> = if let Some(ref name) = case {
                cases.into_iter().filter(|c| c.name == *name).collect()
            } else if let Some(ref preset_cases) = preset_cases {
                cases
                    .into_iter()
                    .filter(|c| preset_cases.contains(&c.name))
                    .collect()
            } else {
                cases
            };

            if filtered.is_empty() {
                errln!("Test case '{}' not found", case.as_deref().unwrap_or("?"));
                std::process::exit(EXIT_REFUSED);
            }

            // One id for the whole invocation, so every combination's objects share it and
            // `-l jig.stackable.tech/run=<id>` selects the run rather than one namespace.
            let opts = RunOptions {
                run_id: jig_core::stamp::new_run_id(),
                assertions_enabled: !no_assertions,
                cleanup: cleanup.into(),
                fail_fast,
                cleanup_timeout: parse_duration_str(&cleanup_timeout)?,
                dump: dump_dir.map(jig_core::dump::StateDump::new),
                timeout: parse_duration_str(&timeout)?,
                poll_interval: parse_duration_str(&poll_interval)?,
                max_timeout: max_timeout.as_deref().map(parse_duration_str).transpose()?,
            };

            // Built per case once the run has started, so a bad endpoint has to be refused here.
            if let Some(otlp) = &otlp {
                Telemetry::check_endpoint(otlp_endpoint(otlp))?;
            }

            let is_matrix = is_matrix_run(all, preset.as_deref());
            // What is about to run, before it starts running. Unconditional, and printed even
            // when it is "1 case, 1 combination": the question it answers is whether `--set` or a
            // preset narrowed things the way you meant, which needs answering just as much when
            // the answer is one. Planned before connecting, so a refused `--add` or `--image`
            // needs no cluster.
            let planned = jig_core::plan::plan(
                &config,
                &filtered,
                &overrides,
                preset_default.as_deref(),
                is_matrix,
            )?;

            let style = Style::new(color.into());
            let reactor = Arc::new(KubeReactor::new().await?);

            // Facts about the target cluster, detected once per run: they describe the cluster, not
            // the test, so they do not vary by case or combination. Printed rather than applied
            // silently — a run that behaves differently for a reason it never mentioned is the
            // failure mode this feature would otherwise introduce.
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
                            if let Err(e) = write_reports(
                                report_json.as_deref(),
                                report_junit.as_deref(),
                                &[],
                                &opts,
                                Some(stopped),
                            ) {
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

            // Everything the run decided before it started, in one block with a blank line under
            // it: the alternative is a few unlabelled lines that read like the first test's output.
            // Cluster identity first because it is the one that makes a run destructive in the
            // wrong place, and `--cleanup`/`--no-assertions` because they silently change what a
            // green run means.

            outln!("cluster        {}", reactor.cluster());
            outln!(
                "run            {}",
                jig_core::stamp::run_selector(&opts.run_id)
            );
            outln!("cluster facts  {}", facts.summary());
            outln!("plan           {}", planned.summary());
            if let Some(preset_line) = preset_line {
                outln!("preset         {preset_line}");
            }
            for (name, values) in &config.command_line.added {
                for value in values {
                    outln!("added          {name}={value} (--add, not declared in jig.yaml)");
                }
            }
            for (name, image) in &config.command_line.images {
                outln!("custom image   {name}={image} (--image)");
            }
            if !opts.assertions_enabled {
                outln!("assertions     disabled (--no-assertions)");
            }
            if !matches!(opts.cleanup, CleanupMode::OnSuccess) {
                outln!("cleanup        {}", cleanup_description(opts.cleanup));
            }
            outln!();

            // Before any namespace is created, and before the name check, whose warnings about
            // an unresolvable kind would otherwise bury this refusal.
            let missing = jig_core::preflight::check_kinds_served(
                &config,
                &filtered,
                &overrides,
                preset_default.as_deref(),
                is_matrix,
                &facts,
                reactor.as_ref(),
            )
            .await?;
            if !missing.is_empty() {
                errln!(
                    "{}",
                    style.red("the cluster does not serve kinds this run applies:")
                );
                for m in &missing {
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

            let preflight = jig_core::preflight::check_cluster_scoped_names(
                &config,
                &filtered,
                &overrides,
                preset_default.as_deref(),
                &facts,
                reactor.as_ref(),
            )
            .await?;
            for warning in &preflight.warnings {
                errln!("{} {warning}", style.yellow("warning:"));
            }
            if preflight.has_violations() {
                errln!(
                    "{}",
                    style.red(
                        "cluster-scoped objects with a name that does not vary per combination:"
                    )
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

            STARTED.store(true, Ordering::SeqCst);
            tokio::spawn(handle_interrupt(reactor.clone(), opts.clone(), style));

            if is_matrix {
                let matrix_opts = MatrixOptions { parallel };
                let mut all_passed = true;
                let mut reports = Vec::new();
                let mut stopped = None;

                for (case_index, tc) in filtered.iter().enumerate() {
                    let scenario = Scenario::from_file(&tc.scenario_file)?;
                    // The preset's `default:` has to be applied per case: it pins whatever
                    // dimensions *this* case declares, which the preset cannot know up front.
                    let combinations = matrix_combinations(
                        &config,
                        &scenario,
                        &overrides,
                        preset_default.as_deref(),
                    )?;

                    // Only when there is no live block. The summary line names the case, live and
                    // in the record it leaves behind, so with the block up this printed the name
                    // twice — and a single-case run never printed it at all, which is the kind of
                    // difference between the two modes that makes them read as different tools.
                    if progress == ProgressArg::Plain {
                        outln!("=== {} ===", tc.name);
                    }

                    // Print matrix events as they arrive; combinations interleave, each line
                    // carries its [i/n].
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                    let case_name = tc.name.clone();
                    let live_enabled = progress != ProgressArg::Plain;
                    // Every combination runs the same scenario, so one task list serves them all.
                    let task_ids: Vec<String> =
                        scenario.tasks.iter().map(|t| t.id.clone()).collect();
                    let event_log = match &log_json {
                        Some(path) => match EventLog::create(path, &tc.name) {
                            Ok(log) => Some(Arc::new(log)),
                            Err(e) => {
                                errln!("warning: {e:#}");
                                None
                            }
                        },
                        None => None,
                    };
                    let telemetry = telemetry_for(otlp.as_ref(), &tc.name)?;
                    let report_dir = test_directory.clone();
                    let command_line = config.command_line.clone();
                    let printer = tokio::spawn(async move {
                        let mut formatter = MatrixFormatter::with_style(style);
                        let mut report = RunReport::new(&case_name, &report_dir, verbose)
                            .with_command_line(&command_line);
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
                                MatrixEvent::Planned { combinations, .. } => {
                                    for (index, dims) in combinations.iter().enumerate() {
                                        report.plan(index, dims.clone());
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
                                                label: short_label(dims, &varying),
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
                                    live.update(*index, |u| u.elapsed = started.elapsed());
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
                                // reason is printed below and again after the summary.
                                MatrixEvent::Stopped { .. } => {}
                            }
                            // With the live view up, a routine event belongs in its unit's pane,
                            // not scrolling past. Only failures interrupt.
                            if let (
                                Some(log),
                                MatrixEvent::Scenario {
                                    index,
                                    event: inner,
                                },
                            ) = (&event_log, &event)
                            {
                                // Losing the log should never fail a run.
                                let _ = log.write(Some(*index), inner);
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

                            // A new task starts with a clean pane: the previous task's lines are
                            // history, and history is what made the pane useless while a long
                            // assertion polled in silence.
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

                            let worth_printing = !live.is_enabled()
                                || match &event {
                                    MatrixEvent::Scenario { event, .. } => {
                                        jig_core::live::is_notable(event)
                                    }
                                    MatrixEvent::CombinationErrored { .. }
                                    | MatrixEvent::Stopped { .. } => true,
                                    _ => false,
                                };

                            // Formatted unconditionally, then printed or not. The formatter learns
                            // the combination count from `Planned`, which is never notable — so
                            // routing only notable events through it left the total at zero and
                            // every failure line prefixed `[1/0]`.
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
                        if let Some(log) = &event_log {
                            log.flush();
                        }
                        if let Some(telemetry) = &telemetry {
                            telemetry.shutdown();
                        }
                        (formatter, report)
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

                    let (formatter, report) = printer.await?;
                    if jig_core::interrupt::is_interrupted() {
                        reports.push(report);
                        break;
                    }
                    let keeps_failed_namespace = !matches!(opts.cleanup, CleanupMode::Always);
                    out!("{}", report.render(&style, keeps_failed_namespace));
                    reports.push(report);
                    out!("{}", formatter.failure_summary());
                    outln!(
                        "\n  {} passed, {} failed, {} skipped of {} combinations\n",
                        result.passed,
                        result.failed,
                        result.skipped,
                        result.total
                    );

                    if result.failed > 0 {
                        all_passed = false;
                    }

                    if let Some(reason) = result.stopped {
                        all_passed = false;
                        let cases_left = filtered.len() - case_index - 1;
                        out!(
                            "{}",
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

                let code = jig_core::environment::run_exit_code(
                    jig_core::interrupt::is_interrupted(),
                    stopped.is_some(),
                    all_passed,
                );
                // The summary line ends in a blank line; the stop notice and the report lines do
                // not.
                let gap = stopped.is_some() || report_json.is_some() || report_junit.is_some();
                let written = write_reports(
                    report_json.as_deref(),
                    report_junit.as_deref(),
                    &reports,
                    &opts,
                    stopped,
                );
                // Last, so the delete command is where the reader's eye ends. An interrupt tears
                // down every namespace the run kept, so there is nothing to delete by run.
                if !jig_core::interrupt::is_interrupted() {
                    out!(
                        "{}{}",
                        if gap { "\n" } else { "" },
                        jig_core::report::render_run(
                            &opts.run_id,
                            &reports,
                            !matches!(opts.cleanup, CleanupMode::Always),
                            style
                        )
                    );
                }
                written?;
                exit_if_interrupted().await;

                if code != 0 {
                    std::process::exit(code);
                }
            } else {
                let runner = Runner::new(reactor.clone());
                let mut all_passed = true;
                let mut reports = Vec::new();
                let mut stopped = None;

                for (case_index, tc) in filtered.iter().enumerate() {
                    let scenario = Scenario::from_file(&tc.scenario_file)?;
                    let dims = run_combinations(
                        &config,
                        &scenario,
                        &overrides,
                        preset_default.as_deref(),
                        false,
                    )?
                    .remove(0);
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

                    let formatter = EventFormatter::with_style(style);
                    // The same failure report as the matrix path: a single run still benefits
                    // from the task timeline, the namespace and a reproduce command.
                    let case_name = tc.name.clone();
                    let report_dims = dimension_pairs(&dims);
                    let live_enabled = progress != ProgressArg::Plain;
                    // One combination would be one uninformative row, so for a single run the
                    // unit is the task: the whole DAG is on screen, including what has not
                    // started yet.
                    let task_ids: Vec<String> =
                        scenario.tasks.iter().map(|t| t.id.clone()).collect();
                    let event_log = match &log_json {
                        Some(path) => match EventLog::create(path, &tc.name) {
                            Ok(log) => Some(Arc::new(log)),
                            Err(e) => {
                                errln!("warning: {e:#}");
                                None
                            }
                        },
                        None => None,
                    };
                    let telemetry = telemetry_for(otlp.as_ref(), &tc.name)?;
                    let report_dir = test_directory.clone();
                    let command_line = config.command_line.clone();
                    let printer = tokio::spawn(async move {
                        let mut report = RunReport::new(&case_name, &report_dir, verbose)
                            .with_command_line(&command_line);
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
                            if let Some(log) = &event_log {
                                let _ = log.write(None, &event);
                            }
                            if let Some(telemetry) = &telemetry {
                                telemetry.record(None, &event);
                            }

                            // The step list, in the one place both loops share — so it cannot be
                            // written twice and drift.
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
                                // The reason this exists: teardown runs after every task row has
                                // finished, so without a phase on the summary line the block sits
                                // at "7/7 done" for the 10-30s it takes and reads as a hang.
                                Event::StateDumpStarted { .. } => {
                                    live.set_phase(jig_core::live::Phase::SavingState);
                                }
                                Event::CleanupStarted => {
                                    live.set_phase(jig_core::live::Phase::CleaningUp);
                                }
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
                                // come from `apply_step_event` above, which both loops share.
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
                        if let Some(log) = &event_log {
                            log.flush();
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
                    if jig_core::interrupt::is_interrupted() {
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
                    out!(
                        "{}",
                        report.render(&style, !matches!(opts.cleanup, CleanupMode::Always))
                    );
                    reports.push(report);

                    match result {
                        Some(result) => {
                            if !result.passed {
                                all_passed = false;
                            }

                            // The duration is the test's, not the command's. Cleanup is named
                            // separately so it stays out of the number you compare between runs
                            // while still accounting for the wall clock — it was 15.3s of a 37.6s
                            // zk-smoke run.
                            let cleanup = match result.cleanup_elapsed {
                                Some(elapsed) => {
                                    format!(", cleanup {:.1}s", elapsed.as_secs_f64())
                                }
                                None => String::new(),
                            };
                            outln!(
                                "\n  {} passed, {} failed, {} skipped ({:.1}s{cleanup})\n",
                                result.tasks_passed,
                                result.tasks_failed,
                                result.tasks_skipped,
                                result.elapsed.as_secs_f64()
                            );
                        }
                        None => all_passed = false,
                    }

                    if let Some(reason) = stop {
                        let cases_left = filtered.len() - case_index - 1;
                        out!("{}", stop_notice(&reason, 0, cases_left, style));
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

                let code = jig_core::environment::run_exit_code(
                    jig_core::interrupt::is_interrupted(),
                    stopped.is_some(),
                    all_passed,
                );
                // The summary line ends in a blank line; the stop notice and the report lines do
                // not.
                let gap = stopped.is_some() || report_json.is_some() || report_junit.is_some();
                let written = write_reports(
                    report_json.as_deref(),
                    report_junit.as_deref(),
                    &reports,
                    &opts,
                    stopped,
                );
                // Last, so the delete command is where the reader's eye ends. An interrupt tears
                // down every namespace the run kept, so there is nothing to delete by run.
                if !jig_core::interrupt::is_interrupted() {
                    out!(
                        "{}{}",
                        if gap { "\n" } else { "" },
                        jig_core::report::render_run(
                            &opts.run_id,
                            &reports,
                            !matches!(opts.cleanup, CleanupMode::Always),
                            style
                        )
                    );
                }
                written?;
                exit_if_interrupted().await;

                if code != 0 {
                    std::process::exit(code);
                }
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
                let cases = discover_test_cases(&test_directory)?;
                if cases.is_empty() {
                    errln!("No test cases found in {}", test_directory.display());
                    std::process::exit(EXIT_REFUSED);
                }

                let filtered: Vec<_> = if let Some(ref name) = case {
                    cases.into_iter().filter(|c| c.name == *name).collect()
                } else {
                    cases
                };

                if filtered.is_empty() {
                    errln!("Test case '{}' not found", case.as_deref().unwrap_or("?"));
                    std::process::exit(EXIT_REFUSED);
                }

                if expanded {
                    let config = Config::from_file(&config_path(config, &test_directory))?;

                    let (preset_pins, preset_cases, preset_default) =
                        if let Some(ref preset_name) = preset {
                            let p = config.presets.get(preset_name).ok_or_else(|| {
                                anyhow::anyhow!("preset '{preset_name}' not found")
                            })?;
                            let resolved = resolve_overrides(&config.dimensions, &p.set)?;
                            (resolved, p.cases.clone(), p.default.clone())
                        } else {
                            (HashMap::new(), None, None)
                        };

                    let cases_to_show: Vec<_> = if let Some(ref pc) = preset_cases {
                        filtered
                            .into_iter()
                            .filter(|c| pc.contains(&c.name))
                            .collect()
                    } else {
                        filtered
                    };

                    let plan = jig_core::plan::plan(
                        &config,
                        &cases_to_show,
                        &preset_pins,
                        preset_default.as_deref(),
                        true,
                    )?;

                    // A listed combination is space-separated `name=value` pairs and `--set` takes
                    // exactly that, so the transformation is mechanical. Say it once, with a real
                    // example instead of a placeholder nobody can paste.
                    out!("{}", run_hint(&plan, &test_directory));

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
                            "To run one:  jig run --test-directory {} --case {}",
                            test_directory.display(),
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

        Commands::Lint {
            test_directory,
            config,
            deny_warnings,
            color,
        } => {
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
            let mut config = Config::from_file(&config_path(config, &test_directory))?;
            let cases = discover_test_cases(&test_directory)?;
            let tc = cases
                .iter()
                .find(|c| c.name == case)
                .ok_or_else(|| anyhow::anyhow!("test case '{case}' not found"))?;

            let scenario = Scenario::from_file(&tc.scenario_file)?;
            // The same resolution the run path uses, so `--set` means one thing across subcommands:
            // `last` expands here too, and a key naming no dimension is an error rather than a
            // preview of something else.
            let overrides = command_line_overrides(&mut config, &sets, &adds, &images, None)?;
            // Only for its refusals, such as an `--add` the rendered combination does not select.
            jig_core::plan::plan(&config, std::slice::from_ref(tc), &overrides, None, false)?;
            let dims = resolve_dimensions(&config.dimensions, &scenario.dimensions, &overrides)?;
            // `render` never touches a cluster, so nothing can be detected: facts default to their
            // undetected values. A case whose `if:` reads a fact renders its false branch here.
            let renderer = TemplateRenderer::new(
                "jig-preview-ns",
                &jig_core::config::merge_consts(
                    &config.consts,
                    &scenario.consts,
                    &config.dimensions,
                )?,
                &dims,
                &jig_core::facts::ClusterFacts::detect(&[]),
                &tc.dir,
            )?;

            STARTED.store(true, Ordering::SeqCst);
            outln!("# Scenario: {}", tc.name);
            outln!("# Tasks: {}", scenario.tasks.len());
            let supplied = config.command_line.flags(&dimension_pairs(&dims));
            if !supplied.is_empty() {
                outln!("# Not declared in jig.yaml:{supplied}");
            }
            outln!();

            for task in &scenario.tasks {
                outln!("# Task: {}", task.id);

                // No cluster here, so a `vars:` binding cannot be read. Substituting the binding
                // itself keeps the rest of the template renderable *and* makes `render` the way to
                // see what a task is about to read out of the cluster.
                let renderer = if task.vars.is_empty() {
                    renderer.clone()
                } else {
                    let mut names: Vec<&String> = task.vars.keys().collect();
                    names.sort();
                    let placeholders: HashMap<String, String> = names
                        .iter()
                        .map(|name| {
                            let b = &task.vars[*name];
                            outln!("# reads {}: {}/{}.{}", name, b.kind, b.name, b.field);
                            (
                                (*name).clone(),
                                format!("<{}/{}.{}>", b.kind, b.name, b.field),
                            )
                        })
                        .collect();
                    renderer.with_vars(&placeholders)
                };

                for step in &task.steps {
                    match step {
                        jig_core::config::Step::Manifests(step) => {
                            let file_path = tc.dir.join(&step.path);
                            match std::fs::read_to_string(&file_path) {
                                Ok(content) => {
                                    let manifest = renderer
                                        .render_string(&content)
                                        .with_context(|| format!("in {}", step.path))?;
                                    outln!("# manifests: {}", step.path);
                                    outln!("{manifest}");

                                    // Render is the only check that costs no cluster, so it
                                    // validates rather than only templating: Tera accepting a file
                                    // says nothing about whether jig will. Printed first on
                                    // purpose — the rendered document is what you need to see to
                                    // understand the error, and it goes to stdout while the error
                                    // goes to stderr.
                                    let mut docs = parse_manifest_documents(&manifest)
                                        .with_context(|| format!("in {}", step.path))?;

                                    // Resolved here too, so a `$jig/fromFile` naming a file that
                                    // is not there fails without a cluster. The contents are not
                                    // printed: they are on disk already, and a 2KB fixture inlined
                                    // into the preview buries the document it belongs to.
                                    for doc in &mut docs {
                                        if let jig_core::manifest::ManifestDocument::Apply(value) =
                                            doc
                                        {
                                            jig_core::manifest::resolve_from_file(value, &tc.dir)
                                                .with_context(|| format!("in {}", step.path))?;
                                        }
                                    }
                                }
                                Err(e) => {
                                    errln!(
                                        "# Warning: could not read {}: {e}",
                                        file_path.display()
                                    );
                                }
                            }
                        }
                        jig_core::config::Step::Run(step) => {
                            outln!("# run:");
                            render_command(&step.command, &renderer, &tc.dir)?;
                        }
                        jig_core::config::Step::Assert(step) => {
                            outln!("# assert:");
                            render_command(&step.command, &renderer, &tc.dir)?;
                        }
                        jig_core::config::Step::Helm(step) => {
                            outln!("# helm:");
                            outln!(
                                "{}",
                                jig_core::executor::helm_command(
                                    step,
                                    "jig-preview-ns",
                                    &renderer
                                )?
                            );
                            // The values are the half you cannot otherwise see. Rendered here for
                            // the same reason `render` exists at all: a mistake in them costs a
                            // chart install to discover.
                            if let Some(path) = &step.values {
                                let file = tc.dir.join(renderer.render_string(path)?);
                                let raw = std::fs::read_to_string(&file).with_context(|| {
                                    format!(
                                        "failed to read helm values {} — the path is relative to \
                                         the case directory",
                                        file.display()
                                    )
                                })?;
                                outln!("# values ({}):", file.display());
                                for line in renderer.render_string(&raw)?.lines() {
                                    outln!("  {line}");
                                }
                            }
                        }
                        jig_core::config::Step::Patch(step) => {
                            outln!("# patch: {}", step.target());
                            let raw = yaml_serde::to_string(&step.body)?;
                            outln!("{}", renderer.render_string(&raw)?);
                        }
                        jig_core::config::Step::Delete(step) => {
                            match step.recreated {
                                Some(window) => outln!(
                                    "# delete: {}, recreated within {window:.0?}",
                                    step.target()
                                ),
                                None => outln!("# delete: {}", step.target()),
                            }
                            let raw = yaml_serde::to_string(&step.target)?;
                            outln!("{}", renderer.render_string(&raw)?);
                        }
                    }
                }
                outln!();
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn no_preset_and_no_all_is_not_a_matrix_run() {
        assert!(!is_matrix_run(false, None));
    }
}
