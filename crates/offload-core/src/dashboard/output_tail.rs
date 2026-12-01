//! The last lines of Cargo output of one call, for its state file.

use std::{collections::VecDeque, iter};

use super::BuildProgress;
use crate::limits::{OUTPUT_LINE_BYTES_MAX, OUTPUT_LINES_MAX};

/// The mark at the end of a line that lost its bytes beyond
/// [`OUTPUT_LINE_BYTES_MAX`].
const CUT_MARK: char = '…';

/// The output stream that a chunk came from. Each stream keeps its own
/// unfinished line, so two streams never mix inside one line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

/// The last [`OUTPUT_LINES_MAX`] lines of the output of a call.
///
/// A carriage return starts the line again, as on a terminal: Cargo draws
/// its progress bar that way, so the tail keeps only the latest bar. The
/// unfinished line of each stream counts as a line, so the bar shows
/// before its line ends. Bytes that are not UTF-8 become U+FFFD.
///
/// A line keeps at most [`OUTPUT_LINE_BYTES_MAX`] bytes, cut at a UTF-8
/// character boundary; the bytes after the cut are dropped until the next
/// newline or carriage return, and the kept part ends with [`CUT_MARK`].
/// Only this copy is cut; the output of the call stays whole.
///
/// The tail also counts all `Compiling` and `Checking` lines of Cargo,
/// also those that left the tail, for the crate counts of the dashboard
/// (D-052), keeps the `n/total` of Cargo's latest progress line, and
/// counts the lines that left it, so the dashboard holds its place in the
/// output.
#[derive(Debug, Default)]
pub struct OutputTail {
    lines: VecDeque<String>,
    stdout: Partial,
    stderr: Partial,
    compiled: u64,
    checked: u64,
    progress: Option<BuildProgress>,
    /// Finished lines that left `lines`.
    dropped: u64,
}

/// The unfinished line of one stream.
#[derive(Debug, Default)]
struct Partial {
    text: Vec<u8>,
    state: LineState,
}

#[derive(Debug, Default)]
enum LineState {
    #[default]
    Text,
    /// A carriage return came: the next byte starts the line again.
    Returned,
    /// The line reached the cap: its next bytes are dropped.
    Cut,
}

impl Partial {
    fn push(&mut self, byte: u8) {
        match self.state {
            LineState::Returned => {
                self.text.clear();
                self.state = LineState::Text;
            }
            LineState::Cut => return,
            LineState::Text => {}
        }
        if self.text.len() < OUTPUT_LINE_BYTES_MAX {
            self.text.push(byte);
            return;
        }
        self.text.truncate(char_boundary(&self.text));
        self.state = LineState::Cut;
    }

    /// The line as text, with the mark when it was cut.
    fn display(&self) -> String {
        let mut line = String::from_utf8_lossy(&self.text).into_owned();
        if matches!(self.state, LineState::Cut) {
            line.push(CUT_MARK);
        }
        line
    }

    fn take_line(&mut self) -> String {
        let line = self.display();
        self.text.clear();
        self.state = LineState::Text;
        line
    }
}

/// The length of `text` without an unfinished UTF-8 character at its end.
/// Invalid bytes before it stay; they become U+FFFD later.
fn char_boundary(text: &[u8]) -> usize {
    let tail_start = text.len().saturating_sub(4);
    let Some(lead) = (tail_start..text.len())
        .rev()
        .find(|&index| text[index] & 0b1100_0000 != 0b1000_0000)
    else {
        return text.len();
    };
    let width = match text[lead] {
        0b1111_0000.. => 4,
        0b1110_0000.. => 3,
        0b1100_0000.. => 2,
        _ => 1,
    };
    if lead + width > text.len() {
        lead
    } else {
        text.len()
    }
}

