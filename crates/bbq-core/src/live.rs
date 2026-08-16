//! A live status block pinned below the scrolling log.
//!
//! The plain renderer answers "what happened, in order" and is what CI wants. This answers "what
//! is happening right now", which a scrolling log cannot: with four combinations interleaving,
//! the state of combination 3 is somewhere above, mixed with everyone else's lines.
//!
//! Deliberately *not* an alternate-screen TUI. The log scrolls normally and stays in scrollback;
//! only a small block at the bottom is redrawn in place. When the run ends the block is erased,
//! so what remains is exactly what the plain renderer would have produced.
//!
//! Two rules keep the redraw from corrupting the terminal:
//!
//! * every line is truncated to the terminal width — a wrapped line occupies two rows, which
//!   makes the cursor-up count wrong and leaves debris on screen,
//! * nothing is drawn at all unless stdout is a terminal.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use crate::style::Style;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitStatus {
    Pending,
    Running,
    Passed,
    Failed,
    Skipped,
}

impl UnitStatus {
    fn glyph(self) -> char {
        match self {
            UnitStatus::Pending => '·',
            UnitStatus::Running => '▶',
            UnitStatus::Passed => '✔',
            UnitStatus::Failed => '✖',
            UnitStatus::Skipped => '○',
        }
    }

    fn is_finished(self) -> bool {
        matches!(
            self,
            UnitStatus::Passed | UnitStatus::Failed | UnitStatus::Skipped
        )
    }
}

/// One row of the block: a combination in a matrix run, or a task in a single run.
#[derive(Debug, Clone)]
pub struct UnitState {
    pub tag: String,
    pub label: String,
    pub status: UnitStatus,
    /// What it is doing right now. Ignored once finished.
    pub detail: String,
    /// This unit's steps, in declaration order, shown while it runs.
    ///
    /// The same shape as the unit rows one level down, and for the same reason: a step is known
    /// before it runs, so it can be *listed* rather than waiting for an event to announce it. The
    /// log tail it replaces could only ever show what had already happened, which left a task
    /// running a twenty-second chart install under an empty pane.
    pub steps: Vec<StepState>,
    pub elapsed: Duration,
    /// Set when the unit starts running. The display ticks off this, so elapsed advances while
    /// a unit sits waiting for a resource and no events arrive.
    pub started: Option<std::time::Instant>,
    /// Position in the run, e.g. task 3 of 5. Answers "how far along is this", which elapsed
    /// time alone does not.
    pub progress: Option<(usize, usize)>,
}

/// One step of a running unit.
#[derive(Debug, Clone, PartialEq)]
pub struct StepState {
    pub label: String,
    pub status: UnitStatus,
    /// What the step is doing right now — the assertion it is polling, say.
    pub detail: String,
    /// Assertions matched so far, and how many there are. Only a `manifests:` step has these.
    pub done: usize,
    pub total: Option<usize>,
    pub elapsed: Duration,
    pub started: Option<std::time::Instant>,
}

impl StepState {
    pub fn new(label: String) -> Self {
        Self {
            label,
            status: UnitStatus::Pending,
            detail: String::new(),
            done: 0,
            total: None,
            elapsed: Duration::ZERO,
            started: None,
        }
    }

    /// `manifests trino-assert.yaml  3/17  waiting for Service/trino-coordinator`
    pub fn render(&self) -> String {
        let mut parts = vec![self.label.clone()];
        if let Some(total) = self.total {
            parts.push(format!("{}/{total}", self.done));
        }
        if self.status == UnitStatus::Running && !self.detail.is_empty() {
            parts.push(self.detail.clone());
        }
        if self.status.is_finished() && self.elapsed > Duration::ZERO {
            parts.push(format_duration(self.elapsed));
        }
        parts.join("  ")
    }
}

impl UnitState {
    /// Ceiling per unit, so one running unit cannot claim a whole tall terminal.
    pub const MAX_PANE_ROWS: usize = 8;

}

/// Whole seconds, and minutes once it gets long. Sub-second precision ticking at 8Hz is motion
/// pretending to be information.
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs == 0 {
        // A step that took 0.6s rendered as `0s`, which reads as unmeasured rather than fast — and
        // steps are where sub-second durations actually happen: applying a file, installing a chart
        // whose release already exists.
        format!("{:.1}s", d.as_secs_f64())
    } else if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

