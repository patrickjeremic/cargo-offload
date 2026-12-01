//! The local file times that the remote work tree takes (D-043).
//!
//! Cargo puts the newest file time of a path package into the fingerprint
//! of some units: doc units and build-script runs without `rerun-if` lines.
//! Those units stay `Fresh` locally after a sync only when the remote files
//! carry the local times. The client reads the time of each new or changed
//! file before git reads its content, and the remote script sets each file
//! to its time after the checkout, with `touch -d` of POSIX.

use std::{collections::BTreeMap, ffi::OsStr};

use crate::{QuoteError, ShellWord, limits::TOUCH_PATH_BYTES_MAX};

/// The time `nanos` nanoseconds after the Unix epoch in the form that the
/// POSIX `touch -d` takes: `YYYY-MM-DDThh:mm:SS.frac` and `Z` for UTC
/// (POSIX.1-2017, `touch`, "-d date_time"). The fraction has nine digits,
/// so the file gets the exact nanosecond.
///
/// ```
/// use offload_core::touch_stamp;
///
/// assert_eq!(touch_stamp(1_796_042_096_123_456_789), "2026-11-30T12:34:56.123456789Z");
/// ```
#[must_use]
pub fn touch_stamp(nanos: u64) -> String {
    const NANOS_PER_SEC: u64 = 1_000_000_000;
    const SECS_PER_DAY: u64 = 86_400;
    let (secs, fraction) = (nanos / NANOS_PER_SEC, nanos % NANOS_PER_SEC);
    let (days, rest) = (secs / SECS_PER_DAY, secs % SECS_PER_DAY);
    let (hour, minute, second) = (rest / 3600, rest % 3600 / 60, rest % 60);
    // `civil_from_days` of Howard Hinnant, "chrono-Compatible Low-Level
    // Date Algorithms", for days on or after the epoch: eras of 400 years
    // that start on 1 March, so the leap day is the last day of a year.
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction:09}Z")
}

/// Which files of a snapshot carry their local time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeScope {
    /// The files that are new or changed since the last snapshot. The
    /// remote work tree had the local times of all other files before.
    Changed,
    /// All files: the remote work tree has never had the local times, or
    /// the client does not know that it has.
    All,
}

/// The local file times of one snapshot, which the remote script sets in
/// the work tree after the checkout.
///
/// ```
/// use std::ffi::OsStr;
///
/// use offload_core::{FileTimes, ShellWord, TimeScope};
///
/// let mut times = FileTimes::new(TimeScope::Changed);
/// times.insert(OsStr::new("src/lib.rs"), 1_796_042_096_123_456_789)?;
/// assert_eq!(times.len(), 1);
/// # Ok::<(), offload_core::QuoteError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileTimes {
    scope: TimeScope,
    /// The paths relative to the work tree, quoted, by their time in
    /// nanoseconds since the Unix epoch. Files that one write wrote in the
    /// same clock tick share a time, so the script sets them in batches.
    groups: BTreeMap<u64, Vec<ShellWord>>,
}

impl FileTimes {
    /// No file times yet, for a snapshot of `scope`.
    #[must_use]
    pub const fn new(scope: TimeScope) -> Self {
        Self {
            scope,
            groups: BTreeMap::new(),
        }
    }

    /// Adds the file `path`, relative to the work tree, with its time
    /// `nanos` since the Unix epoch.
    ///
    /// # Errors
    ///
    /// [`QuoteError`] when `path` is not UTF-8 or holds a NUL byte: the
    /// script cannot carry it, so that file keeps the time of its remote
    /// checkout.
    pub fn insert(&mut self, path: &OsStr, nanos: u64) -> Result<(), QuoteError> {
        let word = ShellWord::quote_os(path)?;
        self.groups.entry(nanos).or_default().push(word);
        Ok(())
    }

    /// The scope of the snapshot.
    #[inline]
    #[must_use]
    pub const fn scope(&self) -> TimeScope {
        self.scope
    }

    /// The number of files.
    #[must_use]
    pub fn len(&self) -> usize {
        self.groups.values().map(Vec::len).sum()
    }

    /// Whether no file has a time.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Sets each file below `work_dir` to its time, in a subshell that
    /// changes into `work_dir`. `-c` creates no missing file, `-m` sets
    /// the modification time only, which Cargo compares.
    pub(crate) fn push_touches(&self, text: &mut String, work_dir: &ShellWord) {
        if self.groups.is_empty() {
            return;
        }
        text.push_str("(\n  cd -- ");
        text.push_str(work_dir.as_str());
        text.push('\n');
        for (nanos, paths) in &self.groups {
            let stamp = touch_stamp(*nanos);
            let mut batch_bytes = 0;
            for path in paths {
                let path_bytes = 1 + path.as_str().len();
                if batch_bytes > 0 && batch_bytes + path_bytes > TOUCH_PATH_BYTES_MAX {
                    text.push('\n');
                    batch_bytes = 0;
                }
                if batch_bytes == 0 {
                    text.push_str("  touch -c -m -d ");
                    text.push_str(&stamp);
                    text.push_str(" --");
                }
                text.push(' ');
                text.push_str(path.as_str());
                batch_bytes += path_bytes;
            }
            if batch_bytes > 0 {
                text.push('\n');
            }
        }
        text.push_str(")\n");
    }
}

#[cfg(test)]
#[path = "file_times_tests.rs"]
mod tests;
