use bbq_core::{
    config::{
        apply_preset_default, discover_test_cases, expand_matrix_with_pins, merge_preset_overrides,
        parse_duration_str, resolve_dimensions, resolve_overrides, Config, Scenario,
    },
    executor::{CleanupMode, RunOptions, Runner},
    kube_reactor::KubeReactor,
    live::{short_label, varying_dimensions, LiveDisplay, UnitState, UnitStatus},
    matrix_runner::{dimension_pairs, MatrixOptions, MatrixRunner},
    output::{sanitize, EventFormatter, MatrixFormatter},
    report::{RunReport, RunSummary},
    style::{ColorChoice, Style},
    template::TemplateRenderer,
};
use clap::{Parser, Subcommand, ValueEnum};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "bbq", about = "better better kuttl - Kubernetes test runner")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run test cases
    Run {
        /// Run a specific test case
        #[arg(long)]
        case: Option<String>,

        /// When to tear down the test namespace. Defaults to keeping failed namespaces, because
        /// bbq runs against throwaway clusters and a failure is exactly when you want to look
        /// at the pods.
        #[arg(long, default_value = "on-success")]
        cleanup: CleanupArg,

        /// Stop on first failure
        #[arg(long)]
        fail_fast: bool,

        /// Path to bbq.yaml config
        #[arg(long, default_value = "bbq.yaml")]
        config: PathBuf,

        /// Path to test directory
        #[arg(long, default_value = "tests")]
        test_directory: PathBuf,

        /// Default assertion timeout (e.g. 5m, 30s)
        #[arg(long, default_value = "5m")]
        timeout: String,

        /// Assertion poll interval (e.g. 5s)
        #[arg(long, default_value = "5s")]
        poll_interval: String,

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

        /// Disable assertions (demo mode)
        #[arg(long)]
        no_assertions: bool,

        /// Set dimension values (repeatable, e.g. --set use_server_tls=true)
        #[arg(long = "set", value_parser = parse_key_value)]
        sets: Vec<(String, String)>,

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

    /// Render templates for a test case (dry-run, no cluster needed)
    Render {
        /// Test case to render
        #[arg(long)]
        case: String,

        /// Path to bbq.yaml config
        #[arg(long, default_value = "bbq.yaml")]
        config: PathBuf,

        /// Path to test directory
        #[arg(long, default_value = "tests")]
        test_directory: PathBuf,

        /// Set dimension values (repeatable, e.g. --set use_server_tls=true)
        #[arg(long = "set", value_parser = parse_key_value)]
        sets: Vec<(String, String)>,
    },
}

