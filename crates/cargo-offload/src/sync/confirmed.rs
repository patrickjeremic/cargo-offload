//! The snapshots that a host confirmed for the worktrees of a repository.
//!
//! See `docs/sync.md`, section "Confirmed state". One file for each host
//! lives in the common git dir, so all worktrees of the repository share
//! it. Each line maps a worktree key to the last snapshot that the host
//! confirmed for that worktree.

use std::{
    collections::BTreeMap,
    error::Error,
    fmt::{self, Display, Formatter},
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

use offload_core::{CommitId, WorktreeKey};

use crate::cli::Host;

/// The record of one host for one repository.
#[derive(Debug)]
pub struct ConfirmedSnapshots {
    dir: PathBuf,
    /// The host as a file name, see [`file_name`].
    name: String,
}

impl ConfirmedSnapshots {
    /// The record of `host` in `tool_dir`, the tool folder of the common
    /// git dir.
    pub fn new(tool_dir: &Path, host: &Host) -> Self {
        Self {
            dir: tool_dir.join("confirmed"),
            name: file_name(host.as_str()),
        }
    }

    /// The confirmed snapshots of all worktrees, sorted and without
    /// duplicates. A missing record holds none.
    ///
    /// The writer replaces the file with a rename, so a read without the
    /// lock sees the old or the new record, never a mix.
    pub fn load(&self) -> Result<Vec<CommitId>, ConfirmedError> {
        let mut snapshots: Vec<CommitId> = self.read()?.into_values().collect();
        snapshots.sort_unstable();
        snapshots.dedup();
        Ok(snapshots)
    }

    /// Whether the host confirmed a snapshot for `worktree`. Without one,
    /// the remote work tree is new or unknown to the client, so the next
    /// call sends the local times of all files (D-043).
    pub fn holds(&self, worktree: &WorktreeKey) -> Result<bool, ConfirmedError> {
        Ok(self.read()?.contains_key(worktree.as_str()))
    }

    /// Records that the host confirmed `snapshot` for `worktree`. The
    /// client calls this only after the status line `ready`, because only
    /// then does the remote repository hold the snapshot.
    pub fn confirm(
        &self,
        worktree: &WorktreeKey,
        snapshot: &CommitId,
    ) -> Result<(), ConfirmedError> {
        self.update(|entries| {
            entries.insert(worktree.as_str().to_owned(), snapshot.clone());
        })
    }

    /// Forgets all snapshots of the host. After `stale tree` the client
    /// cannot tell which assumed snapshot is missing; without this, every
    /// later call would assume it again.
    pub fn forget_all(&self) -> Result<(), ConfirmedError> {
        self.update(BTreeMap::clear)
    }

    /// Changes the record under an exclusive lock, so that two worktrees
    /// that confirm at the same time both keep their entry. The new record
    /// goes to a temporary file first and replaces the old one with a
    /// rename, so a crash leaves the old or the new record.
    fn update(&self, change: impl FnOnce(&mut Entries)) -> Result<(), ConfirmedError> {
        fs::create_dir_all(&self.dir).map_err(self.io_error("create the folder", &self.dir))?;
        let lock_path = self.path("lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(self.io_error("open the lock file", &lock_path))?;
        lock.lock()
            .map_err(self.io_error("lock the record", &lock_path))?;

        let mut entries = self.read()?;
        change(&mut entries);
        let mut text = String::new();
        for (worktree, snapshot) in &entries {
            text.push_str(worktree);
            text.push(' ');
            text.push_str(snapshot.as_str());
            text.push('\n');
        }
        let temp = self.path("tmp");
        let mut file = File::create(&temp).map_err(self.io_error("create the new file", &temp))?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(self.io_error("write the new file", &temp))?;
        let record = self.path("snapshots");
        fs::rename(&temp, &record).map_err(self.io_error("replace the file", &record))?;
        // Dropping `lock` releases the lock.
        Ok(())
    }

    fn read(&self) -> Result<Entries, ConfirmedError> {
        let record = self.path("snapshots");
        let text = match fs::read_to_string(&record) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Entries::new()),
            Err(error) => return Err(self.io_error("read the file", &record)(error)),
        };
        text.lines()
            .map(|line| {
                let (worktree, snapshot) = line.split_once(' ')?;
                let key = worktree.len() == 64
                    && worktree
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
                let snapshot = CommitId::parse(snapshot).ok()?;
                key.then(|| (worktree.to_owned(), snapshot))
            })
            .collect::<Option<Entries>>()
            .ok_or(ConfirmedError::Corrupt(record))
    }

    /// `<host>.<kind>`. No kind is a suffix of another, so the files of two
    /// hosts never share a name.
    fn path(&self, kind: &str) -> PathBuf {
        self.dir.join(format!("{}.{kind}", self.name))
    }

    fn io_error(
        &self,
        action: &'static str,
        path: &Path,
    ) -> impl FnOnce(io::Error) -> ConfirmedError {
        let path = path.to_path_buf();
        move |source| ConfirmedError::Io {
            action,
            path,
            source,
        }
    }
}

/// Worktree key to confirmed snapshot. Sorted, so the file is stable.
type Entries = BTreeMap<String, CommitId>;

/// The host as a file name that stays readable: ASCII letters, digits,
/// `-`, `_`, `@`, and `.` stay; every other byte, and a leading `.`, become
/// `%` and two hex digits. Distinct hosts give distinct names.
fn file_name(host: &str) -> String {
    let mut name = String::with_capacity(host.len());
    for (index, byte) in host.bytes().enumerate() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'@')
            || (byte == b'.' && index > 0);
        if keep {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    name
}

/// A record that the client cannot read or write.
#[derive(Debug)]
pub enum ConfirmedError {
    /// A line is not a worktree key and a commit ID.
    Corrupt(PathBuf),
    /// A file system call failed.
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
}

impl Display for ConfirmedError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Corrupt(path) => write!(
                f,
                "the record of confirmed snapshots {} is corrupt; delete it, the next call \
                 then sends a full pack",
                path.display()
            ),
            Self::Io { action, path, .. } => {
                write!(f, "confirmed snapshots: cannot {action} {}", path.display())
            }
        }
    }
}

impl Error for ConfirmedError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Corrupt(_) => None,
            Self::Io { source, .. } => Some(source),
        }
    }
}
