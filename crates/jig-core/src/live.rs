//! A live status block pinned below the scrolling log.
//!
//! Not an alternate-screen TUI: the log scrolls normally and stays in scrollback, and only the
//! block at the bottom is redrawn in place. Erasing it at the end leaves what the plain renderer
//! would have produced.
//!
//! Three rules keep the redraw from corrupting the terminal. Every drawn line must be one row of
//! known width, which `truncate` enforces. Nothing is drawn at all unless stdout is a terminal.
//! And `last_frame` must be exactly what is on screen, because the erase walks up that many rows.
//!
//! A frame's erase and rows go out in one write wrapped in synchronized output, and only when the
//! frame differs from the one before it. See `write_frame` and `redraw`.

use std::{io::Write, time::Duration};

use crate::{plan::NO_DIMENSIONS, style::Style};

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
            Self::Pending => '·',
            Self::Running => '▶',
            Self::Passed => '✔',
            Self::Failed => '✖',
            Self::Skipped => '○',
        }
    }

    fn is_finished(self) -> bool {
        matches!(self, Self::Passed | Self::Failed | Self::Skipped)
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
    /// Listed from the scenario rather than built from events, so a step appears before it runs.
    pub steps: Vec<StepState>,
    pub elapsed: Duration,
    /// Set when the unit starts running. The display ticks off this, so elapsed advances while
    /// a unit sits waiting for a resource and no events arrive.
    pub started: Option<std::time::Instant>,
    /// Position in the run, e.g. task 3 of 5. Answers "how far along is this", which elapsed
    /// time alone does not.
    pub progress: Option<(usize, usize)>,
    /// The combination's namespace, shown above its subtree while it runs. Left unset when the
    /// units are tasks, since a plain run's one namespace is on the summary line.
    pub namespace: Option<String>,
}