#[derive(Subcommand)]
enum ListCommands {
    /// List test cases
    Cases {
        #[arg(long, default_value = "tests")]
        test_directory: PathBuf,

        /// Path to bbq.yaml config
        #[arg(long, default_value = "bbq.yaml")]
        config: PathBuf,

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
}

#[derive(Clone, ValueEnum)]
enum CleanupArg {
    Always,
    OnSuccess,
    Never,
}

impl From<CleanupArg> for CleanupMode {
    fn from(arg: CleanupArg) -> Self {
        match arg {
            CleanupArg::Always => CleanupMode::Always,
            CleanupArg::OnSuccess => CleanupMode::OnSuccess,
            CleanupArg::Never => CleanupMode::Never,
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
            ColorArg::Auto => ColorChoice::Auto,
            ColorArg::Always => ColorChoice::Always,
            ColorArg::Never => ColorChoice::Never,
        }
    }
}

fn format_dimensions(dims: &HashMap<String, serde_yaml::Value>) -> String {
    let mut pairs: Vec<_> = dims.iter().collect();
    pairs.sort_by_key(|(k, _): &(&String, _)| (*k).clone());
    pairs
        .iter()
        .map(|(k, v)| {
            let val = match v {
                serde_yaml::Value::Bool(b) => b.to_string(),
                serde_yaml::Value::String(s) => s.clone(),
                other => format!("{other:?}"),
            };
            format!("{k}={val}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Machine-readable results, written to a file rather than stdout so it cannot interleave with
/// the live output of a parallel run.
fn write_json_report(
    path: Option<&std::path::Path>,
    reports: Vec<RunReport>,
    opts: &RunOptions,
) -> anyhow::Result<()> {
    let Some(path) = path else {
        return Ok(());
    };

    let summary = RunSummary::from_reports(reports, !matches!(opts.cleanup, CleanupMode::Always));
    let json = serde_json::to_string_pretty(&summary)?;
    std::fs::write(path, json + "
")
        .map_err(|e| anyhow::anyhow!("failed to write {}: {e}", path.display()))?;
    println!("
  results written to {}", path.display());
    Ok(())
}

/// Tear down whatever this run created, then exit.
///
/// Without this, Ctrl+C kills the process outright and every namespace created so far is left
/// behind — worst of all in a matrix run, and at exactly the moment you are most likely to press
/// it, because something is hanging. A second Ctrl+C exits immediately, since teardown itself can
/// hang on the very namespace you are trying to escape.
async fn handle_interrupt(reactor: Arc<KubeReactor>, opts: RunOptions, style: Style) {
    let _ = tokio::signal::ctrl_c().await;
    bbq_core::interrupt::mark_interrupted();

    let namespaces = bbq_core::interrupt::outstanding_namespaces();
    if namespaces.is_empty() {
        println!("
{}", style.yellow("interrupted"));
        std::process::exit(130);
    }

    println!(
        "
{} tearing down {} namespace(s) — press Ctrl+C again to leave them",
        style.yellow("interrupted,"),
        namespaces.len()
    );

    tokio::spawn(async {
        let _ = tokio::signal::ctrl_c().await;
        println!("leaving namespaces behind");
        std::process::exit(130);
    });

    for namespace in namespaces {
        let deadline = std::time::Instant::now() + opts.cleanup_timeout;
        match bbq_core::teardown::ordered_teardown(
            reactor.as_ref(),
            &namespace,
            &[],
            deadline,
            opts.poll_interval,
        )
        .await
        {
            Ok(()) => println!("  {} {namespace}", style.green("removed")),
            Err(e) => println!("  {} {namespace}: {e:#}", style.red("left behind")),
        }
    }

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
/// `default_preset` is deliberately not consulted: it exists to pin dimensions for local runs, not
/// to turn a plain `bbq run` into N buffered combinations. Only `--all` or an explicit `--preset`
/// asks for the matrix.
fn is_matrix_run(all: bool, explicit_preset: Option<&str>, _default_preset: Option<&str>) -> bool {
    all || explicit_preset.is_some()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Run {
            case,
            cleanup,
            fail_fast,
            config,
            test_directory,
            timeout,
            poll_interval,
            cleanup_timeout,
            color,
            verbose,
            progress,
            report_json,
            no_assertions,
            sets,
            all,
            preset,
            parallel,
        } => {
            let config = Config::from_file(&config)?;

            // Resolve preset: explicit --preset > default_preset (unless --all)
            let effective_preset = if preset.is_some() {
                preset.clone()
            } else if !all {
                config.default_preset.clone()
            } else {
                None
            };

            if let Some(ref name) = effective_preset {
                if preset.is_some() {
                    println!("Using preset: {name}");
                } else {
                    println!("Using default preset: {name}");
                }
            }

            let cli_overrides: HashMap<String, String> = sets.into_iter().collect();
            let preset_default = effective_preset
                .as_ref()
                .and_then(|name| config.presets.get(name))
                .and_then(|p| p.default.clone());
            let (preset_cases, raw_overrides) = if let Some(ref preset_name) = effective_preset {
                let p = config.presets.get(preset_name).ok_or_else(|| {
                    anyhow::anyhow!("preset '{preset_name}' not found in config")
                })?;
                // TODO: revisit whether --case should override preset's cases
                if p.cases.is_some() && case.is_some() {
                    anyhow::bail!(
                        "cannot use --case with a preset that has cases:. \
                         Use --set to override individual dimensions instead."
                    );
                }
                let merged = merge_preset_overrides(p, &cli_overrides);
                (p.cases.clone(), merged)
            } else {
                (None, cli_overrides)
            };

            // Resolve "last" values
            let overrides = resolve_overrides(&config.dimensions, &raw_overrides)?;

            // Discover and filter cases
            let cases = discover_test_cases(&test_directory)?;
            if cases.is_empty() {
                eprintln!("No test cases found in {}", test_directory.display());
                std::process::exit(1);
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
                eprintln!(
                    "Test case '{}' not found",
                    case.as_deref().unwrap_or("?")
                );
                std::process::exit(1);
            }

            let opts = RunOptions {
                assertions_enabled: !no_assertions,
                cleanup: cleanup.into(),
                fail_fast,
                cleanup_timeout: parse_duration_str(&cleanup_timeout)?,
                timeout: parse_duration_str(&timeout)?,
                poll_interval: parse_duration_str(&poll_interval)?,
            };

            let style = Style::new(color.into());
            let reactor = Arc::new(KubeReactor::new().await?);

            tokio::spawn(handle_interrupt(reactor.clone(), opts.clone(), style));

            let is_matrix = is_matrix_run(all, preset.as_deref(), config.default_preset.as_deref());

            if is_matrix {
                let matrix_opts = MatrixOptions { parallel };
                let mut all_passed = true;
                let mut reports = Vec::new();

                for tc in &filtered {
                    let scenario = Scenario::from_file(&tc.scenario_file)?;
                    // The preset's `default:` has to be applied per case: it pins whatever
                    // dimensions *this* case declares, which the preset cannot know up front.
                    let pins = apply_preset_default(
                        &config.dimensions,
                        &scenario.dimensions,
                        &overrides,
                        preset_default.as_deref(),
                    )?;
                    let combinations = expand_matrix_with_pins(
                        &config.dimensions,
                        &scenario.dimensions,
                        &pins,
                    )?;

                    println!("=== {} ===", tc.name);

                    // Print matrix events as they arrive; combinations interleave, each line
                    // carries its [i/n].
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                    let case_name = tc.name.clone();
                    let live_enabled = progress != ProgressArg::Plain;
                    let printer = tokio::spawn(async move {
                        let mut formatter = MatrixFormatter::with_style(style);
                        let mut report = RunReport::new(&case_name, verbose);
                        let mut live = LiveDisplay::new(live_enabled, style);
                        // Pane lines are rendered without colour so the dimming reads evenly.
                        let plain_formatter = EventFormatter::with_style(bbq_core::style::Style::plain());
                        let case_label = case_name.clone();
                        let started = std::time::Instant::now();

                        let mut ticker =
                            tokio::time::interval(std::time::Duration::from_millis(120));
                        ticker.set_missed_tick_behavior(
                            tokio::time::MissedTickBehavior::Skip,
                        );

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
                            use bbq_core::events::{Event, MatrixEvent};
                            match &event {
                                MatrixEvent::Planned { combinations, .. } => {
                                    for (index, dims) in combinations.iter().enumerate() {
                                        report.plan(index, dims.clone());
                                    }
                                    let varying = varying_dimensions(combinations);
                                    live.set_units(
                                        combinations
                                            .iter()
                                            .enumerate()
                                            .map(|(index, dims)| UnitState {
                                                tag: format!("[{}/{}]", index + 1, combinations.len()),
                                                label: short_label(dims, &varying),
                                                status: UnitStatus::Pending,
                                                detail: String::new(),
                                                tail: Vec::new(),
                                                elapsed: std::time::Duration::ZERO,
                                                started: None,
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
                                    // waiting for - which is the most useful thing on screen.
                                    let detail = match event {
                                        Event::TaskStarted { task_id } => Some(task_id.clone()),
                                        Event::AssertionPolling { task_id, kind, name } => {
                                            Some(format!("{task_id}: waiting for {kind}/{name}"))
                                        }
                                        Event::AssertStarted { task_id, .. } => {
                                            Some(format!("{task_id}: assert"))
                                        }
                                        Event::CleanupStarted => Some("cleaning up".to_string()),
                                        _ => None,
                                    };
                                    if let Some(detail) = detail {
                                        live.update(*index, |u| u.detail = detail);
                                    }
                                    live.update(*index, |u| u.elapsed = started.elapsed());
                                }
                                MatrixEvent::CombinationFinished { index, passed, elapsed } => {
                                    report.finish(*index, *passed, *elapsed);
                                    let status = if *passed { UnitStatus::Passed } else { UnitStatus::Failed };
                                    let elapsed = *elapsed;
                                    live.update(*index, |u| {
                                        u.status = status;
                                        u.elapsed = elapsed;
                                    });
                                }
                                _ => {}
                            }
                            // With the live view up, a routine event belongs in its unit's pane,
                            // not scrolling past. Only failures interrupt.
                            if let MatrixEvent::Scenario { index, event: inner } = &event {
                                if live.is_enabled() && !bbq_core::live::is_notable(inner) {
                                    let line = plain_formatter.format(inner);
                                    live.update(*index, |u| u.push_tail(&line));
                                }
                            };

                            let worth_printing = !live.is_enabled()
                                || match &event {
                                    MatrixEvent::Scenario { event, .. } => {
                                        bbq_core::live::is_notable(event)
                                    }
                                    MatrixEvent::CombinationErrored { .. } => true,
                                    _ => false,
                                };

                            let done = live
                                .units()
                                .iter()
                                .filter(|u| {
                                    matches!(u.status, UnitStatus::Passed | UnitStatus::Failed)
                                })
                                .count();
                            let failed = live
                                .units()
                                .iter()
                                .filter(|u| u.status == UnitStatus::Failed)
                                .count();
                            live.set_summary(format!(
                                "{case_label}  {done}/{} done{}  {}",
                                live.units().len(),
                                if failed > 0 { format!(", {failed} failed") } else { String::new() },
                                bbq_core::live::format_duration(started.elapsed()),
                            ));

                            if worth_printing {
                                live.log(&formatter.format(&event));
                            } else {
                                live.refresh();
                            }
                        }

                        for line in live.finish() {
                            println!("{line}");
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
                        reactor.clone(),
                        tx,
                    )
                    .await?;

                    let (formatter, report) = printer.await?;
                    let keeps_failed_namespace =
                        !matches!(opts.cleanup, CleanupMode::Always);
                    print!("{}", report.render(&style, keeps_failed_namespace));
                    reports.push(report);
                    print!("{}", formatter.failure_summary());
                    println!(
                        "\n  {} passed, {} failed, {} skipped of {} combinations\n",
                        result.passed, result.failed, result.skipped, result.total
                    );

                    if result.failed > 0 {
                        all_passed = false;
                    }
                }

                write_json_report(report_json.as_deref(), reports, &opts)?;

                if !all_passed {
                    std::process::exit(1);
                }
            } else {
                // Single-combination run (existing behavior)
                let runner = Runner::new(reactor);
                let mut all_passed = true;
                let mut reports = Vec::new();

                for tc in &filtered {
                    let scenario = Scenario::from_file(&tc.scenario_file)?;
                    let pins = apply_preset_default(
                        &config.dimensions,
                        &scenario.dimensions,
                        &overrides,
                        preset_default.as_deref(),
                    )?;
                    let dims =
                        resolve_dimensions(&config.dimensions, &scenario.dimensions, &pins)?;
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
                    let printer = tokio::spawn(async move {
                        let mut report = RunReport::new(&case_name, verbose);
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
                                    tail: Vec::new(),
                                    elapsed: std::time::Duration::ZERO,
                                    started: None,
                                })
                                .collect(),
                        );

                        let index_of = |task_id: &str| task_ids.iter().position(|t| t == task_id);
                        let plain_formatter = EventFormatter::with_style(bbq_core::style::Style::plain());
                        let case_label = case_name.clone();
                        let run_started = std::time::Instant::now();
                        let mut task_started = std::time::Instant::now();
                        let mut current_task: Option<usize> = None;

                        let mut ticker =
                            tokio::time::interval(std::time::Duration::from_millis(120));
                        ticker.set_missed_tick_behavior(
                            tokio::time::MissedTickBehavior::Skip,
                        );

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
                            use bbq_core::events::Event;
                            report.observe(0, &event);

                            match &event {
                                Event::TaskStarted { task_id } => {
                                    task_started = std::time::Instant::now();
                                    if let Some(i) = index_of(task_id) {
                                        current_task = Some(i);
                                        live.update(i, |u| {
                                            u.status = UnitStatus::Running;
                                            u.started = Some(std::time::Instant::now());
                                        });
                                    }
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
                                        let reason = reason.clone();
                                        live.update(i, |u| {
                                            u.status = UnitStatus::Skipped;
                                            u.detail = reason;
                                        });
                                    }
                                }
                                Event::AssertionPolling { task_id, kind, name } => {
                                    if let Some(i) = index_of(task_id) {
                                        let detail = format!("waiting for {kind}/{name}");
                                        let elapsed = task_started.elapsed();
                                        live.update(i, |u| {
                                            u.detail = detail;
                                            u.elapsed = elapsed;
                                        });
                                    }
                                }
                                Event::RunCompleted { task_id, stdout, stderr, .. }
                                | Event::RunFailed { task_id, stdout, stderr, .. } => {
                                    if let Some(i) = index_of(task_id) {
                                        let (stdout, stderr) = (stdout.clone(), stderr.clone());
                                        live.update(i, |u| {
                                            u.push_tail(&sanitize(&stdout));
                                            u.push_tail(&sanitize(&stderr));
                                        });
                                    }
                                }
                                _ => {}
                            }

                            if let (true, Some(i)) = (
                                live.is_enabled() && !bbq_core::live::is_notable(&event),
                                current_task,
                            ) {
                                let line = plain_formatter.format(&event);
                                live.update(i, |u| u.push_tail(&line));
                            }

                            let done = live
                                .units()
                                .iter()
                                .filter(|u| {
                                    matches!(
                                        u.status,
                                        UnitStatus::Passed | UnitStatus::Failed | UnitStatus::Skipped
                                    )
                                })
                                .count();
                            live.set_summary(format!(
                                "{case_label}  {done}/{} tasks  {}",
                                live.units().len(),
                                bbq_core::live::format_duration(run_started.elapsed()),
                            ));

                            if !live.is_enabled() || bbq_core::live::is_notable(&event) {
                                live.log(&formatter.format(&event));
                            } else {
                                live.refresh();
                            }
                        }

                        for line in live.finish() {
                            println!("{line}");
                        }
                        report
                    });

                    let result = runner
                        .run_scenario(
                            &tc.name, &scenario, &config, &tc.dir, &opts, &dims, tx,
                        )
                        .await?;

                    let mut report = printer.await?;
                    report.finish(0, result.passed, result.elapsed);
                    print!(
                        "{}",
                        report.render(&style, !matches!(opts.cleanup, CleanupMode::Always))
                    );
                    reports.push(report);

                    if !result.passed {
                        all_passed = false;
                    }

                    println!(
                        "\n  {} passed, {} failed, {} skipped ({:.1}s)\n",
                        result.tasks_passed,
                        result.tasks_failed,
                        result.tasks_skipped,
                        result.elapsed.as_secs_f64()
                    );
                }

                write_json_report(report_json.as_deref(), reports, &opts)?;

                if !all_passed {
                    std::process::exit(1);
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
                    eprintln!("No test cases found in {}", test_directory.display());
                    std::process::exit(1);
                }

                let filtered: Vec<_> = if let Some(ref name) = case {
                    cases.into_iter().filter(|c| c.name == *name).collect()
                } else {
                    cases
                };

                if filtered.is_empty() {
                    eprintln!(
                        "Test case '{}' not found",
                        case.as_deref().unwrap_or("?")
                    );
                    std::process::exit(1);
                }

                if expanded {
                    let config = Config::from_file(&config)?;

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

                    // Filter cases by preset if applicable
                    let cases_to_show: Vec<_> = if let Some(ref pc) = preset_cases {
                        filtered.into_iter().filter(|c| pc.contains(&c.name)).collect()
                    } else {
                        filtered
                    };

                    for tc in &cases_to_show {
                        let scenario = Scenario::from_file(&tc.scenario_file)?;
                        let pins = apply_preset_default(
                            &config.dimensions,
                            &scenario.dimensions,
                            &preset_pins,
                            preset_default.as_deref(),
                        )?;
                        let combos = expand_matrix_with_pins(
                            &config.dimensions,
                            &scenario.dimensions,
                            &pins,
                        )?;
                        let defaults = resolve_dimensions(
                            &config.dimensions,
                            &scenario.dimensions,
                            &HashMap::new(),
                        )?;
                        for combo in &combos {
                            let dim_str = format_dimensions(combo);
                            if *combo == defaults {
                                println!("  {} [{}]  (default)", tc.name, dim_str);
                            } else {
                                println!("  {} [{}]", tc.name, dim_str);
                            }
                        }
                    }
                } else {
                    for tc in &filtered {
                        println!("{}", tc.name);
                    }
                }
            }
        },

        Commands::Render {
            case,
            config,
            test_directory,
            sets,
        } => {
            let config = Config::from_file(&config)?;
            let cases = discover_test_cases(&test_directory)?;
            let tc = cases
                .iter()
                .find(|c| c.name == case)
                .ok_or_else(|| anyhow::anyhow!("test case '{case}' not found"))?;

            let scenario = Scenario::from_file(&tc.scenario_file)?;
            let overrides: HashMap<String, String> = sets.into_iter().collect();
            let dims = resolve_dimensions(&config.dimensions, &scenario.dimensions, &overrides)?;
            let renderer = TemplateRenderer::new("bbq-preview-ns", &config.consts, &dims)?;

            println!("# Scenario: {}", tc.name);
            println!("# Tasks: {}", scenario.tasks.len());
            println!();

            for task in &scenario.tasks {
                println!("# Task: {}", task.id);
                for step in &task.steps {
                    match step {
                        bbq_core::config::Step::Manifests(step) => {
                            let file_path = tc.dir.join(&step.path);
                            match std::fs::read_to_string(&file_path) {
                                Ok(content) => {
                                    let rendered = renderer.render_string(&content)?;
                                    println!("# manifests: {}", step.path);
                                    println!("{rendered}");
                                }
                                Err(e) => {
                                    eprintln!(
                                        "# Warning: could not read {}: {e}",
                                        file_path.display()
                                    );
                                }
                            }
                        }
                        bbq_core::config::Step::Run(step) => {
                            let rendered = renderer.render_string(&step.command)?;
                            println!("# run:");
                            println!("{rendered}");
                        }
                        bbq_core::config::Step::Assert(step) => {
                            let rendered = renderer.render_string(&step.command)?;
                            println!("# assert:");
                            println!("{rendered}");
                        }
                    }
                }
                println!();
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
        // A plain local `bbq run` should be one run with readable streaming output, even though
        // bbq.yaml sets default_preset — not N buffered combinations.
        assert!(!is_matrix_run(false, None, Some("dev")));
    }

    #[test]
    fn an_explicit_preset_is_a_matrix_run() {
        assert!(is_matrix_run(false, Some("nightly"), Some("dev")));
    }

    #[test]
    fn all_is_a_matrix_run() {
        assert!(is_matrix_run(true, None, None));
    }

    #[test]
    fn no_preset_and_no_all_is_not_a_matrix_run() {
        assert!(!is_matrix_run(false, None, None));
    }
}
