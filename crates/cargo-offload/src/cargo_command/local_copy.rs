//! The local copy of target content from sibling worktrees of the same
//! repository (D-019, `docs/target-sync.md`, section "Content shared
//! across worktrees").
//!
//! The client keeps one index for each local worktree of a repository in
//! `target-index/<repository key>/<worktree key>` of its state folder: the
//! files that earlier syncs wrote into the worktree, with their size and
//! time after the sync and the hash of their content. Before rsync, a file
//! of the manifest that the worktree lacks is copied from a sibling
//! worktree whose index knows its hash, while that sibling file still has
//! the size and time of its entry. After the sync, the index of the
//! worktree takes the files of the manifest. The indexes grow with the
//! files of the local targets: each update drops the entries whose file
//! changed.

use std::{
    collections::HashSet,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, ErrorKind},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use offload_core::{
    CopyDecision, CopySet, FileStamp, IndexEntry, ManifestFile, ManifestScope, RepositoryKey,
    SiblingSources, SourceFile, UnixNanos, WorktreeIndex, WorktreeKey,
};
use rustix::fs::ioctl_ficlone;

use super::target::{LockMode, SyncEvent, TargetSyncError, lock};
use crate::local_state::{read_state_file, write_state_file};

/// Folder of the indexes in the local state folder, with one folder for
/// each repository.
const INDEX_DIR: &str = "target-index";

/// The lock file in the folder of a repository. A sync holds it while it
/// reads the indexes and while it updates the index of its worktree, so
/// two syncs never lose an update of each other.
const LOCK_FILE: &str = "lock";

/// The primitive that copies the content of one open file into another.
/// The sync uses [`reflink_or_copy`]; tests inject their own.
pub type CopyFile = fn(&File, &File) -> io::Result<()>;

/// Copies `source` into the empty file `dest`: a reflink where the
/// filesystem supports it (`FICLONE`), else a plain copy of the bytes. It
/// never creates a hard link: mbx shows that hard links shared between
/// checkouts make Cargo rebuild in the other checkout.
pub fn reflink_or_copy(source: &File, dest: &File) -> io::Result<()> {
    // Any refusal of the clone leaves `dest` empty, and a plain copy is
    // always valid: ext4 answers `EOPNOTSUPP`, two filesystems `EXDEV`.
    if ioctl_ficlone(dest, source).is_ok() {
        return Ok(());
    }
    io::copy(&mut &*source, &mut &*dest).map(drop)
}

/// The indexes of the local worktrees of one repository, as one worktree
/// sees them.
#[derive(Clone, Debug)]
pub struct TargetIndexes {
    /// `target-index/<repository key>` in the state folder.
    dir: PathBuf,
    /// The index of this worktree.
    own: PathBuf,
    /// The path of this worktree as the index names it; none when it is
    /// not UTF-8, so this worktree keeps no index.
    worktree: Option<String>,
}

impl TargetIndexes {
    /// The indexes of the repository `repository`, in `state_dir`, for the
    /// worktree `worktree` with the key `key`.
    pub fn new(
        state_dir: &Path,
        repository: &RepositoryKey,
        key: &WorktreeKey,
        worktree: &Path,
    ) -> Self {
        let dir = state_dir.join(INDEX_DIR).join(repository.as_str());
        Self {
            own: dir.join(key.as_str()),
            dir,
            worktree: worktree.to_str().map(str::to_owned),
        }
    }

    /// Which files the manifest of the next report lists: the changed
    /// ones when this worktree has an index, else all, so that the index
    /// starts with every file of the target.
    pub fn manifest_scope(&self) -> ManifestScope {
        match self.read_own() {
            Some(_) => ManifestScope::Changed,
            None => ManifestScope::All,
        }
    }

    /// The index of this worktree; none when it is missing, does not parse,
    /// or names another worktree. Such a file is discarded, no migration.
    pub(super) fn read_own(&self) -> Option<WorktreeIndex> {
        let worktree = self.worktree.as_deref()?;
        let text = read_state_file(&self.own).ok()??;
        WorktreeIndex::parse(&text)
            .ok()
            .filter(|index| index.worktree() == worktree)
    }

