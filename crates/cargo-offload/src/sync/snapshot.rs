//! Git snapshots of the working tree and the packs that carry them.
//!
//! See `docs/sync.md`, sections "Snapshot" and "Transfer". The tool keeps
//! its own object folder in the common git dir and its own index in the git
//! dir of the worktree. git reads them through variables that the tool sets
//! on each child process only, never in its own environment. The client
//! runs no command that writes a ref of the user repository.

use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs,
    io::{self, ErrorKind, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    str,
};

use offload_core::{CommitId, CommitIdError, SyncPlan};

use crate::{cli::Host, sync::confirmed::ConfirmedSnapshots};

/// Folder of the tool state inside a git dir.
const TOOL_DIR: &str = "cargo-offload";

/// Identity and time of every tool commit. Fixed values make the commit ID
/// a function of the tree and the parents only: an unchanged tree gives the
/// same snapshot, so a sync without changes sends no pack. The user identity
/// never reaches the remote host.
const COMMIT_ENV: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "cargo-offload"),
    ("GIT_AUTHOR_EMAIL", "cargo-offload"),
    ("GIT_AUTHOR_DATE", "@0 +0000"),
    ("GIT_COMMITTER_NAME", "cargo-offload"),
    ("GIT_COMMITTER_EMAIL", "cargo-offload"),
    ("GIT_COMMITTER_DATE", "@0 +0000"),
];

/// Turns the Git LFS filter off, so the snapshot holds the file content and
/// not the LFS pointer. An empty filter command means no filter.
const LFS_OFF: [&str; 8] = [
    "-c",
    "filter.lfs.clean=",
    "-c",
    "filter.lfs.smudge=",
    "-c",
    "filter.lfs.process=",
    "-c",
    "filter.lfs.required=false",
];

/// The git folders of one worktree.
#[derive(Debug)]
pub struct Repository {
    worktree: PathBuf,
    git_dir: PathBuf,
    common_git_dir: PathBuf,
    user_objects: PathBuf,
    /// Starts each git child; tests isolate it from the git configuration
    /// of the host.
    git: fn() -> Command,
}

impl Repository {
    /// Finds the worktree that contains `dir`.
    pub fn discover(dir: &Path) -> Result<Self, SnapshotError> {
        Self::discover_with(dir, || Command::new("git"))
    }

    pub(crate) fn discover_with(dir: &Path, git: fn() -> Command) -> Result<Self, SnapshotError> {
        let mut command = git();
        command.current_dir(dir).args([
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
            "--git-path",
            "objects",
            "--show-toplevel",
        ]);
        let output = run(Step::Discover, command, None)?;
        // One absolute path for each line. A path with a newline gives a
        // different line count and is rejected.
        let lines: Vec<&[u8]> = output
            .strip_suffix(b"\n")
            .unwrap_or(&output)
            .split(|&byte| byte == b'\n')
            .collect();
        let [git_dir, common_git_dir, user_objects, worktree] = lines[..] else {
            return Err(SnapshotError::Output(Step::Discover));
        };
        let path = |bytes: &[u8]| PathBuf::from(OsStr::from_bytes(bytes));
        let repository = Self {
            worktree: path(worktree),
            git_dir: path(git_dir),
            common_git_dir: path(common_git_dir),
            user_objects: path(user_objects),
            git,
        };
        let absolute = [
            &repository.worktree,
            &repository.git_dir,
            &repository.common_git_dir,
            &repository.user_objects,
        ]
        .iter()
        .all(|path| path.is_absolute());
        if !absolute {
            return Err(SnapshotError::Output(Step::Discover));
        }
        Ok(repository)
    }

    /// The top folder of the worktree. Its path gives the worktree key.
    #[inline]
    pub fn worktree(&self) -> &Path {
        &self.worktree
    }

    /// The common git dir, shared by all worktrees. Its path gives the
    /// repository key.
    #[inline]
    pub fn common_git_dir(&self) -> &Path {
        &self.common_git_dir
    }

    /// The record of the snapshots that `host` confirmed for the worktrees
    /// of this repository.
    pub fn confirmed(&self, host: &Host) -> ConfirmedSnapshots {
        ConfirmedSnapshots::new(&self.common_git_dir.join(TOOL_DIR), host)
    }

