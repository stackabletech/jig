//! What turns a case's events into the log, the live block, the spans and the failure report.
//!
//! A matrix run and a single run each have a printer, because their live rows mean different
//! things: a combination with its tasks below it, or a task with its steps below it. Both are fed
//! by [`next_event`] and end in [`finish`], so the ticking and the record left in scrollback are
//! written once.

use std::{sync::Arc, time::Instant};

use jig_core::{
    events::{Event, MatrixEvent},
    live::{LiveDisplay, Phase, UnitState, UnitStatus, short_label, varying_dimensions},
    outln,
    output::{EventFormatter, MatrixFormatter},
    pause::{PauseGate, Resume},
    report::RunReport,
    style::Style,
    telemetry::Telemetry,
};
use tokio::{sync::mpsc::UnboundedReceiver, time::Interval};

/// Repaints the live block every 120 ms. Nothing is emitted while a task waits on a resource, so
/// without a tick the elapsed time would sit frozen for 20 seconds.
fn repaint_ticker() -> Interval {
    let mut ticker = tokio::time::interval(std::time::Duration::from_millis(120));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker
}

/// The next event, repainting the live block on every tick until one arrives. `None` once the run
/// has closed the channel.
async fn next_event<E>(
    rx: &mut UnboundedReceiver<E>,
    ticker: &mut Interval,
    live: &mut LiveDisplay,
) -> Option<E> {
    loop {
        tokio::select! {
            received = rx.recv() => return received,
            _ = ticker.tick() => {
                live.tick();
                live.refresh();
            }
        }
    }
}

/// The gate a `--pause-on-failure` pause waits at, and the line saying what the keys do.
pub(crate) struct Pause {
    pub(crate) gate: Arc<PauseGate>,
    pub(crate) prompt: String,
}

/// Asks at a pause, with the live block off the screen, and answers the gate.
async fn ask(pause: &Pause, live: &mut LiveDisplay, style: Style) {
    live.suspend();
    outln!("{} {}", style.yellow("paused:"), pause.prompt);
    let resume = read_answer(std::io::BufReader::new(std::io::stdin())).await;
    let said = match resume {
        Resume::TearDown => "going on",
        Resume::Keep => "stdin closed: keeping the namespaces and going on",
        Resume::KeepAndStop => "keeping the namespaces and stopping the run",
    };
    outln!("{} {said}", style.yellow("paused:"));
    pause.gate.answer(resume);
    live.resume();
}

/// Enter is [`Resume::TearDown`], the end of the input [`Resume::Keep`], and Ctrl+C, seen as the
/// interrupt flag, [`Resume::KeepAndStop`].
///
/// Read on a thread of its own, not tokio's blocking pool, which the runtime waits for on its way
/// out: after Ctrl+C the read never returns.
pub(crate) async fn read_answer<R: std::io::BufRead + Send + 'static>(mut input: R) -> Resume {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = tx.send(input.read_line(&mut line));
    });
    let interrupted = async {
        while !jig_core::interrupt::is_interrupted() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    tokio::select! {
        read = rx => match read {
            Ok(Ok(read)) if read > 0 => Resume::TearDown,
            _ => Resume::Keep,
        },
        () = interrupted => Resume::KeepAndStop,
    }
}

/// Leaves the live block's record in scrollback and flushes the spans.
fn finish(live: &mut LiveDisplay, telemetry: Option<&Telemetry>) {
    for line in live.finish() {
        outln!("{line}");
    }
    if let Some(telemetry) = telemetry {
        telemetry.shutdown();
    }
}

/// Prints a case run as a matrix: one live row per combination, with its tasks below it, and one
/// log line per event, each carrying its `[i/n]`.
pub(crate) struct MatrixPrinter {
    formatter: MatrixFormatter,
    report: RunReport,
    live: LiveDisplay,
    telemetry: Option<Arc<Telemetry>>,
    /// Every combination runs the same scenario, so one task list serves them all.
    task_ids: Vec<String>,
    pause: Option<Pause>,
    style: Style,
}