/// One step of a running unit.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// The API server refused the step's request as its `rejected:` expected.
    pub rejected: bool,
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
            rejected: false,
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
        if self.status == UnitStatus::Passed && self.rejected {
            parts.push("rejected".to_string());
        } else if self.status.is_finished() && self.elapsed > Duration::ZERO {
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
/// Returns the range plus whether anything was cut above or below. The caller spends a row on `…`
/// for each side it cuts, so those rows are counted inside `budget` and not added to it.
pub fn window(len: usize, budget: usize, focus: usize) -> (std::ops::Range<usize>, bool, bool) {
    if budget == 0 {
        // No room for anything, markers included. Claiming an elision would spend a row admitting
        // it, which is the row we do not have.
        return (0..0, false, false);
    }
    if len <= budget {
        return (0..len, false, false);
    }

    // How many markers are needed depends on where the window sits, and where it sits depends on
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
/// The whole block must fit the terminal, or the cursor-up erase walks off the top. Finished units
/// keep only their status line and hand their rows back to whoever is still running.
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

    // The rows themselves are windowed, not only the subtrees. Emitting every unit regardless of
    // height and trimming the overrun at the end silently drops the last combinations of a matrix
    // taller than the terminal — which, on a long run, is where the one you are watching sits.
    let focus = units
        .iter()
        .position(|unit| unit.status == UnitStatus::Running)
        .unwrap_or(0);
    // What the panes did not take. Computed against every running unit rather than the ones that
    // survive the window, so the estimate can only be generous — it never overruns the erase.
    let claimed: usize = units.iter().map(|u| subtree_rows(u, pane, false)).sum();
    let mut rows_for_units = height.saturating_sub(reserved).saturating_sub(claimed);
    // A namespace row displaces a pending row, never a running unit's own row or the two markers.
    let running = units
        .iter()
        .filter(|u| u.status == UnitStatus::Running)
        .count();
    let namespace_rows: usize = units
        .iter()
        .map(|u| subtree_rows(u, pane, true) - subtree_rows(u, pane, false))
        .sum();
    let show_namespaces = rows_for_units >= running + namespace_rows + 2;
    if show_namespaces {
        rows_for_units -= namespace_rows;
    }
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
        // now only an outcome. A skipped one is the exception: it never did anything, so its detail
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

        // Only a running unit expands: a finished one is only an outcome, and its rows are more
        // use to whatever is still going.
        //
        // The steps are shown in declaration order with the same glyphs as the rows above, so the
        // vocabulary is learned once. When there are more steps than rows the window slides to keep
        // the running one visible — a task with twelve steps still shows the one you are waiting on.
        if subtree_rows(unit, pane, show_namespaces) > 0 {
            if let Some(namespace) = unit.namespace.as_ref().filter(|_| show_namespaces) {
                lines.push(style.dim(&truncate(&format!("    ns {namespace}"), width)));
            }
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
                lines.push(style.dim(&format!("    … {} more", unit.steps.len() - visible.end)));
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

/// How many rows a unit may take under its own, given `pane` from `pane_rows`.
///
/// The namespace row comes on top of the pane rather than out of it, so it never displaces the
/// running step. It outlives the steps, which teardown clears, because a stuck teardown is when a
/// reader most wants to look inside.
fn subtree_rows(unit: &UnitState, pane: usize, with_namespace: bool) -> usize {
    if unit.status != UnitStatus::Running || pane == 0 {
        return 0;
    }
    let steps = if unit.steps.is_empty() { 0 } else { pane };
    steps + usize::from(with_namespace && unit.namespace.is_some())
}

/// What the block leaves behind in scrollback once the run ends. Pure, for the same reason
/// `compose_block` is: this is the only permanent record a *passing* run produces.
///
/// Status lines only. A skipped unit keeps its detail, since no failure report will carry it.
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

/// One row of known width, whatever was handed in: clipped to `width`, vertical whitespace
/// flattened to spaces, escape sequences stripped.
///
/// Any of those three would make the block occupy more rows than it counts, which desynchronises
/// the cursor-up erase. Callers style the result, so what arrives here is plain text.
fn truncate(line: &str, width: usize) -> String {
    let flattened: String = crate::output::sanitize(line)
        .chars()
        .map(|c| {
            if c.is_whitespace() && c != ' ' {
                ' '
            } else {
                c
            }
        })
        .collect();

    if flattened.chars().count() <= width {
        return flattened;
    }
    if width == 0 {
        return String::new();
    }
    let mut out: String = flattened.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Which dimensions actually differ between combinations.
///
/// A pinned dimension is identical on every row, so it is dropped from the rows. The legend at the
/// top still lists everything.
pub fn varying_dimensions(combinations: &[Vec<(String, String)>]) -> Vec<String> {
    let Some(first) = combinations.first() else {
        return Vec::new();
    };

    first
        .iter()
        .filter(|(key, value)| {
            combinations
                .iter()
                .any(|dims| dims.iter().any(|(k, v)| k == key && v != value))
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// Label a combination using only the dimensions that vary. Falls back to all of them when a
/// single combination means nothing varies.
pub fn short_label(dims: &[(String, String)], varying: &[String]) -> String {
    if dims.is_empty() {
        return NO_DIMENSIONS.to_string();
    }
    let chosen: Vec<String> = dims
        .iter()
        .filter(|(k, _)| varying.is_empty() || varying.contains(k))
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    chosen.join(" ")
}

/// Apply an event to a unit's step list, the second level of a single-case run.
///
/// What the running step is doing comes from `running_detail`, which `apply_task_event` shares, so
/// an event that describes the running step needs an arm there and nowhere else.
pub fn apply_step_event(unit: &mut UnitState, event: &crate::events::Event) {
    use crate::events::{Event, RejectionOutcome, StepOutcome};
    match event {
        // Not merged with the `CleanupStarted` arm below, though the bodies match: each has its own
        // reason, and one comment cannot carry both.
        #[expect(clippy::match_same_arms)]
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
            step.label.clone_from(label);
            step.status = UnitStatus::Running;
            step.started = Some(std::time::Instant::now());
        }
        Event::StepItems { index, total, .. } => {
            if let Some(step) = unit.steps.get_mut(*index) {
                step.total = Some(*total);
            }
        }
        Event::StepFinished { index, outcome, .. } => {
            if let Some(step) = unit.steps.get_mut(*index) {
                // A cancelled step shows as skipped, as a cancelled task does.
                step.status = match outcome {
                    StepOutcome::Passed => UnitStatus::Passed,
                    StepOutcome::Failed => UnitStatus::Failed,
                    StepOutcome::Cancelled => UnitStatus::Skipped,
                };
                step.detail.clear();
                if let Some(started) = step.started {
                    step.elapsed = started.elapsed();
                }
            }
        }
        // A step row counts its items, which a task row in `apply_task_event` does not have.
        Event::AssertionMatched { .. } => {
            running_step(unit, |step| {
                step.done += 1;
                step.detail.clear();
            });
        }
        Event::Recreated { .. } => running_step(unit, |step| step.done += 1),
        Event::RejectionAnswered {
            outcome: RejectionOutcome::Rejected,
            ..
        } => running_step(unit, |step| step.rejected = true),
        // Everything else describes what the *running* step is doing, so it applies to whichever
        // step is running rather than needing an index of its own.
        _ => {
            if let Some(detail) = running_detail(event) {
                running_step(unit, |step| step.detail = detail);
            }
        }
    }
}

/// Apply an event to a *combination's* child rows, which are its tasks.
///
/// The matrix counterpart to `apply_step_event`. A combination's tasks are the same list a plain
/// run shows at the top level, and they stay put rather than being replaced as the task changes.
pub fn apply_task_event(unit: &mut UnitState, event: &crate::events::Event) {
    use crate::events::Event;
    let Some(task_id) = event.task_id() else {
        match event {
            Event::StateDumpStarted { .. } | Event::CleanupStarted => unit.steps.clear(),
            Event::ScenarioStarted { namespace, .. } => unit.namespace = Some(namespace.clone()),
            _ => {}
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
        Event::TaskCompleted { .. }
        | Event::TaskFailed { .. }
        | Event::TaskSkipped { .. }
        | Event::TaskCancelled { .. } => {
            // A cancelled task shows as skipped, as an interrupted combination does.
            row.status = match event {
                Event::TaskCompleted { .. } => UnitStatus::Passed,
                Event::TaskFailed { .. } => UnitStatus::Failed,
                _ => UnitStatus::Skipped,
            };
            match event {
                Event::TaskSkipped { reason, .. } => row.detail = format!("skipped: {reason}"),
                Event::TaskCancelled { .. } => row.detail = "cancelled".to_string(),
                _ => row.detail.clear(),
            }
            if let Some(started) = row.started {
                row.elapsed = started.elapsed();
            }
        }
        // A task row has no item count to advance, so it names what came back instead.
        Event::Recreated { kind, name, .. } => row.detail = format!("{kind}/{name} recreated"),
        // What the task is doing, on the task's own row — the same information a plain run puts on
        // a step row, at the finest level this view has.
        _ => {
            if let Some(detail) = running_detail(event) {
                row.detail = detail;
            }
        }
    }
}

/// What the running step is doing, for an event that says so. An empty string clears the detail.
fn running_detail(event: &crate::events::Event) -> Option<String> {
    use crate::events::Event;
    match event {
        Event::AssertionPolling { kind, name, .. } => Some(format!("waiting for {kind}/{name}")),
        // Replaces "waiting for X" with what is currently wrong with X. Strictly more useful: the
        // resource being waited on is already on the step's label, and this is the only place a
        // reader learns *why* it has not matched before the deadline expires.
        Event::AssertionRetrying { detail, .. } => Some(detail.clone()),
        Event::HelmInstalling { release, .. } => Some(format!("installing {release}")),
        Event::OperatorsReady { release, .. } => Some(format!("operators at release {release}")),
        Event::OperatorStopped { operator, .. } => Some(format!("{operator} stopped")),
        Event::OperatorStarted { operator, .. } => Some(format!("{operator} started")),
        Event::LogRead {
            pod,
            container,
            lines,
            ..
        } => Some(format!("read {pod}/{container}: {lines} lines")),
        Event::HttpAnswered {
            control, answer, ..
        } => {
            let who = if *control { "control: " } else { "" };
            Some(match answer {
                crate::events::HttpAnswer::Status { code, .. } => format!("{who}HTTP {code}"),
                crate::events::HttpAnswer::NoAnswer {
                    failure: Some(failure),
                    ..
                } => format!("{who}{failure}"),
                crate::events::HttpAnswer::NoAnswer { failure: None, raw } => {
                    format!("{who}no answer: {raw}")
                }
            })
        }
        Event::ControlRan {
            account, exit_code, ..
        } => Some(match account {
            Some(account) => format!("control as {account}: exited {exit_code}"),
            None => format!("control: exited {exit_code}"),
        }),
        Event::RejectionExpected { expected, .. } => Some(format!(
            "expecting a rejection with {}",
            expected.describe()
        )),
        Event::KindWaiting { kind, limit, .. } => {
            Some(format!("waiting up to {limit:.0?} for {kind} to be served"))
        }
        Event::KindServed { .. } => Some(String::new()),
        Event::VarBound { name, .. } => Some(format!("read {name}")),
        Event::ValueBound { name, .. } => Some(format!("bound {name}")),
        Event::ValueCarried {
            name, from_task, ..
        } => Some(format!("read {name} from {from_task}")),
        Event::Holding { window, .. } => Some(format!("holding for {window:.0?}")),
        Event::Deleted { names, window, .. } => Some(match window {
            Some(window) => format!(
                "waiting up to {window:.0?} for {} object(s) to come back",
                names.len()
            ),
            None => format!("deleted {} object(s)", names.len()),
        }),
        _ => None,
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
/// With the block on screen, echoing every event scrolls the block away. Only what a reader would
/// act on is printed.
pub fn is_notable(event: &crate::events::Event) -> bool {
    use crate::events::Event;
    matches!(
        event,
        Event::TaskFailed { .. }
            | Event::AssertionFailed { .. }
            | Event::RunFailed { .. }
            | Event::CheckFailed { .. }
            | Event::CleanupFailed { .. }
            | Event::CleanupWarning { .. }
            | Event::Paused { .. }
    ) || matches!(event, Event::StateDumped { problems, .. } if !problems.is_empty())
        // No step row shows a start at the end of the task, and the reader of a failure needs to
        // know that the operator ran again after it.
        || matches!(
            event,
            Event::OperatorStarted {
                restored_after: Some(_),
                ..
            }
        )
}

/// Whether an event is printed after an interrupt too, when [`LiveDisplay::log`] drops routine
/// events. That an operator runs again is what the reader of an interrupted run needs to know about
/// the cluster, and the run's end does not say it.
pub fn outlives_interrupt(event: &crate::events::Event) -> bool {
    matches!(
        event,
        crate::events::Event::OperatorStarted {
            restored_after: Some(_),
            ..
        }
    )
}

/// Which part of a run's lifecycle is happening now.
///
/// Only meaningful for a single-case run. A matrix run has no single phase, since its combinations
/// are at different phases at once, and each row shows its own detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Creating the namespace, before the first task.
    SettingUp,
    /// Walking the DAG.
    Running,
    /// Writing a scenario's state for `--dump-dir`, before teardown.
    SavingState,
    /// Ordered teardown. On a passing run this is a third of the wall clock.
    CleaningUp,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SettingUp => "setting up",
            Self::Running => "running",
            Self::SavingState => "saving state",
            Self::CleaningUp => "cleaning up",
        }
    }
}

/// The one-line summary above the unit rows.
///
/// The phase sits left of the counts, because the line is truncated from the right.
/// `teardown_failed` is for a run that failed with every unit passed, which the counts cannot show.
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per part of the line, each counted by the caller"
)]
pub fn summary_line(
    label: &str,
    phase: Option<Phase>,
    done: usize,
    total: usize,
    failed: usize,
    skipped: usize,
    teardown_failed: bool,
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
    let skipped = if skipped > 0 {
        format!(", {skipped} skipped")
    } else {
        String::new()
    };
    let teardown = if teardown_failed {
        ", teardown failed"
    } else {
        ""
    };
    format!(
        "{label}{phase}  {done}/{total} done{failed}{skipped}{teardown}  {}",
        format_duration(elapsed)
    )
}

/// What the summary line names, in `room` columns: the namespace when it fits whole, since a cut
/// one cannot be pasted, and otherwise the case, truncated. The label yields rather than the
/// counts and the elapsed time after it.
pub fn summary_label(case: &str, namespace: Option<&str>, room: usize) -> String {
    match namespace.map(|namespace| format!("ns {namespace}")) {
        Some(label) if label.chars().count() <= room => label,
        _ => truncate(case, room),
    }
}

/// Owns the bottom-of-screen block and the cursor movement that keeps it there.
pub struct LiveDisplay {
    enabled: bool,
    style: Style,
    units: Vec<UnitState>,
    /// The rows on screen, which is also what the erase counts rows against.
    ///
    /// Held so a tick that composes the same thing writes nothing. The refresh ticker runs many
    /// times a second while `format_duration` renders whole seconds, so most frames are identical
    /// to the one before and repainting them is flicker bought with no information.
    last_frame: Vec<String>,
    context: Option<(String, std::time::Instant)>,
    phase: Option<Phase>,
    namespace: Option<String>,
    scenario_failed: bool,
    /// Off the screen for a prompt, between [`Self::suspend`] and [`Self::resume`].
    suspended: bool,
}

impl LiveDisplay {
    /// `enabled` must be false unless stdout is a terminal, since cursor movement in a pipe is
    /// garbage in the log.
    pub fn new(enabled: bool, style: Style) -> Self {
        Self {
            enabled,
            style,
            units: Vec::new(),
            last_frame: Vec::new(),
            context: None,
            phase: None,
            namespace: None,
            scenario_failed: false,
            suspended: false,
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

    /// Named on the summary line in place of the case while the block is up, which loses nothing
    /// because the namespace is `jig-<case>-<suffix>`. Live state only, like the phase: the record
    /// `finish` leaves behind is printed after teardown.
    pub fn set_namespace(&mut self, namespace: &str) {
        self.namespace = Some(namespace.to_string());
    }

    /// For a single-case run whose scenario failed. With no task failed, teardown is what failed
    /// it, and the summary line says so rather than reading as a clean `7/7 done`.
    pub fn set_scenario_failed(&mut self) {
        self.scenario_failed = true;
    }

    fn summary(&self, with_namespace: bool, width: usize) -> Option<String> {
        let (case, started) = self.context.as_ref()?;
        let done = self.units.iter().filter(|u| u.status.is_finished()).count();
        let failed = self
            .units
            .iter()
            .filter(|u| u.status == UnitStatus::Failed)
            .count();
        let skipped = self
            .units
            .iter()
            .filter(|u| u.status == UnitStatus::Skipped)
            .count();
        let teardown_failed = self.scenario_failed && failed == 0;
        let elapsed = started.elapsed();
        let counts = summary_line(
            "",
            self.phase,
            done,
            self.units.len(),
            failed,
            skipped,
            teardown_failed,
            elapsed,
        );
        let namespace = self.namespace.as_deref().filter(|_| with_namespace);
        let label = summary_label(
            case,
            namespace,
            width.saturating_sub(counts.chars().count()),
        );
        Some(summary_line(
            &label,
            self.phase,
            done,
            self.units.len(),
            failed,
            skipped,
            teardown_failed,
            elapsed,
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

    /// Advance the clock on running units. Without this the block freezes between events, and a
    /// task waiting on a StatefulSet emits nothing for 20 seconds.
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
        // Once interrupted, routine events are dropped rather than printed: they describe work
        // that is being abandoned, and the run's end names what became of each namespace.
        if crate::interrupt::is_interrupted() {
            self.stand_down();
            return;
        }

        // An event the plain formatter renders as nothing is not a blank line. Step boundaries are
        // live-view state and say nothing a plain run has not already printed, so they render
        // empty; printing that put two blank lines after every task start.
        if line.is_empty() {
            self.refresh();
            return;
        }
        if !self.enabled || self.suspended {
            crate::outln!("{line}");
            return;
        }
        let lines = self.compose();
        self.present(Some(line), lines);
    }

    /// Print a line above the block even after an interrupt, for an event
    /// [`outlives_interrupt`] picks.
    pub fn log_through_interrupt(&mut self, line: &str) {
        if crate::interrupt::is_interrupted() {
            self.stand_down();
            crate::outln!("{line}");
        } else {
            self.log(line);
        }
    }

    pub fn refresh(&mut self) {
        // Ctrl+C hands the terminal to the signal handler, which prints from another task.
        // Repainting over that both erased its output and left a half-drawn block behind, so the
        // run looked like it had ignored the signal.
        if crate::interrupt::is_interrupted() {
            self.stand_down();
            return;
        }
        if self.enabled && !self.suspended {
            self.redraw();
        }
    }

    /// Takes the block off the screen and draws nothing until [`Self::resume`], so a prompt has the
    /// terminal to itself. A line logged meanwhile is printed as a plain run prints it.
    pub fn suspend(&mut self) {
        if self.enabled && !self.suspended {
            self.erase();
            self.suspended = true;
        }
    }

    /// Draws the block again from the next refresh.
    pub fn resume(&mut self) {
        self.suspended = false;
    }

    /// Give up the terminal without writing a record, for an interrupted run.
    ///
    /// `finish` is the orderly version and leaves a summary behind. This one leaves none.
    pub fn stand_down(&mut self) {
        if self.enabled {
            self.erase();
            self.enabled = false;
        }
    }

    /// Erase the live area and leave a permanent record in its place.
    ///
    /// The live area is transient and suppresses routine events, so without this a passing run
    /// leaves nothing in scrollback.
    pub fn finish(&mut self) -> Vec<String> {
        if !self.enabled {
            return Vec::new();
        }
        self.erase();

        // A phase is live state. This line is about to become scrollback, by which point cleanup
        // has already finished, so keeping "cleaning up" on it would leave a permanent record of a
        // moment that has passed. The counts and the duration are what belong in a record.
        self.phase = None;

        let (width, _) = Self::size();
        compose_record(
            &self.units,
            self.summary(false, width).as_deref(),
            width,
            &self.style,
        )
    }

    fn size() -> (usize, usize) {
        terminal_size::terminal_size().map_or(
            (80, 24),
            |(terminal_size::Width(w), terminal_size::Height(h))| (w as usize, h as usize),
        )
    }

    /// The sequence that removes the current block, or empty when nothing is drawn.
    ///
    /// Clearing line by line on the way up would only blank each row's *content*: the rows
    /// themselves stay, so whatever prints next starts at the top and leaves the rest as a run of
    /// empty lines. `\x1b[0J` removes them. Safe because the block is always the last thing on
    /// the screen.
    ///
    /// Never walks past the top of the viewport. Shrinking the terminal pushes the top of the last
    /// frame into scrollback before we are asked to erase it, and `\x1b[1A` at row 1 does nothing,
    /// so those rows stay there as a stale fragment. That is unrecoverable — nothing pulls
    /// scrollback back into the viewport — and clamping only stops us emitting the remainder as
    /// no-ops.
    fn erase_sequence(&self) -> String {
        if self.last_frame.is_empty() {
            return String::new();
        }
        let (_, height) = Self::size();
        let reachable = self.last_frame.len().min(height.saturating_sub(1));
        if reachable == 0 {
            return "\r\x1b[0J".to_string();
        }
        format!("\x1b[{reachable}A\r\x1b[0J")
    }

    /// The erase and every row in one write, wrapped in synchronized output so the terminal
    /// presents the frame whole.
    ///
    /// Erasing and drawing in separate writes hands the terminal a frame with the block missing,
    /// and `Stdout` is a `LineWriter`, so a row-at-a-time draw flushes at every newline and a tall
    /// block becomes twenty chances to present a half-built frame. DEC mode 2026 closes the window
    /// where the terminal reads a whole frame in pieces; a terminal that does not know the mode
    /// ignores both sequences.
    fn write_frame(body: &str) {
        if body.is_empty() {
            return;
        }
        let mut stdout = std::io::stdout();
        let _ = write!(stdout, "\x1b[?2026h{body}\x1b[?2026l");
        let _ = stdout.flush();
    }

    /// The rows this frame would have, given the terminal's current size.
    fn compose(&self) -> Vec<String> {
        let (width, height) = Self::size();
        // Leave the terminal room to scroll; filling it exactly leaves nowhere for the next
        // log line to appear.
        let budget = height.saturating_sub(2).max(1);
        let summary = self.summary(true, width);
        compose_block(&self.units, summary.as_deref(), width, budget, &self.style)
    }

    /// Erase what is on screen, leave `log_line` behind in scrollback if given, then draw `lines`.
    ///
    /// The only place `last_frame` is assigned, so it cannot fall out of step with the screen.
    fn present(&mut self, log_line: Option<&str>, lines: Vec<String>) {
        let mut body = self.erase_sequence();
        if let Some(line) = log_line {
            body.push_str(line);
            body.push('\n');
        }
        for row in &lines {
            body.push_str(row);
            body.push('\n');
        }
        Self::write_frame(&body);
        self.last_frame = lines;
    }

    fn erase(&mut self) {
        self.present(None, Vec::new());
    }

    /// Redraw only when the frame differs from the one on screen.
    fn redraw(&mut self) {
        let lines = self.compose();
        if lines == self.last_frame {
            return;
        }
        self.present(None, lines);
    }
}