    /// Takes a snapshot of the files on disk: tracked files with their
    /// staged and unstaged changes, and untracked files that git does not
    /// ignore. The refs, the index, and the object folder of the user stay
    /// unchanged.
    pub fn snapshot(&self) -> Result<CommitId, SnapshotError> {
        for dir in [self.tool_objects(), self.git_dir.join(TOOL_DIR)] {
            fs::create_dir_all(&dir).map_err(|source| SnapshotError::Io {
                action: "create the snapshot folder",
                path: dir.clone(),
                source,
            })?;
        }
        let mut add = self.tool_git();
        add.args(LFS_OFF).args(["add", "-A"]);
        run(Step::Add, add, None)?;

        let mut write_tree = self.tool_git();
        write_tree.arg("write-tree");
        let tree = object_id(Step::WriteTree, &run(Step::WriteTree, write_tree, None)?)?;

        let mut commit_tree = self.tool_git();
        commit_tree
            .envs(COMMIT_ENV)
            .args([
                "commit-tree",
                "--no-gpg-sign",
                "-m",
                "cargo-offload snapshot",
            ])
            .arg(tree.as_str());
        object_id(Step::CommitTree, &run(Step::CommitTree, commit_tree, None)?)
    }

    /// The pack of `plan`, or `None` when the plan
    /// [needs no pack](SyncPlan::needs_pack).
    ///
    /// Without assumed snapshots, the pack holds all objects of the
    /// snapshot. Otherwise a helper commit with the tree of the snapshot
    /// and one parent for each assumed snapshot gives git the parent edges
    /// it needs for deltas against the remote objects. The pack then holds
    /// the snapshot, the helper, and the changed trees and blobs, the blobs
    /// as deltas where possible. No ref points to the helper, so a prune
    /// removes it.
    pub fn pack(&self, plan: &SyncPlan) -> Result<Option<Vec<u8>>, SnapshotError> {
        if !plan.needs_pack() {
            return Ok(None);
        }
        let snapshot = plan.snapshot();
        let mut revisions = format!("{snapshot}\n");
        if !plan.assumed().is_empty() {
            let mut helper = self.tool_git();
            helper
                .envs(COMMIT_ENV)
                .args([
                    "commit-tree",
                    "--no-gpg-sign",
                    "-m",
                    "cargo-offload delta base",
                ])
                .arg(format!("{snapshot}^{{tree}}"));
            for parent in plan.assumed() {
                helper.arg("-p").arg(parent.as_str());
            }
            let helper = object_id(Step::Helper, &run(Step::Helper, helper, None)?)?;
            revisions.push_str(&format!("{helper}\n"));
            for assumed in plan.assumed() {
                revisions.push_str(&format!("^{assumed}\n"));
            }
        }
        let mut pack = self.tool_git();
        pack.args(["pack-objects", "--revs", "--thin", "--stdout", "-q"]);
        run(Step::Pack, pack, Some(revisions.as_bytes())).map(Some)
    }

    /// Whether `error` comes from an object that the tool state names but
    /// neither object folder holds. `git gc` of the user removes objects
    /// that no ref of the user reaches, also when the tool index or a
    /// confirmed snapshot still names them. git then dies with exit code
    /// 128 in `write-tree`, in the helper `commit-tree`, or in
    /// `pack-objects`. `assumed` holds the assumed snapshots of the failed
    /// call.
    ///
    /// The check reads no message of git. `write-tree --missing-ok` writes
    /// the tree of the index without a check of its objects, and
    /// `rev-list --objects --missing=print` prints each missing object of
    /// that tree and of the assumed snapshots with a leading `?`.
    pub fn lost_object(
        &self,
        error: &SnapshotError,
        assumed: &[CommitId],
    ) -> Result<bool, SnapshotError> {
        /// The exit code of git after a fatal error (`die()`).
        const GIT_FATAL: i32 = 128;
        let SnapshotError::Git { step, status } = error else {
            return Ok(false);
        };
        let reads_objects = match step {
            Step::WriteTree | Step::Helper | Step::Pack => true,
            Step::Discover | Step::Add | Step::CommitTree | Step::FindMissing => false,
        };
        if !reads_objects || status.code() != Some(GIT_FATAL) {
            return Ok(false);
        }
        let mut write_tree = self.tool_git();
        write_tree.args(["write-tree", "--missing-ok"]);
        let tree = object_id(
            Step::FindMissing,
            &run(Step::FindMissing, write_tree, None)?,
        )?;
        let mut rev_list = self.tool_git();
        rev_list
            .args(["rev-list", "--objects", "--missing=print", tree.as_str()])
            .args(assumed.iter().map(CommitId::as_str));
        let listing = run(Step::FindMissing, rev_list, None)?;
        Ok(listing
            .split(|&byte| byte == b'\n')
            .any(|line| line.starts_with(b"?")))
    }