    /// The indexes of the other worktrees of the repository. A file that
    /// does not parse is skipped; the index of a worktree that no longer
    /// exists is removed.
    fn read_siblings(&self) -> Result<Vec<WorktreeIndex>, TargetSyncError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(io_error("read the target indexes", &self.dir)(source)),
        };
        let mut siblings = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(io_error("read the target indexes", &self.dir))?
                .path();
            let is_index = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name != LOCK_FILE && !name.starts_with('.'));
            if !is_index || path == self.own {
                continue;
            }
            let Some(index) = read_state_file(&path)
                .ok()
                .flatten()
                .and_then(|text| WorktreeIndex::parse(&text).ok())
            else {
                continue;
            };
            if Path::new(index.worktree()).exists() {
                siblings.push(index);
            } else {
                fs::remove_file(&path).map_err(io_error("remove a target index", &path))?;
            }
        }
        Ok(siblings)
    }

    /// Takes the lock of the indexes of the repository. `on_event` hears
    /// of a wait for it.
    fn lock(&self, on_event: &mut impl FnMut(SyncEvent<'_>)) -> Result<File, TargetSyncError> {
        fs::create_dir_all(&self.dir).map_err(io_error("create the target indexes", &self.dir))?;
        lock(
            &self.dir.join(LOCK_FILE),
            LockMode::Exclusive,
            &mut |path| {
                on_event(SyncEvent::IndexWait(path));
            },
        )
    }
}

