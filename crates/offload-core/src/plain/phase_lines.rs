//! The phase lines of the plain mode steps in the standard error of a
//! call, for the dashboard (D-042).

use super::steps::{RUSTUP_PHASE_LINE, TOOLCHAIN_PHASE_LINE};
use crate::dashboard::Phase;

/// Bytes of the longest phase line, without its newline. A longer line is
/// no phase line, so the scanner never keeps more of a line.
const LINE_MAX: usize = if RUSTUP_PHASE_LINE.len() > TOOLCHAIN_PHASE_LINE.len() {
    RUSTUP_PHASE_LINE.len()
} else {
    TOOLCHAIN_PHASE_LINE.len()
};

/// Finds the phase lines of the plain mode steps in a stream that arrives
/// in chunks: a whole line that equals [`RUSTUP_PHASE_LINE`] or
/// [`TOOLCHAIN_PHASE_LINE`]. Chunks can split a line anywhere.
///
/// The stream also carries the output of Cargo, which can print the same
/// text; the caller takes a phase only before the status line `ready`.
///
/// ```
/// use offload_core::{PhaseLines, TOOLCHAIN_PHASE_LINE, dashboard::Phase};
///
/// let mut lines = PhaseLines::default();
/// let mut found = Vec::new();
/// let (head, tail) = TOOLCHAIN_PHASE_LINE.as_bytes().split_at(10);
/// lines.push(head, |phase| found.push(phase));
/// lines.push(tail, |phase| found.push(phase));
/// assert!(found.is_empty(), "the line has no end yet");
/// lines.push(b"\n", |phase| found.push(phase));
/// assert_eq!(found, [Phase::Toolchain]);
/// ```
#[derive(Debug)]
pub struct PhaseLines {
    scan: Scan,
}

#[derive(Debug)]
enum Scan {
    /// The current line so far, while it can still be a phase line.
    Tracking(Vec<u8>),
    /// The current line is longer than every phase line.
    TooLong,
}

impl Default for PhaseLines {
    fn default() -> Self {
        Self {
            scan: Scan::Tracking(Vec::new()),
        }
    }
}

impl PhaseLines {
    /// Reads `chunk` and calls `found` with the phase of each phase line
    /// that ends in it.
    pub fn push(&mut self, chunk: &[u8], mut found: impl FnMut(Phase)) {
        let mut rest = chunk;
        while let Some(end) = rest.iter().position(|&byte| byte == b'\n') {
            self.extend(&rest[..end]);
            if let Scan::Tracking(line) = &self.scan
                && let Some(phase) = phase_of(line)
            {
                found(phase);
            }
            self.scan = Scan::Tracking(Vec::new());
            rest = &rest[end + 1..];
        }
        self.extend(rest);
    }

    fn extend(&mut self, part: &[u8]) {
        let Scan::Tracking(line) = &mut self.scan else {
            return;
        };
        if line.len() + part.len() > LINE_MAX {
            self.scan = Scan::TooLong;
            return;
        }
        line.extend_from_slice(part);
    }
}

fn phase_of(line: &[u8]) -> Option<Phase> {
    if line == RUSTUP_PHASE_LINE.as_bytes() {
        Some(Phase::Rustup)
    } else if line == TOOLCHAIN_PHASE_LINE.as_bytes() {
        Some(Phase::Toolchain)
    } else {
        None
    }
}

#[cfg(test)]
#[path = "phase_lines_tests.rs"]
mod tests;
