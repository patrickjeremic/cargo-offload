//! The copy decision of the local copy: which files of the manifest the
//! worktree lacks, and which files of sibling worktrees hold their
//! content (D-019).

use std::collections::{HashMap, HashSet};

use super::{
    index::{IndexEntry, WorktreeIndex},
    manifest::{ContentHash, FileStamp, ManifestFile},
};

/// What the local copy does with one file of the manifest, before rsync.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyDecision<'a> {
    /// The destination has the size and the time of the manifest, so the
    /// quick check of rsync skips it.
    Current,
    /// The index of the destination knows the content of the manifest at
    /// its path, and the file still has the stamp of that entry: rsync
    /// only sets its time, and its delta sends no data.
    Present,
    /// Copy from the first of these sibling files whose stamp still
    /// matches its index entry, in the order of the siblings.
    Copy(Vec<SourceFile<'a>>),
    /// No local file holds the content, or it is empty: rsync transfers
    /// it.
    Transfer,
}

impl<'a> CopyDecision<'a> {
    /// The decision for the manifest file `file`. `dest` is the stamp of
    /// the file at its path in the destination now, none when it is
    /// missing or no regular file; `own` is the entry of the index of the
    /// destination for that path. `siblings` holds the files of the sibling
    /// worktrees that hold wanted contents.
    ///
    /// ```
    /// use std::collections::HashSet;
    ///
    /// use offload_core::{CopyDecision, FileStamp, SiblingSources, TargetReport, UnixNanos};
    ///
    /// let hash = "ab".repeat(32);
    /// let report = TargetReport::parse(
    ///     format!("rsync yes\ntarget target\ncall 1 1\nprofile debug\nfile {hash} 3 2 debug/app\nend\n")
    ///         .as_bytes(),
    /// )?;
    /// let file = &report.manifest()[0];
    /// let none = SiblingSources::new(&[], &HashSet::new());
    /// assert_eq!(CopyDecision::decide(file, None, None, &none), CopyDecision::Transfer);
    /// let same = FileStamp { size: 3, modified: UnixNanos::new(2_000_000_000) };
    /// assert_eq!(CopyDecision::decide(file, Some(same), None, &none), CopyDecision::Current);
    /// # Ok::<(), offload_core::TargetReportError>(())
    /// ```
    #[must_use]
    pub fn decide(
        file: &ManifestFile,
        dest: Option<FileStamp>,
        own: Option<&IndexEntry>,
        siblings: &SiblingSources<'a>,
    ) -> Self {
        if dest == Some(file.stamp()) {
            return Self::Current;
        }
        if let Some(dest) = dest
            && own.is_some_and(|entry| entry.hash == file.hash() && entry.stamp == dest)
        {
            return Self::Present;
        }
        if file.stamp().size == 0 {
            return Self::Transfer;
        }
        let sources: Vec<SourceFile<'a>> = siblings.of(file).copied().collect();
        if sources.is_empty() {
            Self::Transfer
        } else {
            Self::Copy(sources)
        }
    }
}

/// A file of a sibling worktree whose index knows a wanted content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceFile<'a> {
    /// The absolute path of the sibling worktree.
    pub worktree: &'a str,
    /// The path of the file, relative to that worktree.
    pub path: &'a str,
    /// The stamp of the index entry. The file holds the content only while
    /// it still has this stamp.
    pub stamp: FileStamp,
}

/// The files of the sibling worktrees that hold the wanted contents.
#[derive(Debug, Default)]
pub struct SiblingSources<'a> {
    by_hash: HashMap<ContentHash, Vec<SourceFile<'a>>>,
}

impl<'a> SiblingSources<'a> {
    /// The files of `siblings` whose content is one of `wanted`, in the
    /// order of `siblings`, then of their paths.
    #[must_use]
    pub fn new(siblings: &'a [WorktreeIndex], wanted: &HashSet<ContentHash>) -> Self {
        let mut by_hash: HashMap<ContentHash, Vec<SourceFile<'a>>> = HashMap::new();
        for sibling in siblings {
            for (path, entry) in sibling.entries() {
                if wanted.contains(&entry.hash) {
                    by_hash.entry(entry.hash).or_default().push(SourceFile {
                        worktree: sibling.worktree(),
                        path,
                        stamp: entry.stamp,
                    });
                }
            }
        }
        Self { by_hash }
    }

    /// The sibling files that hold the content of `file`, with its size.
    pub fn of(&self, file: &ManifestFile) -> impl Iterator<Item = &SourceFile<'a>> {
        self.by_hash
            .get(&file.hash())
            .into_iter()
            .flatten()
            .filter(move |source| source.stamp.size == file.stamp().size)
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
