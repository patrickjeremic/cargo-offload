//! The progress records of `rsync --info=progress2` on its standard output.
//!
//! rsync ends each record with a carriage return and the last one with a
//! newline. rsync 3.4 prints the bytes as a plain number, rsync 3.5 with a
//! `B` after it:
//!
//! ```text
//!       3,000,000  99%  471.63MB/s    0:00:00 (xfr#1, to-chk=1/3)
//!      3,000,000B  99%   98.9MB/s    0:00:00 (xfr#1, to-chk=1/3)
//! ```
//!
//! The first number counts the bytes of the files that rsync has updated
//! so far, before compression; the percentage relates them to all files of
//! the transfer list, also the unchanged ones. Only the first number is
//! used.
//!
//! A drawing of the progress line that this reader cannot read, for
//! example of a later rsync, is dropped and never reaches the output: a
//! record that rsync ends with a carriage return, and a record whose second
//! word is a whole percentage after a word that starts with a digit.

/// One record of rsync's standard output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RsyncRecord<'a> {
    /// A progress record with the bytes so far.
    Progress(u64),
    /// Any other text, without its line end. The caller passes it on.
    Other(&'a [u8]),
}

/// How a record ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordEnd {
    /// A carriage return: rsync draws the progress line again over it.
    CarriageReturn,
    /// A newline or the end of the output.
    Line,
}

/// Splits rsync's standard output into records.
#[derive(Debug, Default)]
pub struct RsyncProgress {
    pending: Vec<u8>,
}

impl RsyncProgress {
    /// Adds a chunk and reports each record that it completes. Empty and
    /// blank records, and progress drawings that cannot be read, are not
    /// reported.
    pub fn push(&mut self, chunk: &[u8], mut on_record: impl FnMut(RsyncRecord<'_>)) {
        for &byte in chunk {
            let end = match byte {
                b'\r' => RecordEnd::CarriageReturn,
                b'\n' => RecordEnd::Line,
                _ => {
                    self.pending.push(byte);
                    continue;
                }
            };
            report(&self.pending, end, &mut on_record);
            self.pending.clear();
        }
    }

    /// Reports the record that the end of the output completes.
    pub fn finish(self, mut on_record: impl FnMut(RsyncRecord<'_>)) {
        report(&self.pending, RecordEnd::Line, &mut on_record);
    }
}

fn report(record: &[u8], end: RecordEnd, on_record: &mut impl FnMut(RsyncRecord<'_>)) {
    if record.iter().all(u8::is_ascii_whitespace) {
        return;
    }
    if let Some(bytes) = progress_bytes(record) {
        on_record(RsyncRecord::Progress(bytes));
        return;
    }
    let drawing = end == RecordEnd::CarriageReturn || progress_shape(record).is_some();
    if !drawing {
        on_record(RsyncRecord::Other(record));
    }
}

/// The first word of a record that looks like a progress drawing: a word
/// that starts with a digit, then a whole percentage.
fn progress_shape(record: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(record).ok()?;
    let mut words = text.split_ascii_whitespace();
    let bytes = words.next()?;
    let percent = words.next()?.strip_suffix('%')?;
    let digits_only = !percent.is_empty() && percent.bytes().all(|b| b.is_ascii_digit());
    (digits_only && bytes.starts_with(|c: char| c.is_ascii_digit())).then_some(bytes)
}

/// The bytes of a progress record: a number with thousands separators,
/// with or without a `B` after it, then a whole percentage.
fn progress_bytes(record: &[u8]) -> Option<u64> {
    let bytes = progress_shape(record)?;
    let bytes = bytes.strip_suffix('B').unwrap_or(bytes);
    let mut value = 0_u64;
    for byte in bytes.bytes() {
        match byte {
            b'0'..=b'9' => {
                value = value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
            }
            b',' | b'.' => {}
            _ => return None,
        }
    }
    Some(value)
}

#[cfg(test)]
#[path = "rsync_progress_tests.rs"]
mod tests;