impl MatrixPrinter {
    /// `started` is when the case started, which the summary line counts from.
    pub(crate) fn new(
        case: &str,
        report: RunReport,
        telemetry: Option<Arc<Telemetry>>,
        task_ids: Vec<String>,
        live_enabled: bool,
        style: Style,
        started: Instant,
    ) -> Self {
        let mut live = LiveDisplay::new(live_enabled, style);
        live.set_context(case, started);
        Self {
            formatter: MatrixFormatter::with_style(style),
            report,
            live,
            telemetry,
            task_ids,
            pause: None,
            style,
        }
    }

    /// Asks at every `--pause-on-failure` pause.
    pub(crate) fn with_pause(mut self, pause: Option<Pause>) -> Self {
        self.pause = pause;
        self
    }

    /// Prints every event until the run closes the channel, then returns the case's report.
    pub(crate) async fn print(mut self, mut rx: UnboundedReceiver<MatrixEvent>) -> RunReport {
        let mut ticker = repaint_ticker();
        while let Some(event) = next_event(&mut rx, &mut ticker, &mut self.live).await {
            self.handle(&event);
            if let (
                MatrixEvent::Scenario {
                    event: Event::Paused { .. },
                    ..
                },
                Some(pause),
            ) = (&event, &self.pause)
            {
                ask(pause, &mut self.live, self.style).await;
            }
        }
        finish(&mut self.live, self.telemetry.as_deref());
        self.report
    }

    fn handle(&mut self, event: &MatrixEvent) {
        let live = &mut self.live;
        match event {
            MatrixEvent::Planned {
                combinations,
                attempts,
                repeat,
                ..
            } => {
                for (index, dims) in combinations.iter().enumerate() {
                    self.report.plan(index, dims.clone());
                    self.report.set_attempt(index, attempts[index], *repeat);
                    if let Some(telemetry) = &self.telemetry {
                        telemetry.plan(index, dims.clone());
                    }
                }
                let varying = varying_dimensions(combinations);
                live.set_units(
                    combinations
                        .iter()
                        .enumerate()
                        .map(|(index, dims)| UnitState {
                            tag: format!("[{}/{}]", index + 1, combinations.len()),
                            label: jig_core::report::with_attempt(
                                &short_label(dims, &varying),
                                attempts[index],
                                *repeat,
                            ),
                            status: UnitStatus::Pending,
                            detail: String::new(),
                            steps: jig_core::live::task_rows(&self.task_ids),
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
                    u.started = Some(Instant::now());
                });
            }
            MatrixEvent::Scenario { index, event } => {
                self.report.observe(*index, event);
                if let Some(telemetry) = &self.telemetry {
                    telemetry.record(Some(*index), event);
                }
                // Show what it is doing, and for an assertion what it is waiting for, which is the
                // most useful thing on screen. Just the task: a combination row is the only place
                // the task level appears at all, since it has no row of its own. Anything finer
                // belongs to the task rows below.
                let detail = match event {
                    Event::TaskStarted { task_id } => Some(task_id.clone()),
                    Event::StateDumpStarted { .. } => Some("saving state".to_string()),
                    Event::CleanupStarted => Some("cleaning up".to_string()),
                    Event::Paused { .. } => Some("paused".to_string()),
                    _ => None,
                };
                if let Some(detail) = detail {
                    live.update(*index, |u| u.detail = detail);
                }
                live.update(*index, |u| jig_core::live::apply_task_event(u, event));
                if let Event::TaskStarted { task_id } = event {
                    let position = self.task_ids.iter().position(|t| t == task_id);
                    let total = self.task_ids.len();
                    live.update(*index, |u| u.progress = position.map(|p| (p + 1, total)));
                }
            }
            MatrixEvent::CombinationFinished {
                index,
                passed,
                elapsed,
            } => {
                self.report.finish(*index, *passed, *elapsed);
                let status = if *passed {
                    UnitStatus::Passed
                } else {
                    UnitStatus::Failed
                };
                live.update(*index, |u| {
                    u.status = status;
                    u.elapsed = *elapsed;
                });
            }
            MatrixEvent::CombinationErrored { index, error } => {
                self.report.error(*index, error);
                // Failed rather than a status of its own: the row is an outcome and this one did
                // not pass. What kind of not-passing it was is the failure report's job, which
                // prints it as ERRORED with the error underneath.
                live.update(*index, |u| u.status = UnitStatus::Failed);
            }
            MatrixEvent::CombinationSkipped { index, reason } => {
                self.report.skip(*index, reason.clone());
                live.update(*index, |u| {
                    u.status = UnitStatus::Skipped;
                    u.detail.clone_from(reason);
                });
            }
            // The combination's own outcome already set its row, and the reason is printed after
            // the case, before the table.
            MatrixEvent::Stopped { .. } => {}
        }

        // With the live view up, a routine event belongs in its unit's pane, not scrolling past.
        // Only failures interrupt.
        let worth_printing = !live.is_enabled()
            || match event {
                MatrixEvent::Scenario { event, .. } => jig_core::live::is_notable(event),
                MatrixEvent::CombinationErrored { .. } | MatrixEvent::Stopped { .. } => true,
                _ => false,
            };
        // Formatted unconditionally, then printed or not: the formatter learns the combination
        // count from `Planned`, which is never notable.
        let output_line = self.formatter.format(event);
        if matches!(event, MatrixEvent::Scenario { event, .. } if jig_core::live::outlives_interrupt(event))
        {
            live.log_through_interrupt(&output_line);
        } else if worth_printing {
            live.log(&output_line);
        } else {
            live.refresh();
        }
    }
}

/// Prints a case run of one combination: one live row per task, with its steps below it, and one
/// log line per event.
///
/// One combination would be one uninformative row, so the unit is the task, and the whole DAG is
/// on screen, including what has not started yet.
pub(crate) struct SinglePrinter {
    formatter: EventFormatter,
    report: RunReport,
    live: LiveDisplay,
    telemetry: Option<Arc<Telemetry>>,
    task_ids: Vec<String>,
    /// When the most recent task started, which every task row's elapsed time counts from.
    task_started: Instant,
    pause: Option<Pause>,
    style: Style,
}

impl SinglePrinter {
    /// `started` is when the case started, which the summary line counts from.
    pub(crate) fn new(
        case: &str,
        report: RunReport,
        telemetry: Option<Arc<Telemetry>>,
        task_ids: Vec<String>,
        live_enabled: bool,
        style: Style,
        started: Instant,
    ) -> Self {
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
        live.set_context(case, started);
        // Namespace creation happens before the first task, so the run starts here rather than in
        // the DAG.
        live.set_phase(Phase::SettingUp);
        Self {
            formatter: EventFormatter::with_style(style),
            report,
            live,
            telemetry,
            task_ids,
            task_started: Instant::now(),
            pause: None,
            style,
        }
    }