/// Copies each file of `manifest` that the copy `copy` takes and that the
/// local target folder `target` lacks from a sibling worktree whose index
/// knows its content (see [`CopyDecision`]). `folder` is the target folder,
/// relative to the worktree. The caller holds the Cargo locks of the
/// profile folders.
///
/// A sibling file counts only while it has the size and time of its index
/// entry, before and after the copy; else the next sibling file with the
/// content counts, and without one rsync transfers the file. The copy gets
/// the remote file time of the manifest, which rsync would give it, so the
/// quick check of rsync skips it; the time step of the sync then gives
/// the files of the written units their T (D-039). `on_event` hears a wait
/// for the lock of the indexes, and the start, each copied file, and the
/// end of the copy when there is anything to copy.
pub fn copy_from_siblings(
    indexes: &TargetIndexes,
    target: &Path,
    folder: &str,
    copy: &CopySet<'_>,
    manifest: &[ManifestFile],
    copy_file: CopyFile,
    on_event: &mut impl FnMut(SyncEvent<'_>),
) -> Result<(), TargetSyncError> {
    let (own, siblings) = {
        let _lock = indexes.lock(on_event)?;
        (indexes.read_own(), indexes.read_siblings()?)
    };
    if siblings.is_empty() {
        return Ok(());
    }
    let files: Vec<&ManifestFile> = manifest
        .iter()
        .filter(|file| copy.includes(file.path()))
        .collect();
    let wanted: HashSet<_> = files.iter().map(|file| file.hash()).collect();
    let sources = SiblingSources::new(&siblings, &wanted);
    let mut copies = Vec::new();
    for file in files {
        let dest = target.join(file.path());
        let own_entry = own
            .as_ref()
            .and_then(|own| own.get(&format!("{folder}/{}", file.path())));
        if let CopyDecision::Copy(candidates) =
            CopyDecision::decide(file, stamp_of(&dest), own_entry, &sources)
        {
            copies.push((file, dest, candidates));
        }
    }
    let planned: u64 = copies.iter().map(|(file, ..)| file.stamp().size).sum();
    if planned == 0 {
        return Ok(());
    }
    on_event(SyncEvent::LocalCopy { bytes: planned });
    let mut copied = 0;
    for (file, dest, candidates) in copies {
        if copy_one(&dest, file, &candidates, copy_file)? {
            copied += file.stamp().size;
            on_event(SyncEvent::Copied(file.stamp().size));
        }
    }
    on_event(SyncEvent::LocalCopyDone { bytes: copied });
    Ok(())
}

/// Copies the content of `file` from the first of `candidates` that still
/// has the stamp of its index entry, into a temporary file next to `dest`,
/// which then replaces `dest`. Whether a candidate counted.
fn copy_one(
    dest: &Path,
    file: &ManifestFile,
    candidates: &[SourceFile<'_>],
    copy_file: CopyFile,
) -> Result<bool, TargetSyncError> {
    let folder = dest
        .parent()
        .expect("a file of the target lies in a folder");
    // One copy at a time in this process, so the process ID makes the
    // name unique.
    let temp = folder.join(format!(".cargo-offload-copy.{}", process::id()));
    for candidate in candidates {
        let path = Path::new(candidate.worktree).join(candidate.path);
        let Ok(source) = File::open(&path) else {
            continue;
        };
        let source_stamp = |source: &File| source.metadata().ok().and_then(|m| file_stamp(&m));
        if source_stamp(&source) != Some(candidate.stamp) {
            continue;
        }
        let permissions = source
            .metadata()
            .map_err(io_error("read a file of a sibling worktree", &path))?
            .permissions();
        fs::create_dir_all(folder).map_err(io_error("create a folder of the target", folder))?;
        let output = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)
            .map_err(io_error("create a file of the target", &temp))?;
        let written = copy_file(&source, &output)
            .and_then(|()| output.set_permissions(permissions))
            .and_then(|()| output.set_modified(system_time(file.stamp().modified)));
        if let Err(error) = written {
            let _ = fs::remove_file(&temp);
            return Err(io_error("copy a file from a sibling worktree", dest)(error));
        }
        // A sibling file that changed during the copy may hold a mix.
        if source_stamp(&source) != Some(candidate.stamp) {
            fs::remove_file(&temp).map_err(io_error("remove a temporary file", &temp))?;
            continue;
        }
        fs::rename(&temp, dest).map_err(io_error("replace a file of the target", dest))?;
        return Ok(true);
    }
    Ok(false)
}

/// Records the files of `manifest` that the copy `copy` took into the local
/// target folder `target` in the index of this worktree, with their size
/// and time now and the hash of the manifest. First it drops each entry
/// whose file no longer has the stamp of the entry. It runs after rsync and
/// the time step, while the caller holds the Cargo locks. `on_event` hears
/// of a wait for the lock of the indexes.
pub fn record_files(
    indexes: &TargetIndexes,
    target: &Path,
    folder: &str,
    copy: &CopySet<'_>,
    manifest: &[ManifestFile],
    on_event: &mut impl FnMut(SyncEvent<'_>),
) -> Result<(), TargetSyncError> {
    let Some(worktree) = indexes.worktree.as_deref() else {
        return Ok(());
    };
    let _lock = indexes.lock(on_event)?;
    let mut index = indexes.read_own().unwrap_or_else(|| {
        WorktreeIndex::new(worktree).expect("a worktree path is absolute and holds no newline")
    });
    let root = Path::new(worktree);
    index.retain(|path, entry| stamp_of(&root.join(path)) == Some(entry.stamp));
    for file in manifest.iter().filter(|file| copy.includes(file.path())) {
        if let Some(stamp) = stamp_of(&target.join(file.path())) {
            let entry = IndexEntry {
                stamp,
                hash: file.hash(),
            };
            index.insert(format!("{folder}/{}", file.path()), entry);
        }
    }
    let text = index.to_text();
    write_state_file(&indexes.own, text.strip_suffix('\n').unwrap_or(&text))
        .map_err(io_error("write the target index", &indexes.own))
}

/// The stamp of the regular file at `path`, without following a symbolic
/// link at its end; none for anything else.
fn stamp_of(path: &Path) -> Option<FileStamp> {
    fs::symlink_metadata(path)
        .ok()
        .and_then(|metadata| file_stamp(&metadata))
}

/// The size and the modification time of a regular file; none for
/// anything else and for a time before 1970.
fn file_stamp(metadata: &Metadata) -> Option<FileStamp> {
    if !metadata.is_file() {
        return None;
    }
    let secs = u64::try_from(metadata.mtime()).ok()?;
    let nanos = u64::try_from(metadata.mtime_nsec()).ok()?;
    let modified = secs.checked_mul(1_000_000_000)?.checked_add(nanos)?;
    Some(FileStamp {
        size: metadata.len(),
        modified: UnixNanos::new(modified),
    })
}

fn system_time(time: UnixNanos) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(time.get())
}

fn io_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> TargetSyncError {
    let path = path.to_path_buf();
    move |source| TargetSyncError::Io {
        action,
        path,
        source,
    }
}

#[cfg(test)]
#[path = "local_copy_tests.rs"]
mod tests;