/// Which slice of `len` items to show in `budget` rows, keeping `focus` visible.
///
/// Returns the range plus whether anything was cut above or below, because a window that hides
/// things silently is worse than a short list: the reader cannot tell a five-task case from the
/// first five tasks of a twelve-task one. The caller spends a row on `…` for each side it cuts,
/// which is why they are counted in the budget rather than added to it.
pub fn window(len: usize, budget: usize, focus: usize) -> (std::ops::Range<usize>, bool, bool) {
    if budget == 0 {
        // No room for anything, markers included. Claiming an elision would spend a row admitting
        // it, which is the row we do not have.
        return (0..0, false, false);
    }
    if len <= budget {
        return (0..len, false, false);
    }

    // How many markers are needed depends on where the window lands, and where it lands depends on
    // how many rows the markers leave. Rather than solve that, try the widest window first and step
    // down until one fits with the markers it turns out to need.
    //
    // The window is always placed around `focus`, and placing it first is the point: an earlier
    // version subtracted marker rows *after* choosing the position, which slid the window off the
    // running step. It then showed two finished steps and hid the one thing happening.
    for items in (1..=budget.min(len)).rev() {
        let begin = focus.saturating_sub(items / 2).min(len - items);
        let finish = begin + items;
        let markers = usize::from(begin > 0) + usize::from(finish < len);
        if items + markers <= budget {
            return (begin..finish, begin > 0, finish < len);
        }
    }

    // Nothing fits alongside its markers — one or two rows. The items win: a marker that displaces
    // the thing it is describing is worse than no marker, and the row count is still honest.
    let items = budget.min(len);
    let begin = focus.saturating_sub(items / 2).min(len - items);
    (begin..begin + items, false, false)
}

/// How many rows each running unit gets for its log pane.
///
/// The whole block must fit the terminal: if it does not, the cursor-up erase walks off the top
/// and the redraw corrupts the screen. So the budget is divided rather than assumed — finished
/// units keep only their status line and hand their rows back to whoever is still running.
pub fn pane_rows(units: &[UnitState], height: usize, reserved: usize) -> usize {
    let running = units
        .iter()
        .filter(|u| u.status == UnitStatus::Running)
        .count();
    if running == 0 {
        return 0;
    }

    // Detail is allocated *before* the rows, not out of what they leave behind.
    //
    // Subtracting `units.len()` first meant every pending unit reserved a full line of intent while
    // the one thing actually happening got whatever was left — which on a ten-task case in a short
    // terminal was nothing at all. A pending row says a task exists; the running unit's steps say
    // what the run is doing. Backwards.
    //
    // A third of the block, split between whatever is running, capped so one long task cannot take
    // the screen. The rows window into the rest and admit what they cut.
    let available = height.saturating_sub(reserved);
    let per_unit = (available / 3 / running).min(UnitState::MAX_PANE_ROWS);
    if per_unit == 0 && available >= 4 {
        1
    } else {
        per_unit
    }
}

