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
    /// The last few lines this unit produced, shown only while it runs. Kept tiny on purpose:
    /// the block has to stay a predictable height.
    pub tail: Vec<String>,
    pub elapsed: Duration,
    /// Set when the unit starts running. The display ticks off this, so elapsed advances while
    /// a unit sits waiting for a resource and no events arrive.
    pub started: Option<std::time::Instant>,
}

impl UnitState {
    pub const TAIL_LINES: usize = 2;

    pub fn push_tail(&mut self, line: &str) {
        for line in line.lines().filter(|l| !l.trim().is_empty()) {
            self.tail.push(line.to_string());
        }
        let excess = self.tail.len().saturating_sub(Self::TAIL_LINES);
        self.tail.drain(..excess);
    }
}

/// Render the block. Pure, so the truncation rules can be tested without a terminal.
pub fn compose_block(units: &[UnitState], width: usize, style: &Style) -> Vec<String> {
    let mut lines = Vec::new();

    for unit in units {
        let timing = if unit.status == UnitStatus::Pending {
            String::new()
        } else {
            format!("{:.1}s", unit.elapsed.as_secs_f64())
        };

        // A finished unit stops reporting what it was doing; that detail is stale and the row is
        // now just an outcome.
        let detail = if unit.status.is_finished() {
            ""
        } else {
            unit.detail.as_str()
        };

        // Joined rather than formatted, so an empty tag or label does not leave a double space:
        // a matrix run has both, a single run only names the task.
        let parts = [
            unit.status.glyph().to_string(),
            unit.tag.clone(),
            unit.label.clone(),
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

        // A tail only while running: once a unit is done its last lines are noise, and they are
        // in the scrolled log anyway.
        if unit.status == UnitStatus::Running {
            for line in &unit.tail {
                let indented = format!("    │ {line}");
                lines.push(style.dim(&truncate(&indented, width)));
            }
        }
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

/// Owns the bottom-of-screen block and the cursor movement that keeps it there.
pub struct LiveDisplay {
    enabled: bool,
    style: Style,
    units: Vec<UnitState>,
    drawn_rows: usize,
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
        }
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
        if self.enabled {
            self.erase();
            self.draw();
        }
    }

    /// Erase the block for good. Whatever scrolled above it stays.
    pub fn finish(&mut self) {
        if self.enabled {
            self.erase();
        }
    }

    fn width(&self) -> usize {
        terminal_size::terminal_size()
            .map(|(terminal_size::Width(w), _)| w as usize)
            // Only reached if stdout is a terminal we cannot measure; 80 is the safe assumption.
            .unwrap_or(80)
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
        let lines = compose_block(&self.units, self.width(), &self.style);
        let mut stdout = std::io::stdout();
        for line in &lines {
            let _ = writeln!(stdout, "{line}");
        }
        let _ = stdout.flush();
        self.drawn_rows = lines.len();
    }
}
