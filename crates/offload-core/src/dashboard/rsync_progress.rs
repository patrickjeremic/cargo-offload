//! The progress records of `rsync --info=progress2` on its standard output.
//!
//! rsync ends each record with a carriage return and the last one with a
//! newline, for example:
//!
//! ```text
//!      20,000,002  80%  302.26MB/s    0:00:00 (xfr#1, to-chk=0/3)
//! ```
//!
//! The first number counts the bytes of the files that rsync has updated
//! so far, before compression; the percentage relates them to all files of
//! the transfer list, also the unchanged ones. Only the first number is
//! used. A record that does not look like this changes nothing.

/// One record of rsync's standard output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RsyncRecord<'a> {
    /// A progress record with the bytes so far.
    Progress(u64),
    /// Any other text, without its line end. The caller passes it on.
    Other(&'a [u8]),
}

/// Splits rsync's standard output into records.
#[derive(Debug, Default)]
pub struct RsyncProgress {
    pending: Vec<u8>,
}

impl RsyncProgress {
    /// Adds a chunk and reports each record that it completes. Empty and
    /// blank records are not reported.
    pub fn push(&mut self, chunk: &[u8], mut on_record: impl FnMut(RsyncRecord<'_>)) {
        for &byte in chunk {
            if matches!(byte, b'\r' | b'\n') {
                report(&self.pending, &mut on_record);
                self.pending.clear();
            } else {
                self.pending.push(byte);
            }
        }
    }

    /// Reports the record that the end of the output completes.
    pub fn finish(self, mut on_record: impl FnMut(RsyncRecord<'_>)) {
        report(&self.pending, &mut on_record);
    }
}

fn report(record: &[u8], on_record: &mut impl FnMut(RsyncRecord<'_>)) {
    if record.iter().all(u8::is_ascii_whitespace) {
        return;
    }
    match progress_bytes(record) {
        Some(bytes) => on_record(RsyncRecord::Progress(bytes)),
        None => on_record(RsyncRecord::Other(record)),
    }
}

/// The bytes of a progress record: a number with thousands separators,
/// then a whole percentage.
fn progress_bytes(record: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(record).ok()?;
    let mut words = text.split_ascii_whitespace();
    let bytes = words.next()?;
    let percent = words.next()?.strip_suffix('%')?;
    let digits_only = |word: &str| !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit());
    if !digits_only(percent) || !bytes.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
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