/// Render the block. Pure, so the layout rules can be tested without a terminal.
///
/// `height` is the total number of rows the block may occupy, including `summary`.
pub fn compose_block(
    units: &[UnitState],
    summary: Option<&str>,
    width: usize,
    height: usize,
    style: &Style,
) -> Vec<String> {
    let mut lines = Vec::new();
    let reserved = usize::from(summary.is_some());
    let pane = pane_rows(units, height, reserved);

    if let Some(summary) = summary {
        lines.push(style.bold(&truncate(summary, width)));
    }

    // The rows themselves are windowed, not just the subtrees. Every unit used to be emitted
    // regardless of height and the overrun trimmed at the end, so a matrix taller than the terminal
    // silently lost its last combinations — including, on a long run, the one you were watching.
    let focus = units
        .iter()
        .position(|unit| unit.status == UnitStatus::Running)
        .unwrap_or(0);
    // What the panes did not take. Computed against every running unit rather than the ones that
    // survive the window, so the estimate can only be generous — it never overruns the erase.
    let claimed = pane
        * units
            .iter()
            .filter(|u| u.status == UnitStatus::Running && !u.steps.is_empty())
            .count();
    let rows_for_units = height.saturating_sub(reserved).saturating_sub(claimed);
    let (shown, cut_above, cut_below) = window(units.len(), rows_for_units, focus);
    if cut_above {
        lines.push(style.dim(&format!("  … {} more above", shown.start)));
    }

    for unit in &units[shown.clone()] {
        // A skipped unit never ran, so its 0s is not a measurement — and it would sit where the
        // reader is looking for the reason.
        let timing = if matches!(unit.status, UnitStatus::Pending | UnitStatus::Skipped) {
            String::new()
        } else {
            format_duration(unit.elapsed)
        };

        // A finished unit stops reporting what it was doing; that detail is stale and the row is
        // now just an outcome. A skipped one is the exception: it never did anything, so its detail
        // *is* the outcome, and without it the row cannot say why it was skipped.
        let detail = if unit.status.is_finished() && unit.status != UnitStatus::Skipped {
            ""
        } else {
            unit.detail.as_str()
        };

        // Joined rather than formatted, so an empty tag or label does not leave a double space:
        // a matrix run has both, a single run only names the task.
        let progress = match unit.progress {
            Some((at, total)) if !unit.status.is_finished() => format!("{at}/{total}"),
            _ => String::new(),
        };

        let parts = [
            unit.status.glyph().to_string(),
            unit.tag.clone(),
            unit.label.clone(),
            progress,
            detail.to_string(),
            timing,
        ];
        let plain = parts
            .iter()
            .filter(|part| !part.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        let truncated = truncate(&plain, width);

        lines.push(match unit.status {
            UnitStatus::Passed => style.green(&truncated),
            UnitStatus::Failed => style.red(&truncated),
            UnitStatus::Pending | UnitStatus::Skipped => style.dim(&truncated),
            UnitStatus::Running => truncated,
        });

        // Only a running unit expands: a finished one is just an outcome, and its rows are more
        // use to whatever is still going.
        //
        // The steps are shown in declaration order with the same glyphs as the rows above, so the
        // vocabulary is learned once. When there are more steps than rows the window slides to keep
        // the running one visible — a task with twelve steps still shows the one you are waiting on.
        if unit.status == UnitStatus::Running && pane > 0 && !unit.steps.is_empty() {
            let running = unit
                .steps
                .iter()
                .position(|step| step.status == UnitStatus::Running)
                .unwrap_or(0);
            let (visible, above, below) = window(unit.steps.len(), pane, running);
            if above {
                lines.push(style.dim(&format!("    … {} more", visible.start)));
            }
            for step in &unit.steps[visible.clone()] {
                let indented = format!(
                    "    {} {}",
                    step.status.glyph(),
                    truncate(&step.render(), width.saturating_sub(6))
                );
                lines.push(match step.status {
                    UnitStatus::Passed => style.green(&indented),
                    UnitStatus::Failed => style.red(&indented),
                    UnitStatus::Running => indented,
                    UnitStatus::Pending | UnitStatus::Skipped => style.dim(&indented),
                });
            }
            if below {
                lines.push(style.dim(&format!(
                    "    … {} more",
                    unit.steps.len() - visible.end
                )));
            }
        }
    }

    if cut_below {
        lines.push(style.dim(&format!("  … {} more below", units.len() - shown.end)));
    }

    // Never exceed the budget, whatever the arithmetic above did. Overrunning is what breaks the
    // cursor-up erase and leaves debris on screen.
    lines.truncate(height);

    lines
}

/// What the block leaves behind in scrollback once the run ends. Pure, for the same reason
/// `compose_block` is: this is the only permanent record a *passing* run produces.
///
/// Status lines only — the panes were live context, not a record. A skipped unit keeps its detail,
/// because "why" is the whole content of that row and there is no failure report to carry it.
pub fn compose_record(
    units: &[UnitState],
    summary: Option<&str>,
    width: usize,
    style: &Style,
) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(summary) = summary {
        lines.push(style.bold(&truncate(summary, width)));
    }

    for unit in units {
        let (detail, timing) = if unit.status == UnitStatus::Skipped {
            (unit.detail.clone(), String::new())
        } else {
            (String::new(), format_duration(unit.elapsed))
        };
        let parts = [
            unit.status.glyph().to_string(),
            unit.tag.clone(),
            unit.label.clone(),
            detail,
            timing,
        ];
        let plain = parts
            .iter()
            .filter(|p| !p.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        let truncated = truncate(&plain, width);
        lines.push(match unit.status {
            UnitStatus::Passed => style.green(&truncated),
            UnitStatus::Failed => style.red(&truncated),
            _ => style.dim(&truncated),
        });
    }
    lines
}

fn truncate(line: &str, width: usize) -> String {
    if line.chars().count() <= width {
        return line.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out: String = line.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Which dimensions actually differ between combinations.
///
/// Pinning  and  leaves them identical on every row, so repeating
/// them in each row is noise that pushes the part you are comparing off the right-hand side. The
/// legend at the top still lists everything.
pub fn varying_dimensions(combinations: &[Vec<(String, String)>]) -> Vec<String> {
    let Some(first) = combinations.first() else {
        return Vec::new();
    };

    first
        .iter()
        .filter(|(key, value)| {
            combinations.iter().any(|dims| {
                dims.iter()
                    .any(|(k, v)| k == key && v != value)
            })
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// Label a combination using only the dimensions that vary. Falls back to all of them when a
/// single combination means nothing varies.
pub fn short_label(dims: &[(String, String)], varying: &[String]) -> String {
    let chosen: Vec<String> = dims
        .iter()
        .filter(|(k, _)| varying.is_empty() || varying.contains(k))
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    chosen.join(" ")
}

/// A short line for a unit's pane: what it is doing, without bbq's timestamps or task prefix.
///
/// The pane sits under a row that already names the task, so repeating either is noise in the
/// few rows available. Returns None for events that say nothing about activity.
pub fn pane_line(event: &crate::events::Event) -> Option<String> {
    use crate::events::Event;
    match event {
        Event::ManifestApplying { path, .. } => Some(format!("apply {path}")),
        // A hold produces no other output for its whole window, which is the shape T84 was about:
        // silence reads as a hang.
        Event::Holding { what, window, .. } => Some(format!("holding {what} for {window:.0?}")),
        Event::Held { what, window, .. } => Some(format!("held {what} for {window:.0?}")),
        // The one thing with no start line, because it is not a step: a `manifests:` step polls
        // many assertions, so start-and-completion pairs would double the busiest part of the pane
        // to say what the completion line says with an outcome attached. The row header shows
        // whichever is in flight. Everything *step*-level above announces itself when it starts —
        // a step that runs for twenty seconds and prints nothing until it finishes is the bug this
        // distinction exists to avoid.
        Event::AssertionPolling { .. } => None,
        Event::HelmInstalling { release, chart, .. } => {
            Some(format!("helm install {release} ({chart})"))
        }
        Event::HelmInstalled { release, elapsed, .. } => Some(format!(
            "helm {release} ok ({})",
            format_duration(*elapsed)
        )),
        Event::AssertionMatched { kind, name, elapsed, .. } => Some(format!(
            "assert {kind}/{name} ok ({})",
            format_duration(*elapsed)
        )),
        Event::RunStarted { command, .. } => Some(format!(
            "$ {}",
            command.lines().next().unwrap_or(command)
        )),
        Event::AssertStarted { command, .. } => Some(format!(
            "assert $ {}",
            command.lines().next().unwrap_or(command)
        )),
        Event::AssertPassed { command, elapsed, .. } => Some(format!(
            "assert $ {} ok ({})",
            command.lines().next().unwrap_or(command),
            format_duration(*elapsed)
        )),
        // A bound value reaches the pane for the same reason it reaches the plain output: a run
        // that behaves differently for a value it never mentioned is a bad debugging story, and
        // resolving one polls the cluster, so the task is otherwise silent while it happens.
        Event::VarBound { name, value, .. } => Some(format!("{name} = {value}")),
        Event::RunCompleted { stdout, stderr, .. } | Event::RunFailed { stdout, stderr, .. } => {
            let mut lines: Vec<String> = Vec::new();
            for stream in [stdout, stderr] {
                for line in stream.lines().filter(|l| !l.trim().is_empty()) {
                    lines.push(line.to_string());
                }
            }
            (!lines.is_empty()).then(|| lines.join("
"))
        }
        Event::CleanupStarted => Some("cleaning up".to_string()),

        // Listed rather than caught by a `_`, so adding an event to `events.rs` does not compile
        // until someone decides whether the live view should show it. `helm:` shipped invisible
        // because a catch-all here silently swallowed both of its events.
        //
        // These say nothing about *activity* within a unit: they are the unit's own lifecycle,
        // which the row already shows, or they belong to the failure report rather than a
        // four-line pane.
        // The step list is where these land; see `apply_step_event`.
        Event::StepStarted { .. }
        | Event::StepItems { .. }
        | Event::StepFinished { .. }
        | Event::ScenarioStarted { .. }
        | Event::ScenarioCompleted { .. }
        | Event::TaskStarted { .. }
        | Event::TaskCompleted { .. }
        | Event::TaskFailed { .. }
        | Event::TaskConditionMet { .. }
        | Event::TaskSkipped { .. }
        | Event::ManifestApplied { .. }
        | Event::AssertionFailed { .. }
        | Event::AssertFailed { .. }
        | Event::CleanupCompleted { .. }
        | Event::CleanupFailed { .. } => None,
    }
}

/// Apply an event to a unit's step list. The whole of the second level, in one place.
///
/// A function rather than an arm in each of the CLI's two event loops, which is how `helm:` shipped
/// visible in matrix runs and invisible in single-case ones.
pub fn apply_step_event(unit: &mut UnitState, event: &crate::events::Event) {
    use crate::events::Event;
    match event {
        // The step list belongs to whichever task is running *now*. In a single-case run the unit
        // is the task, so this clears an empty list. In a matrix run the unit is a combination and
        // every task restarts its step numbering at zero — without this, task two's first step
        // would overwrite task one's, and the subtree would be a mix of both.
        Event::TaskStarted { .. } => unit.steps.clear(),
        // A combination row stays Running through teardown, so without this it keeps showing the
        // last task's steps under a row that says "cleaning up".
        Event::CleanupStarted => unit.steps.clear(),
        Event::StepStarted { index, label, .. } => {
            // The list grows as steps start rather than being declared up front: the executor knows
            // the steps, the display does not, and threading the scenario in here to list them
            // before they run would couple the two for one row of lookahead.
            while unit.steps.len() <= *index {
                unit.steps.push(StepState::new(String::new()));
            }
            let step = &mut unit.steps[*index];
            step.label = label.clone();
            step.status = UnitStatus::Running;
            step.started = Some(std::time::Instant::now());
        }
        Event::StepItems { index, total, .. } => {
            if let Some(step) = unit.steps.get_mut(*index) {
                step.total = Some(*total);
            }
        }
        Event::StepFinished { index, failed, .. } => {
            if let Some(step) = unit.steps.get_mut(*index) {
                step.status = if *failed {
                    UnitStatus::Failed
                } else {
                    UnitStatus::Passed
                };
                step.detail.clear();
                if let Some(started) = step.started {
                    step.elapsed = started.elapsed();
                }
            }
        }
        // Everything below describes what the *running* step is doing, so it lands on whichever
        // step is running rather than needing an index of its own.
        Event::AssertionPolling { kind, name, .. } => {
            running_step(unit, |step| step.detail = format!("waiting for {kind}/{name}"));
        }
        Event::AssertionMatched { .. } => {
            running_step(unit, |step| {
                step.done += 1;
                step.detail.clear();
            });
        }
        Event::HelmInstalling { release, .. } => {
            running_step(unit, |step| step.detail = format!("installing {release}"));
        }
        Event::VarBound { name, .. } => {
            running_step(unit, |step| step.detail = format!("read {name}"));
        }
        Event::Holding { window, .. } => {
            running_step(unit, |step| step.detail = format!("holding for {window:.0?}"));
        }
        _ => {}
    }
}

/// Apply an event to a *combination's* child rows, which are its tasks.
///
/// The matrix counterpart to `apply_step_event`. A combination row is otherwise a shape-shifting
/// summary of a level with no rows — the label and the whole subtree were replaced every time the
/// task changed, so you were reading a sliding window rather than a list. Its tasks are the same
/// list a plain run shows at the top level, one level in, and they stay put.
pub fn apply_task_event(unit: &mut UnitState, event: &crate::events::Event) {
    use crate::events::Event;
    let Some(task_id) = event.task_id() else {
        if matches!(event, Event::CleanupStarted) {
            unit.steps.clear();
        }
        return;
    };
    let Some(row) = unit.steps.iter_mut().find(|row| row.label == task_id) else {
        return;
    };
    match event {
        Event::TaskStarted { .. } => {
            row.status = UnitStatus::Running;
            row.started = Some(std::time::Instant::now());
        }
        Event::TaskCompleted { .. } | Event::TaskFailed { .. } | Event::TaskSkipped { .. } => {
            row.status = match event {
                Event::TaskCompleted { .. } => UnitStatus::Passed,
                Event::TaskFailed { .. } => UnitStatus::Failed,
                _ => UnitStatus::Skipped,
            };
            if let Event::TaskSkipped { reason, .. } = event {
                row.detail = reason.clone();
            } else {
                row.detail.clear();
            }
            if let Some(started) = row.started {
                row.elapsed = started.elapsed();
            }
        }
        // What the task is doing, on the task's own row — the same information a plain run puts on
        // a step row, at the finest level this view has.
        Event::AssertionPolling { kind, name, .. } => {
            row.detail = format!("waiting for {kind}/{name}");
        }
        Event::HelmInstalling { release, .. } => row.detail = format!("installing {release}"),
        Event::VarBound { name, .. } => row.detail = format!("read {name}"),
        Event::Holding { window, .. } => row.detail = format!("holding for {window:.0?}"),
        _ => {}
    }
}

/// Every task of a case, pending, so a combination's subtree is a stable list from the start.
pub fn task_rows(task_ids: &[String]) -> Vec<StepState> {
    task_ids
        .iter()
        .map(|id| StepState::new(id.clone()))
        .collect()
}

fn running_step(unit: &mut UnitState, f: impl FnOnce(&mut StepState)) {
    if let Some(step) = unit
        .steps
        .iter_mut()
        .find(|step| step.status == UnitStatus::Running)
    {
        f(step);
    }
}

/// Whether an event is worth interrupting the live block for.
///
/// With the block on screen, echoing every event duplicates what the block already shows and
/// scrolls it away. Only things you would act on get printed; the rest is the block's job.
pub fn is_notable(event: &crate::events::Event) -> bool {
    use crate::events::Event;
    matches!(
        event,
        Event::TaskFailed { .. }
            | Event::AssertionFailed { .. }
            | Event::RunFailed { .. }
            | Event::AssertFailed { .. }
            | Event::CleanupFailed { .. }
    )
}

/// Which part of a run's lifecycle is happening now.
///
/// Only meaningful for a single-case run, where the unit rows are tasks: cleanup happens after every
/// task row has already finished, so the summary line is the only row left that can own it. A matrix
/// run has no single phase — its combinations are genuinely at different phases at the same time,
/// and each one's row shows its own detail.
///
/// Named in the CLI's existing vocabulary: `--cleanup`, and the plain formatter's "Cleaning up...".
/// Teardown is the internal name for the same thing (`teardown.rs`), and using it here would be a
/// third word for one idea.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Creating the namespace, before the first task.
    SettingUp,
    /// Walking the DAG.
    Running,
    /// Ordered teardown. On a passing run this is a third of the wall clock.
    CleaningUp,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::SettingUp => "setting up",
            Phase::Running => "running",
            Phase::CleaningUp => "cleaning up",
        }
    }
}

/// The one-line summary above the unit rows.
///
/// The phase sits left of the counts on purpose: the line is truncated to the terminal width from
/// the right, and the phase is the part that answers "why is nothing moving".
pub fn summary_line(
    label: &str,
    phase: Option<Phase>,
    done: usize,
    total: usize,
    failed: usize,
    elapsed: std::time::Duration,
) -> String {
    let phase = match phase {
        Some(phase) => format!("  {}", phase.as_str()),
        None => String::new(),
    };
    let failed = if failed > 0 {
        format!(", {failed} failed")
    } else {
        String::new()
    };
    format!(
        "{label}{phase}  {done}/{total} done{failed}  {}",
        format_duration(elapsed)
    )
}

/// Owns the bottom-of-screen block and the cursor movement that keeps it there.
pub struct LiveDisplay {
    enabled: bool,
    style: Style,
    units: Vec<UnitState>,
    drawn_rows: usize,
    context: Option<(String, std::time::Instant)>,
    phase: Option<Phase>,
}

impl LiveDisplay {
    /// `enabled` is the caller's choice (`--progress`); a non-terminal stdout always wins, since
    /// cursor movement in a pipe is just garbage in the log.
    pub fn new(enabled: bool, style: Style) -> Self {
        Self {
            enabled: enabled && std::io::stdout().is_terminal(),
            style,
            units: Vec::new(),
            drawn_rows: 0,
            context: None,
            phase: None,
        }
    }

    /// Left unset by the matrix path — see `Phase`.
    pub fn set_phase(&mut self, phase: Phase) {
        self.phase = Some(phase);
    }

    /// What the summary line names, and when the run started. Elapsed is recomputed on every
    /// draw, so the line ticks instead of freezing between events.
    pub fn set_context(&mut self, label: &str, started: std::time::Instant) {
        self.context = Some((label.to_string(), started));
    }

    fn summary(&self) -> Option<String> {
        let (label, started) = self.context.as_ref()?;
        let done = self
            .units
            .iter()
            .filter(|u| u.status.is_finished())
            .count();
        let failed = self
            .units
            .iter()
            .filter(|u| u.status == UnitStatus::Failed)
            .count();
        Some(summary_line(
            label,
            self.phase,
            done,
            self.units.len(),
            failed,
            started.elapsed(),
        ))
    }

    pub fn units(&self) -> &[UnitState] {
        &self.units
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_units(&mut self, units: Vec<UnitState>) {
        self.units = units;
    }

    /// Advance the clock on running units. Without this the block freezes between events, which
    /// is exactly when it matters: a task waiting on a StatefulSet emits nothing for 20 seconds.
    pub fn tick(&mut self) {
        for unit in &mut self.units {
            if let (UnitStatus::Running, Some(started)) = (unit.status, unit.started) {
                unit.elapsed = started.elapsed();
            }
        }
    }

    pub fn update(&mut self, index: usize, f: impl FnOnce(&mut UnitState)) {
        if let Some(unit) = self.units.get_mut(index) {
            f(unit);
        }
    }

    /// Print a log line above the block: erase, write, redraw.
    pub fn log(&mut self, line: &str) {
        if !self.enabled {
            println!("{line}");
            return;
        }
        self.erase();
        println!("{line}");
        self.draw();
    }

    pub fn refresh(&mut self) {
        // Ctrl+C hands the terminal to the interrupt handler, which prints its teardown progress
        // with plain `println!` from another task. Repainting over that both erased its output and
        // left a half-drawn block behind, so the run looked like it had ignored the signal.
        if crate::interrupt::is_interrupted() {
            self.stand_down();
            return;
        }
        if self.enabled {
            self.erase();
            self.draw();
        }
    }

    /// Give up the terminal without writing a record, for an interrupted run.
    ///
    /// `finish` is the orderly version and leaves a summary behind; there is nothing to summarise
    /// here, and the interrupt handler is about to say what it is doing instead.
    pub fn stand_down(&mut self) {
        if self.enabled {
            self.erase();
            self.enabled = false;
        }
    }

    /// Erase the live area and leave a permanent record in its place.
    ///
    /// Without this a passing run would leave nothing in scrollback: the live area is transient
    /// and, while it is up, routine events are not printed.
    pub fn finish(&mut self) -> Vec<String> {
        if !self.enabled {
            return Vec::new();
        }
        self.erase();

        // A phase is live state. This line is about to become scrollback, by which point cleanup
        // has already finished, so keeping "cleaning up" on it would leave a permanent record of a
        // moment that has passed. The counts and the duration are what belong in a record.
        self.phase = None;

        let (width, _) = self.size();
        compose_record(&self.units, self.summary().as_deref(), width, &self.style)
    }

    fn size(&self) -> (usize, usize) {
        terminal_size::terminal_size()
            .map(|(terminal_size::Width(w), terminal_size::Height(h))| (w as usize, h as usize))
            // Only reached if stdout is a terminal we cannot measure.
            .unwrap_or((80, 24))
    }

    fn erase(&mut self) {
        if self.drawn_rows == 0 {
            return;
        }
        let mut stdout = std::io::stdout();
        // Up one row per drawn line, clearing each.
        for _ in 0..self.drawn_rows {
            let _ = write!(stdout, "\x1b[1A\x1b[2K");
        }
        let _ = write!(stdout, "\r");
        let _ = stdout.flush();
        self.drawn_rows = 0;
    }

    fn draw(&mut self) {
        let (width, height) = self.size();
        // Leave the terminal room to scroll; filling it exactly leaves nowhere for the next
        // log line to appear.
        let budget = height.saturating_sub(2).max(1);
        let summary = self.summary();
        let lines = compose_block(&self.units, summary.as_deref(), width, budget, &self.style);
        let mut stdout = std::io::stdout();
        for line in &lines {
            let _ = writeln!(stdout, "{line}");
        }
        let _ = stdout.flush();
        self.drawn_rows = lines.len();
    }
}
