//! The texts of the dashboard: sizes, times, names, and the current line
//! of a call.

use std::{path::Path, time::Duration};

use offload_core::dashboard::{CallState, UnixMillis};
use ratatui::text::Line;

use crate::dashboard::ansi::styled_line;

/// The first of `candidates`, from the most detailed to the shortest, that
/// fits into `width` columns; else the shortest, which the screen clips.
pub(super) fn fitting(width: usize, candidates: Vec<Line<'_>>) -> Line<'_> {
    let mut shortest = Line::default();
    for line in candidates {
        if line.width() <= width {
            return line;
        }
        shortest = line;
    }
    shortest
}

/// Bytes with binary units and one decimal.
pub(super) fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    // Display only: the precision loss above 2^53 bytes does not show.
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// A speed in bytes per second.
pub(super) fn speed(bytes_per_second: u64) -> String {
    format!("{}/s", size(bytes_per_second))
}

/// A time in whole seconds: `42s`, `3m05s`, or `2h07m`.
pub(super) fn duration(time: Duration) -> String {
    let total = time.as_secs();
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m{seconds:02}s"),
        _ => format!("{hours}h{minutes:02}m"),
    }
}

/// The time of `call` since its start, or from its start to its end.
pub(super) fn elapsed(call: &CallState, now: UnixMillis) -> String {
    let end = call.finished.map_or(now, |finished| finished.ended);
    duration(end.since(call.started))
}

/// The last folder name of the worktree path.
pub(super) fn project_name(project: &str) -> String {
    Path::new(project).file_name().map_or_else(
        || project.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The current line of a call: its last output line with visible text,
/// with its colors and without its leading blanks. Cargo indents its
/// status words, and a progress bar that Cargo cleared leaves a line with
/// escape sequences only.
pub(super) fn current_line(output: &[String]) -> Option<Line<'static>> {
    output.iter().rev().find_map(|text| {
        let mut spans = styled_line(text).spans;
        let first = spans
            .iter()
            .position(|span| !span.content.trim_start().is_empty())?;
        spans.drain(..first);
        let trimmed = spans[0].content.trim_start().to_owned();
        spans[0].content = trimmed.into();
        Some(Line::from(spans))
    })
}

#[cfg(test)]
#[path = "text_tests.rs"]
mod tests;