impl OutputTail {
    /// Adds a chunk of `stream`, which can end inside a line.
    pub fn push(&mut self, stream: OutputStream, chunk: &[u8]) {
        let partial = match stream {
            OutputStream::Stdout => &mut self.stdout,
            OutputStream::Stderr => &mut self.stderr,
        };
        for &byte in chunk {
            match byte {
                b'\n' => {
                    let line = partial.take_line();
                    match crate_status(&line) {
                        Some(CrateStatus::Compiling) => {
                            self.compiled = self.compiled.saturating_add(1);
                        }
                        Some(CrateStatus::Checking) => {
                            self.checked = self.checked.saturating_add(1);
                        }
                        None => {}
                    }
                    if self.lines.len() == OUTPUT_LINES_MAX {
                        self.lines.pop_front();
                        self.dropped = self.dropped.saturating_add(1);
                    }
                    self.lines.push_back(line);
                }
                b'\r' => {
                    // Cargo ends each drawing of its progress line with a
                    // carriage return.
                    if !matches!(partial.state, LineState::Returned)
                        && let Some(progress) =
                            build_progress(&String::from_utf8_lossy(&partial.text))
                    {
                        self.progress = Some(progress);
                    }
                    partial.state = LineState::Returned;
                }
                _ => partial.push(byte),
            }
        }
        debug_assert!(
            self.lines.len() <= OUTPUT_LINES_MAX,
            "push drops the oldest line before it adds one (D-050)"
        );
    }

    /// The last [`OUTPUT_LINES_MAX`] lines, oldest first, with the
    /// unfinished lines of standard output and standard error last.
    pub fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .lines
            .iter()
            .cloned()
            .chain(self.partials().map(Partial::display))
            .collect();
        lines.drain(..self.excess());
        lines
    }

    /// The number of output lines before the first line of
    /// [`Self::lines`], since the start of the call.
    pub fn first_line(&self) -> u64 {
        // The excess is at most 2, one unfinished line for each stream.
        self.dropped.saturating_add(self.excess() as u64)
    }

    /// The unfinished lines that count as lines.
    fn partials(&self) -> impl Iterator<Item = &Partial> {
        [&self.stdout, &self.stderr]
            .into_iter()
            .filter(|partial| !partial.text.is_empty())
    }

    /// The oldest lines that the unfinished lines push out of the
    /// [`OUTPUT_LINES_MAX`] lines of [`Self::lines`].
    fn excess(&self) -> usize {
        (self.lines.len() + self.partials().count()).saturating_sub(OUTPUT_LINES_MAX)
    }

    /// The number of `Compiling` lines so far.
    #[inline]
    pub fn compiled(&self) -> u64 {
        self.compiled
    }

    /// The number of `Checking` lines so far.
    #[inline]
    pub fn checked(&self) -> u64 {
        self.checked
    }

    /// The `n/total` of Cargo's latest progress line, if one came.
    #[inline]
    pub fn progress(&self) -> Option<BuildProgress> {
        self.progress
    }
}

/// What Cargo reports of one crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrateStatus {
    Compiling,
    Checking,
}

/// The characters of `line` without its escape sequences, which the
/// colors and the progress line of Cargo hold.
fn visible_chars(line: &str) -> impl Iterator<Item = char> + Clone {
    let mut chars = line.chars();
    iter::from_fn(move || {
        loop {
            let c = chars.next()?;
            if c != '\u{1b}' {
                return Some(c);
            }
            // `ESC [` starts a control sequence, which ends with a
            // character from `@` to `~`; any other escape has one more
            // character.
            if chars.next()? == '[' {
                chars.find(|c| ('\u{40}'..='\u{7e}').contains(c))?;
            }
        }
    })
}

/// The status of a `Compiling` or `Checking` line of Cargo, with or
/// without colors: `   Compiling app v0.1.0`.
fn crate_status(line: &str) -> Option<CrateStatus> {
    let text = visible_chars(line).skip_while(|c| c.is_whitespace());
    let starts_with = |prefix: &str| {
        let mut text = text.clone();
        prefix.chars().all(|expected| text.next() == Some(expected))
    };
    if starts_with("Compiling ") {
        Some(CrateStatus::Compiling)
    } else if starts_with("Checking ") {
        Some(CrateStatus::Checking)
    } else {
        None
    }
}

/// The `n/total` of Cargo's progress line, with or without colors:
/// `    Building [=====>      ] 61/140: app, lib(build)`.
fn build_progress(line: &str) -> Option<BuildProgress> {
    let text: String = visible_chars(line).collect();
    let (_, rest) = text
        .trim_start()
        .strip_prefix("Building [")?
        .split_once("] ")?;
    let counts = rest.split(':').next()?.trim_end();
    let (done, total) = counts.split_once('/')?;
    Some(BuildProgress {
        done: done.parse().ok()?,
        total: total.parse().ok()?,
    })
}

#[cfg(test)]
#[path = "output_tail_tests.rs"]
mod tests;