    /// Asks at a `--pause-on-failure` pause.
    pub(crate) fn with_pause(mut self, pause: Option<Pause>) -> Self {
        self.pause = pause;
        self
    }

    /// Prints every event until the run closes the channel, then returns the case's report.
    pub(crate) async fn print(mut self, mut rx: UnboundedReceiver<Event>) -> RunReport {
        let mut ticker = repaint_ticker();
        while let Some(event) = next_event(&mut rx, &mut ticker, &mut self.live).await {
            self.handle(&event);
            if let (Event::Paused { .. }, Some(pause)) = (&event, &self.pause) {
                ask(pause, &mut self.live, self.style).await;
            }
        }
        finish(&mut self.live, self.telemetry.as_deref());
        self.report
    }

    fn row(&self, task_id: &str) -> Option<usize> {
        self.task_ids.iter().position(|t| t == task_id)
    }

    fn handle(&mut self, event: &Event) {
        self.report.observe(0, event);
        if let Some(telemetry) = &self.telemetry {
            telemetry.record(None, event);
        }

        if let Some(task_id) = event.task_id()
            && let Some(i) = self.row(task_id)
        {
            let elapsed = self.task_started.elapsed();
            self.live.update(i, |u| {
                u.elapsed = elapsed;
                jig_core::live::apply_step_event(u, event);
            });
        }

        // Only task-level status is set here. A step's own row and detail come from
        // `apply_step_event` above.
        match event {
            Event::ScenarioStarted { namespace, .. } => self.live.set_namespace(namespace),
            Event::TaskStarted { task_id } => {
                self.task_started = Instant::now();
                self.live.set_phase(Phase::Running);
                if let Some(i) = self.row(task_id) {
                    self.live.update(i, |u| {
                        u.status = UnitStatus::Running;
                        u.started = Some(Instant::now());
                    });
                }
            }
            // Teardown runs after every task row has finished, so without a phase the summary
            // line sits at "7/7 done" and reads as a hang.
            Event::StateDumpStarted { .. } => self.live.set_phase(Phase::SavingState),
            Event::CleanupStarted => self.live.set_phase(Phase::CleaningUp),
            Event::ScenarioCompleted {
                passed: false,
                cancelled: false,
                ..
            } => self.live.set_scenario_failed(),
            Event::TaskCompleted { task_id } => self.finish_row(task_id, UnitStatus::Passed, None),
            Event::TaskFailed { task_id, .. } => self.finish_row(task_id, UnitStatus::Failed, None),
            // A skipped task never started, so its row keeps no elapsed time.
            Event::TaskSkipped { task_id, reason } => {
                if let Some(i) = self.row(task_id) {
                    let detail = format!("skipped: {reason}");
                    self.live.update(i, |u| {
                        u.status = UnitStatus::Skipped;
                        u.detail = detail;
                    });
                }
            }
            Event::TaskCancelled { task_id, .. } => {
                self.finish_row(task_id, UnitStatus::Skipped, Some("cancelled"));
            }
            _ => {}
        }

        if jig_core::live::outlives_interrupt(event) {
            self.live
                .log_through_interrupt(&self.formatter.format(event));
        } else if !self.live.is_enabled() || jig_core::live::is_notable(event) {
            self.live.log(&self.formatter.format(event));
        } else {
            self.live.refresh();
        }
    }

