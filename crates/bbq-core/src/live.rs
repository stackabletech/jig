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
}

impl UnitStatus {
    fn glyph(self) -> char {
        match self {
            UnitStatus::Pending => '·',
            UnitStatus::Running => '▶',
            UnitStatus::Passed => '✔',
            UnitStatus::Failed => '✖',
        }
    }

    fn is_finished(self) -> bool {
        matches!(self, UnitStatus::Passed | UnitStatus::Failed)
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
    pub elapsed: Duration,
}

/// Render the block. Pure, so the truncation rules can be tested without a terminal.
pub fn compose_block(units: &[UnitState], width: usize, style: &Style) -> Vec<String> {
    units
        .iter()
        .map(|unit| {
            let glyph = unit.status.glyph();
            let timing = if unit.status == UnitStatus::Pending {
                String::new()
            } else {
                format!(" {:.1}s", unit.elapsed.as_secs_f64())
            };

            // A finished unit stops reporting what it was doing; that detail is stale and the
            // row is now just an outcome.
            let detail = if unit.status.is_finished() || unit.detail.is_empty() {
                String::new()
            } else {
                format!("  {}", unit.detail)
            };

            let plain = format!("{glyph} {} {}{}{}", unit.tag, unit.label, detail, timing);
            let truncated = truncate(&plain, width);

            match unit.status {
                UnitStatus::Passed => style.green(&truncated),
                UnitStatus::Failed => style.red(&truncated),
                UnitStatus::Pending => style.dim(&truncated),
                UnitStatus::Running => truncated,
            }
        })
        .collect()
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
