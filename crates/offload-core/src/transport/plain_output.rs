//! The plain output of remote Cargo, for a local stream that is no
//! terminal (D-052).

use crate::limits::PLAIN_LINE_HOLD_MAX;

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

/// Turns the output of remote Cargo, which always has colors and a
/// progress bar, into the output of the same Cargo call without them.
///
/// It removes escape sequences: control sequences (`ESC [ ... final`, as
/// the colors and `ESC [ K`), operating system commands (`ESC ] ...`,
/// ended by BEL or `ESC \`, as hyperlinks), and the other escapes
/// (`ESC`, intermediate bytes, a final byte). It removes the text that a
/// carriage return overwrites: Cargo draws its progress line, ends it with
/// a carriage return, and later erases it with `ESC [ K` before the next
/// message. A carriage return right before a newline keeps its line, as a
/// CRLF line end.
///
/// The chunks can split escape sequences and lines anywhere; the state
/// carries over. The unfinished line waits until its end decides whether
/// it stays, up to [`PLAIN_LINE_HOLD_MAX`] bytes (D-053).
///
/// ```
/// use offload_core::PlainOutput;
///
/// let mut filter = PlainOutput::default();
/// let mut plain = Vec::new();
/// filter.push(b"\x1b[1m\x1b[92m   Compiling\x1b[0m app\n", &mut plain);
/// filter.push(b"\x1b[1m\x1b[96m    Building\x1b[0m [==>  ] 1/2: app\r", &mut plain);
/// filter.push(b"\x1b[K\x1b[1m\x1b[91merror\x1b[0m: could not compile\n", &mut plain);
/// filter.finish(&mut plain);
/// assert_eq!(plain, b"   Compiling app\nerror: could not compile\n");
/// ```
#[derive(Debug, Default)]
pub struct PlainOutput {
    escape: Escape,
    line: Line,
    /// The text of the unfinished line while it waits; empty in
    /// [`Line::Passing`].
    held: Vec<u8>,
}

/// Where the filter is inside an escape sequence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Escape {
    /// Outside an escape sequence.
    #[default]
    Text,
    /// After `ESC`.
    Start,
    /// After `ESC` and an intermediate byte (0x20 to 0x2f).
    Intermediate,
    /// Inside a control sequence, after `ESC [`.
    Control,
    /// Inside an operating system command, after `ESC ]`.
    Command,
    /// After `ESC` inside an operating system command: `\` completes the
    /// string terminator `ESC \`.
    Terminator,
}

/// What happens to the unfinished line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Line {
    /// The text since the last newline waits: a carriage return can still
    /// overwrite it.
    #[default]
    Held,
    /// A carriage return followed the held text. A newline keeps the line;
    /// any other text overwrites it.
    Returned,
    /// The line reached [`PLAIN_LINE_HOLD_MAX`] and went out; its rest
    /// passes unchanged until the next newline.
    Passing,
}

impl PlainOutput {
    /// Appends the plain bytes of `chunk` to `plain`.
    pub fn push(&mut self, chunk: &[u8], plain: &mut Vec<u8>) {
        for &byte in chunk {
            if !self.skip_escape(byte) {
                self.push_text(byte, plain);
            }
        }
        debug_assert!(
            self.held.len() < PLAIN_LINE_HOLD_MAX,
            "a held line that reaches the limit goes out at once (D-053)"
        );
    }

    /// Ends the stream: appends the unfinished line, unless a carriage
    /// return overwrote it, and starts again for the next stream.
    pub fn finish(&mut self, plain: &mut Vec<u8>) {
        if self.line == Line::Held {
            plain.extend_from_slice(&self.held);
        }
        self.held.clear();
        self.line = Line::Held;
        self.escape = Escape::Text;
    }

    /// Advances an escape sequence; `false` when `byte` is text.
    fn skip_escape(&mut self, byte: u8) -> bool {
        let next = match (self.escape, byte) {
            (Escape::Text, ESC) => Escape::Start,
            (Escape::Text, _) => return false,
            (Escape::Start, b'[') => Escape::Control,
            (Escape::Start, b']') => Escape::Command,
            (Escape::Start | Escape::Intermediate, 0x20..=0x2f) => Escape::Intermediate,
            (Escape::Start | Escape::Intermediate, 0x30..=0x7e) => Escape::Text,
            (Escape::Control, 0x20..=0x3f) => Escape::Control,
            (Escape::Control, 0x40..=0x7e) | (Escape::Command, BEL) => Escape::Text,
            (Escape::Command, ESC) => Escape::Terminator,
            (Escape::Command, _) => Escape::Command,
            (Escape::Terminator, b'\\') => Escape::Text,
            // `ESC` inside a command ends it and starts a new escape.
            (Escape::Terminator, _) => {
                self.escape = Escape::Start;
                return self.skip_escape(byte);
            }
            // A byte that cannot continue the sequence ends it and is text,
            // so a broken sequence cannot swallow a newline.
            (Escape::Start | Escape::Intermediate | Escape::Control, _) => {
                self.escape = Escape::Text;
                return self.skip_escape(byte);
            }
        };
        self.escape = next;
        true
    }

    fn push_text(&mut self, byte: u8, plain: &mut Vec<u8>) {
        match (self.line, byte) {
            (Line::Held, b'\n') => {
                plain.extend_from_slice(&self.held);
                plain.push(b'\n');
                self.held.clear();
            }
            (Line::Returned, b'\n') => {
                plain.extend_from_slice(&self.held);
                plain.extend_from_slice(b"\r\n");
                self.held.clear();
                self.line = Line::Held;
            }
            (Line::Passing, b'\n') => {
                plain.push(b'\n');
                self.line = Line::Held;
            }
            (Line::Held | Line::Returned, b'\r') => self.line = Line::Returned,
            (Line::Passing, _) => plain.push(byte),
            (Line::Held | Line::Returned, _) => {
                if self.line == Line::Returned {
                    self.held.clear();
                    self.line = Line::Held;
                }
                self.held.push(byte);
                if self.held.len() == PLAIN_LINE_HOLD_MAX {
                    plain.extend_from_slice(&self.held);
                    self.held.clear();
                    self.line = Line::Passing;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "plain_output_tests.rs"]
mod tests;