    /// Deletes the tool index. The next snapshot hashes every file again
    /// and stores each object that neither object folder holds.
    pub fn reset_index(&self) -> Result<(), SnapshotError> {
        let index = self.tool_index();
        match fs::remove_file(&index) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(SnapshotError::Io {
                action: "remove the snapshot index",
                path: index,
                source,
            }),
        }
    }

    fn tool_objects(&self) -> PathBuf {
        self.common_git_dir.join(TOOL_DIR).join("objects")
    }

    fn tool_index(&self) -> PathBuf {
        self.git_dir.join(TOOL_DIR).join("index")
    }

    /// A git child in the worktree that reads and writes the tool index and
    /// the tool object folder, and reads the user objects as an alternate.
    fn tool_git(&self) -> Command {
        let mut command = (self.git)();
        command
            .current_dir(&self.worktree)
            .env("GIT_INDEX_FILE", self.tool_index())
            .env("GIT_OBJECT_DIRECTORY", self.tool_objects())
            .env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                alternate_entry(&self.user_objects),
            );
        command
    }
}

/// One entry of `GIT_ALTERNATE_OBJECT_DIRECTORIES`. The list separates
/// entries with `:`, so a path with `:`, or one that starts with `"`, goes
/// in C-style quotes, which git unquotes. Bytes outside printable ASCII go
/// as octal escapes.
fn alternate_entry(path: &Path) -> OsString {
    let bytes = path.as_os_str().as_bytes();
    if !bytes.contains(&b':') && !bytes.starts_with(b"\"") {
        return path.as_os_str().to_owned();
    }
    let mut quoted = Vec::with_capacity(bytes.len() + 2);
    quoted.push(b'"');
    for &byte in bytes {
        match byte {
            b'"' | b'\\' => quoted.extend_from_slice(&[b'\\', byte]),
            0x20..=0x7e => quoted.push(byte),
            _ => quoted.extend_from_slice(format!("\\{byte:03o}").as_bytes()),
        }
    }
    quoted.push(b'"');
    OsString::from_vec(quoted)
}

/// Runs a git child to its end and returns its standard output. Standard
/// error goes to the user, so a failure shows the message of git.
///
/// `input` is a short list of revisions. `pack-objects` reads all of its
/// input before it writes output, so writing it first cannot block on a
/// full output pipe.
fn run(step: Step, mut command: Command, input: Option<&[u8]>) -> Result<Vec<u8>, SnapshotError> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = command
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|source| SnapshotError::Spawn { step, source })?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().expect("stdin is piped above");
        stdin
            .write_all(input)
            .map_err(|source| SnapshotError::Spawn { step, source })?;
    }
    let output = child
        .wait_with_output()
        .map_err(|source| SnapshotError::Spawn { step, source })?;
    if !output.status.success() {
        return Err(SnapshotError::Git {
            step,
            status: output.status,
        });
    }
    Ok(output.stdout)
}

/// The object name that `write-tree` and `commit-tree` print on one line.
fn object_id(step: Step, output: &[u8]) -> Result<CommitId, SnapshotError> {
    let text = str::from_utf8(output).map_err(|_| SnapshotError::Output(step))?;
    let line = text.strip_suffix('\n').ok_or(SnapshotError::Output(step))?;
    CommitId::parse(line).map_err(|source| SnapshotError::ObjectId { step, source })
}

/// The git call of a snapshot or a pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Discover,
    Add,
    WriteTree,
    CommitTree,
    Helper,
    Pack,
    FindMissing,
}

impl Step {
    const fn action(self) -> &'static str {
        match self {
            Self::Discover => "find the git folders (git rev-parse)",
            Self::Add => "hash the working tree (git add -A)",
            Self::WriteTree => "write the snapshot tree (git write-tree)",
            Self::CommitTree => "write the snapshot commit (git commit-tree)",
            Self::Helper => "write the delta base commit (git commit-tree)",
            Self::Pack => "build the pack (git pack-objects)",
            Self::FindMissing => "look for missing objects (git rev-list --missing=print)",
        }
    }
}

/// A snapshot or a pack that the client cannot make.
#[derive(Debug)]
pub enum SnapshotError {
    /// git did not start, or its pipes failed.
    Spawn { step: Step, source: io::Error },
    /// git failed; it printed the reason on standard error.
    Git { step: Step, status: ExitStatus },
    /// git printed an unexpected output.
    Output(Step),
    /// git printed no valid object name.
    ObjectId { step: Step, source: CommitIdError },
    /// A folder of the tool state cannot be created.
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
}

impl Display for SnapshotError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { step, .. } => write!(f, "cannot run git to {}", step.action()),
            Self::Git { step, status } => write!(f, "cannot {}: git {status}", step.action()),
            Self::Output(step) | Self::ObjectId { step, .. } => {
                write!(f, "unexpected output of git to {}", step.action())
            }
            Self::Io { action, path, .. } => write!(f, "cannot {action} at {}", path.display()),
        }
    }
}

impl Error for SnapshotError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Spawn { source, .. } | Self::Io { source, .. } => Some(source),
            Self::ObjectId { source, .. } => Some(source),
            Self::Git { .. } | Self::Output(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod tests;
