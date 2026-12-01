//! The index of one local worktree: the files that earlier syncs wrote
//! into it, each with its size and file time after the sync and the hash
//! of its content (D-019).
//!
//! The text of an index file:
//!
//! ```text
//! cargo-offload target index 1
//! <absolute worktree path>
//! <hash> <size> <file time in nanoseconds> <path relative to the worktree>
//! ```
//!
//! A text that does not parse, also one of another version, is no index:
//! the client discards it and starts a new one.

use std::{
    collections::BTreeMap,
    error::Error,
    fmt::{self, Display, Formatter, Write},
};

use super::manifest::{ContentHash, FileStamp, UnixNanos, is_relative_path};

const HEADER: &str = "cargo-offload target index 1";

/// What the index knows of one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    /// The size and the file time that the sync left. A file that no
    /// longer has them may hold other content.
    pub stamp: FileStamp,
    /// The hash of the content that the sync wrote.
    pub hash: ContentHash,
}

/// The index of one worktree.
///
/// ```
/// use offload_core::{ContentHash, FileStamp, IndexEntry, UnixNanos, WorktreeIndex};
///
/// let mut index = WorktreeIndex::new("/home/me/project").expect("absolute path");
/// let hash = ContentHash::parse(&"ab".repeat(32)).expect("hash");
/// let stamp = FileStamp { size: 3, modified: UnixNanos::new(7) };
/// index.insert("target/debug/app".to_owned(), IndexEntry { stamp, hash });
/// let again = WorktreeIndex::parse(&index.to_text())?;
/// assert_eq!(again, index);
/// # Ok::<(), offload_core::IndexError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeIndex {
    worktree: String,
    entries: BTreeMap<String, IndexEntry>,
}

impl WorktreeIndex {
    /// An empty index of the worktree at `worktree`; none when the path is
    /// not absolute or holds a newline, which the file cannot carry.
    #[must_use]
    pub fn new(worktree: &str) -> Option<Self> {
        is_worktree_path(worktree).then(|| Self {
            worktree: worktree.to_owned(),
            entries: BTreeMap::new(),
        })
    }

    /// Parses the text of an index file.
    ///
    /// # Errors
    ///
    /// [`IndexError`] names the first line that does not parse.
    pub fn parse(text: &str) -> Result<Self, IndexError> {
        let mut lines = text.split_terminator('\n');
        if lines.next() != Some(HEADER) {
            return Err(IndexError { line: 1 });
        }
        let mut index = lines
            .next()
            .and_then(Self::new)
            .ok_or(IndexError { line: 2 })?;
        for (number, line) in (3..).zip(lines) {
            let (path, entry) = parse_entry(line).ok_or(IndexError { line: number })?;
            index.entries.insert(path.to_owned(), entry);
        }
        Ok(index)
    }

    /// The text of the index file.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut text = format!("{HEADER}\n{}\n", self.worktree);
        for (path, entry) in &self.entries {
            let FileStamp { size, modified } = entry.stamp;
            writeln!(text, "{} {size} {} {path}", entry.hash, modified.get())
                .expect("writing to a String cannot fail");
        }
        text
    }

    /// The absolute path of the worktree.
    #[inline]
    #[must_use]
    pub fn worktree(&self) -> &str {
        &self.worktree
    }

    /// The entry of `path`, relative to the worktree.
    #[inline]
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&IndexEntry> {
        self.entries.get(path)
    }

    /// Records `entry` for `path`, relative to the worktree, in place of
    /// an earlier entry.
    pub fn insert(&mut self, path: String, entry: IndexEntry) {
        debug_assert!(
            is_relative_path(&path) && !path.contains('\n'),
            "the client records only checked manifest paths below the target folder"
        );
        self.entries.insert(path, entry);
    }

    /// Keeps the entries for which `keep` holds.
    pub fn retain(&mut self, mut keep: impl FnMut(&str, &IndexEntry) -> bool) {
        self.entries.retain(|path, entry| keep(path, entry));
    }

    /// The entries, sorted by path.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &IndexEntry)> {
        self.entries
            .iter()
            .map(|(path, entry)| (path.as_str(), entry))
    }
}

fn is_worktree_path(path: &str) -> bool {
    path.starts_with('/') && !path.contains('\n')
}

/// `<hash> <size> <nanoseconds> <path>`.
fn parse_entry(line: &str) -> Option<(&str, IndexEntry)> {
    let mut fields = line.splitn(4, ' ');
    let hash = ContentHash::parse(fields.next()?)?;
    let mut number = || {
        let field = fields.next()?;
        if field.is_empty() || !field.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        field.parse::<u64>().ok()
    };
    let size = number()?;
    let modified = UnixNanos::new(number()?);
    let path = fields.next()?;
    is_relative_path(path).then_some((
        path,
        IndexEntry {
            stamp: FileStamp { size, modified },
            hash,
        },
    ))
}

/// An index file that does not parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexError {
    /// The first line that does not parse, counted from 1.
    pub line: usize,
}

impl Display for IndexError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "line {} of the target index does not parse", self.line)
    }
}

impl Error for IndexError {}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