    fn finish_row(&mut self, task_id: &str, status: UnitStatus, detail: Option<&str>) {
        let Some(i) = self.row(task_id) else {
            return;
        };
        let elapsed = self.task_started.elapsed();
        self.live.update(i, |u| {
            u.status = status;
            u.elapsed = elapsed;
            if let Some(detail) = detail {
                u.detail = detail.to_string();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jig_core::style::ColorChoice;

    use super::*;

    #[tokio::test]
    async fn enter_tears_down_and_the_end_of_the_input_keeps() {
        assert_eq!(
            read_answer(std::io::Cursor::new(b"\n".to_vec())).await,
            Resume::TearDown
        );
        assert_eq!(
            read_answer(std::io::Cursor::new(b"anything\n".to_vec())).await,
            Resume::TearDown
        );
        assert_eq!(
            read_answer(std::io::Cursor::new(Vec::new())).await,
            Resume::Keep
        );
    }

    /// With `--parallel`, a combination that starts late must count from its own start. Setting
    /// its row from the case's start on every scenario event showed the case's elapsed time on a
    /// row that had just started, and kept it on an errored row's final line.
    #[test]
    fn a_combination_row_counts_from_its_own_start_not_the_case_s() {
        let case_started = Instant::now()
            .checked_sub(Duration::from_mins(1))
            .expect("the clock is more than a minute past its epoch");
        let mut printer = MatrixPrinter::new(
            "case",
            RunReport::new("case", std::path::Path::new("tests"), false),
            None,
            vec!["install".to_string()],
            false,
            Style::new(ColorChoice::Never),
            case_started,
        );
        let combination = |value: &str| vec![("version".to_string(), value.to_string())];
        printer.handle(&MatrixEvent::Planned {
            total: 2,
            combinations: vec![combination("a"), combination("b")],
            attempts: vec![1, 1],
            repeat: 1,
            parallel: 1,
        });
        printer.handle(&MatrixEvent::CombinationStarted { index: 1 });
        printer.handle(&MatrixEvent::Scenario {
            index: 1,
            event: Event::TaskStarted {
                task_id: "install".to_string(),
            },
        });

        let elapsed = printer.live.units()[1].elapsed;
        assert!(
            elapsed < Duration::from_secs(1),
            "a combination started just now shows {elapsed:?}"
        );
    }
}
