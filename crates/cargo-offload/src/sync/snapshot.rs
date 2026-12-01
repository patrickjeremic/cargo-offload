//! Git snapshots of the working tree and the packs that carry them.
//!
//! See `docs/sync.md`, sections "Snapshot" and "Transfer". The tool keeps
//! its own object folder in the common git dir and its own index in the git
//! dir of the worktree. git reads them through variables that the tool sets
//! on each child process only, never in its own environment. The client
//! runs no command that writes a ref of the user repository.

use std::{
    collections::BTreeSet,
    error::Error,
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    iter,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    str,
};

use offload_core::{
    CommitId, CommitIdError, FileTimes, MetadataError, ObjectFormat, OutsideItems, OutsideTree,
    SyncPlan, TimeScope,
};

use super::{
    outside::outside_sources,
    source::{Source, SourceGit, Walk},
};
use crate::{cli::Host, sync::confirmed::ConfirmedSnapshots};

/// Folder of the tool state inside a git dir.
const TOOL_DIR: &str = "cargo-offload/v1";

/// The exit code of git after a fatal error (`die()`).
pub(super) const GIT_FATAL: i32 = 128;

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

/// The settings that keep git from changing the content that it hashes, so
/// the snapshot holds the bytes on disk: no line-ending conversion of
/// `core.autocrlf`, and no attributes file of the user (`/dev/null` is
/// empty). The attributes of the work tree go through `GIT_ATTR_SOURCE`.
const RAW_CONTENT: [&str; 4] = [
    "-c",
    "core.autocrlf=false",
    "-c",
    "core.attributesFile=/dev/null",
];

/// The empty tree of each object format, which `GIT_ATTR_SOURCE` names, so
/// git reads the attributes of no `.gitattributes` file. Check with
/// `git hash-object -t tree /dev/null` in a repository of the format.
const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const EMPTY_TREE_SHA256: &str = "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

/// The file that marks a cache folder after the Cache Directory Tagging
/// Specification (<https://bford.info/cachedir/>). Cargo writes it into a
/// target folder that Cargo itself creates, and the target sync writes it
/// into every local target folder.
pub(crate) const CACHE_TAG: &str = "CACHEDIR.TAG";

/// The first bytes of a `CACHEDIR.TAG` after the specification;
/// `tar --exclude-caches` checks the same bytes. Check with
/// `head -c 43 target/CACHEDIR.TAG` of a folder that Cargo created.
pub(crate) const CACHE_TAG_SIGNATURE: &[u8; 43] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// The git folders of one worktree.
#[derive(Debug)]
pub struct Repository {
    worktree: PathBuf,
    git_dir: PathBuf,
    common_git_dir: PathBuf,
    user_objects: PathBuf,
    object_format: ObjectFormat,
    /// The empty tree of `object_format`.
    empty_tree: &'static str,
    /// Starts each git child; tests isolate it from the git configuration
    /// of the host.
    git: fn() -> Command,
}

/// Rejects an outside folder that is the local home or one of its ancestors:
/// its snapshot would capture the whole home. Descendants of home are allowed.
pub(super) fn reject_home_capture(
    home: Option<&Path>,
    outside: &OutsideItems,
) -> Result<(), SnapshotError> {
    let Some(home) = home else {
        return Ok(());
    };
    if let Some(path) = outside
        .binds()
        .iter()
        .find(|folder| home.starts_with(folder))
    {
        return Err(SnapshotError::OutsidePathContainsHome(path.clone()));
    }
    Ok(())
}

impl Repository {
    /// Finds the worktree that contains `dir`.
    pub fn discover(dir: &Path) -> Result<Self, SnapshotError> {
        Self::discover_with(dir, || Command::new("git"))
    }

    pub(crate) fn discover_with(dir: &Path, git: fn() -> Command) -> Result<Self, SnapshotError> {
        let output = run(Step::Discover, Self::rev_parse(dir, git), None)?;
        Self::parse(&output, git)
    }

    /// The repository whose work tree holds `dir`, or `None` when git finds
    /// none. Unlike [`Repository::discover_with`], git prints nothing: a
    /// folder in no repository is an expected answer here.
    pub(crate) fn find(dir: &Path, git: fn() -> Command) -> Result<Option<Self>, SnapshotError> {
        let output = Self::rev_parse(dir, git)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|source| SnapshotError::Spawn {
                step: Step::Discover,
                source,
            })?;
        if !output.status.success() {
            return Ok(None);
        }
        Self::parse(&output.stdout, git).map(Some)
    }

    /// `git rev-parse` in `dir` for the folders of its repository.
    fn rev_parse(dir: &Path, git: fn() -> Command) -> Command {
        let mut command = git();
        command.current_dir(dir).args([
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
            "--git-path",
            "objects",
            "--show-object-format",
            "--show-toplevel",
        ]);
        command
    }

    /// The repository from the `output` of [`Repository::rev_parse`].
    fn parse(output: &[u8], git: fn() -> Command) -> Result<Self, SnapshotError> {
        // One line for each value. A path with a newline gives a different
        // line count and is rejected.
        let lines: Vec<&[u8]> = output
            .strip_suffix(b"\n")
            .unwrap_or(output)
            .split(|&byte| byte == b'\n')
            .collect();
        let [git_dir, common_git_dir, user_objects, format, worktree] = lines[..] else {
            return Err(SnapshotError::Output(Step::Discover));
        };
        let (object_format, empty_tree) = match format {
            b"sha1" => (ObjectFormat::Sha1, EMPTY_TREE_SHA1),
            b"sha256" => (ObjectFormat::Sha256, EMPTY_TREE_SHA256),
            _ => return Err(SnapshotError::Output(Step::Discover)),
        };
        let path = |bytes: &[u8]| PathBuf::from(OsStr::from_bytes(bytes));
        let repository = Self {
            worktree: path(worktree),
            git_dir: path(git_dir),
            common_git_dir: path(common_git_dir),
            user_objects: path(user_objects),
            object_format,
            empty_tree,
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

    /// The object format that remote git folders must use (D-057).
    #[inline]
    pub const fn object_format(&self) -> ObjectFormat {
        self.object_format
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

    /// Takes a snapshot of the files on disk: tracked files, also those
    /// that an ignore rule matches, with their staged and unstaged changes,
    /// and untracked files that git does not ignore, with the files of each
    /// nested repository joined in as
    /// regular files (see `source`). The refs, the index, and the object
    /// folder of the user stay unchanged.
    ///
    /// git hashes the bytes on disk: no attribute applies, so no clean
    /// filter (Git LFS, git-crypt), no line-ending conversion, and no
    /// `ident` changes what the remote host builds.
    ///
    /// The snapshot never holds a Cargo target folder. `known_targets` are
    /// the folders, relative to the worktree, that the client knows as
    /// target folders (D-040).
    ///
    /// With `outside` paths, the snapshot commit has one parent: a commit
    /// of the outside tree, which holds each outside path at its absolute
    /// path without the leading `/`.
    ///
    /// The snapshot carries the local times of the files of `scope`
    /// (D-043), read before `git add` reads their content. `home` is the
    /// local home folder, used to reject an outside path that contains it.
    pub fn snapshot(
        &self,
        known_targets: &[PathBuf],
        scope: TimeScope,
        home: Option<&Path>,
        outside: &OutsideItems,
    ) -> Result<Snapshot, SnapshotError> {
        reject_home_capture(home, outside)?;
        for dir in [self.tool_objects(), self.sources_dir()] {
            fs::create_dir_all(&dir).map_err(|source| SnapshotError::Io {
                action: "create the snapshot folder",
                path: dir.clone(),
                source,
            })?;
        }
        let mut walk = Walk::new(self, scope);
        let mut times = FileTimes::new(scope);
        let worktree = Source::new(
            self.worktree.clone(),
            SourceGit::Found,
            self.tool_index(),
            Vec::new(),
        );
        let tree = walk.tree(&worktree, known_targets, Path::new(""), &mut times)?;

        let outside = if outside.is_empty() {
            None
        } else {
            let mut outside_times = FileTimes::new(scope);
            let mut grafts = Vec::new();
            for source in outside_sources(&mut walk, self, outside)? {
                let prefix = source
                    .root()
                    .strip_prefix("/")
                    .expect("an outside path is absolute")
                    .to_path_buf();
                let tree = walk.tree(&source, &[], &prefix, &mut outside_times)?;
                grafts.push((prefix, tree));
            }
            let tree = walk.join(None, &grafts)?;
            let commit = self.commit_tree(&tree, "cargo-offload outside paths", &[])?;
            Some(OutsideTree::new(commit, outside_times))
        };

        let parents: Vec<&CommitId> = outside.iter().map(OutsideTree::commit).collect();
        let commit = self.commit_tree(&tree, "cargo-offload snapshot", &parents)?;
        let (objects, used) = walk.into_objects();
        self.remove_unused_sources(&used)?;
        Ok(Snapshot {
            commit,
            times,
            outside,
            objects: ObjectFolders(objects),
        })
    }

    /// A tool commit of `tree` with `parents`.
    fn commit_tree(
        &self,
        tree: &CommitId,
        message: &str,
        parents: &[&CommitId],
    ) -> Result<CommitId, SnapshotError> {
        let mut commit_tree = self.tool_git(&[]);
        commit_tree
            .envs(COMMIT_ENV)
            .args(["commit-tree", "--no-gpg-sign", "-m", message])
            .arg(tree.as_str());
        for parent in parents {
            commit_tree.arg("-p").arg(parent.as_str());
        }
        object_id(Step::CommitTree, &run(Step::CommitTree, commit_tree, None)?)
    }

    /// Removes the indexes of the sources that the snapshot did not use, so
    /// a source that comes back starts with a new index, and the remote
    /// work tree gets the times of all its files.
    fn remove_unused_sources(&self, used: &BTreeSet<String>) -> Result<(), SnapshotError> {
        let dir = self.sources_dir();
        let io = |source| SnapshotError::Io {
            action: "remove an unused source index",
            path: dir.clone(),
            source,
        };
        for entry in fs::read_dir(&dir).map_err(io)? {
            let entry = entry.map_err(io)?;
            let unused = entry
                .file_name()
                .to_str()
                .is_none_or(|key| !used.contains(key));
            if unused {
                fs::remove_dir_all(entry.path()).map_err(io)?;
            }
        }
        Ok(())
    }

    /// The pack of `plan`, or `None` when the plan
    /// [needs no pack](SyncPlan::needs_pack). `objects` are the object
    /// folders of the snapshot.
    ///
    /// Without assumed snapshots, the pack holds all objects of the
    /// snapshot. Otherwise a helper commit with the tree of the snapshot
    /// and one parent for each assumed snapshot gives git the parent edges
    /// it needs for deltas against the remote objects. The parents of the
    /// assumed snapshots, the commits of their outside trees, are parents
    /// of the helper as well, so a changed outside file goes as a delta
    /// too. The pack then holds the snapshot, the helper, and the changed
    /// trees and blobs, the blobs as deltas where possible. No ref points
    /// to the helper, so a prune removes it.
    ///
    /// When git fails with exit code 128 because the user's `git gc`
    /// removed an object that the snapshot or an assumed snapshot names,
    /// the error says so.
    pub fn pack(
        &self,
        plan: &SyncPlan,
        objects: &ObjectFolders,
    ) -> Result<Option<Vec<u8>>, SnapshotError> {
        if !plan.needs_pack() {
            return Ok(None);
        }
        let snapshot = plan.snapshot();
        let mut revisions = format!("{snapshot}\n");
        let result = if plan.assumed().is_empty() {
            Ok(())
        } else {
            self.helper(plan, objects).map(|helper| {
                revisions.push_str(&format!("{helper}\n"));
                for assumed in plan.assumed() {
                    revisions.push_str(&format!("^{assumed}\n"));
                }
            })
        };
        let result = result.and_then(|()| {
            let mut pack = self.tool_git(&objects.0);
            pack.args(["pack-objects", "--revs", "--thin", "--stdout", "-q"]);
            run(Step::Pack, pack, Some(revisions.as_bytes()))
        });
        match result {
            Ok(pack) => Ok(Some(pack)),
            Err(error @ SnapshotError::Git { status, .. }) if status.code() == Some(GIT_FATAL) => {
                let revisions: Vec<&str> = iter::once(snapshot)
                    .chain(plan.assumed())
                    .map(CommitId::as_str)
                    .collect();
                if self.missing(&objects.0, &revisions)? {
                    Err(SnapshotError::LostObject)
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Whether an object of `revisions` is in no object folder: `rev-list
    /// --objects --missing=print` prints each missing object with a
    /// leading `?`. The check reads no message of git.
    pub(super) fn missing(
        &self,
        objects: &[PathBuf],
        revisions: &[&str],
    ) -> Result<bool, SnapshotError> {
        let mut rev_list = self.tool_git(objects);
        rev_list
            .args(["rev-list", "--objects", "--missing=print"])
            .args(revisions);
        let listing = run(Step::FindMissing, rev_list, None)?;
        Ok(listing
            .split(|&byte| byte == b'\n')
            .any(|line| line.starts_with(b"?")))
    }

    /// The helper commit of `plan`: the tree of the snapshot, with the
    /// assumed snapshots and their parents as parents.
    fn helper(&self, plan: &SyncPlan, objects: &ObjectFolders) -> Result<CommitId, SnapshotError> {
        let mut parents = self.tool_git(&objects.0);
        parents
            .args(["rev-list", "--no-walk", "--parents"])
            .args(plan.assumed().iter().map(CommitId::as_str));
        let listing = run(Step::Helper, parents, None)?;
        let text = str::from_utf8(&listing).map_err(|_| SnapshotError::Output(Step::Helper))?;
        let mut helper = self.tool_git(&objects.0);
        helper
            .envs(COMMIT_ENV)
            .args([
                "commit-tree",
                "--no-gpg-sign",
                "-m",
                "cargo-offload delta base",
            ])
            .arg(format!("{}^{{tree}}", plan.snapshot()));
        let mut seen = BTreeSet::new();
        for commit in text.split_ascii_whitespace() {
            if seen.insert(commit) {
                helper.arg("-p").arg(commit);
            }
        }
        object_id(Step::Helper, &run(Step::Helper, helper, None)?)
    }

    /// Whether `error` comes from an object that the tool state names but
    /// no object folder holds. `git gc` of the user removes objects that no
    /// ref of the user reaches, also when a tool index or a confirmed
    /// snapshot still names them. The snapshot and the pack check for it
    /// when git dies with exit code 128 (see `Walk::write_tree` and
    /// [`Repository::pack`]).
    #[inline]
    pub const fn lost_object(error: &SnapshotError) -> bool {
        matches!(error, SnapshotError::LostObject)
    }

    /// Deletes the tool index and the indexes of the other sources. The
    /// next snapshot hashes every file again and stores each object that
    /// no object folder holds.
    pub fn reset_index(&self) -> Result<(), SnapshotError> {
        let index = self.tool_index();
        match fs::remove_file(&index) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(source) => {
                return Err(SnapshotError::Io {
                    action: "remove the snapshot index",
                    path: index,
                    source,
                });
            }
        }
        let sources = self.sources_dir();
        match fs::remove_dir_all(&sources) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(SnapshotError::Io {
                action: "remove the source indexes",
                path: sources,
                source,
            }),
        }
    }

    pub(super) fn user_objects(&self) -> &Path {
        &self.user_objects
    }

    pub(super) fn git_fn(&self) -> fn() -> Command {
        self.git
    }

    /// The folder of the indexes of the other sources, for this worktree.
    pub(super) fn sources_dir(&self) -> PathBuf {
        self.git_dir.join(TOOL_DIR).join("sources")
    }

    /// The index that joins the trees of the sources.
    pub(super) fn join_index(&self) -> PathBuf {
        self.git_dir.join(TOOL_DIR).join("join-index")
    }

    fn tool_objects(&self) -> PathBuf {
        self.common_git_dir.join(TOOL_DIR).join("objects")
    }

    fn tool_index(&self) -> PathBuf {
        self.git_dir.join(TOOL_DIR).join("index")
    }

    /// A git child in the worktree that reads and writes the tool index and
    /// the tool object folder, and reads the user objects and `objects` as
    /// alternates. It hashes the raw content of the files (`RAW_CONTENT`,
    /// `GIT_ATTR_SOURCE`).
    pub(super) fn tool_git(&self, objects: &[PathBuf]) -> Command {
        let mut alternates = alternate_entry(&self.user_objects);
        for folder in objects
            .iter()
            .filter(|folder| **folder != self.user_objects)
        {
            alternates.push(":");
            alternates.push(alternate_entry(folder));
        }
        let mut command = (self.git)();
        command
            .current_dir(&self.worktree)
            .args(RAW_CONTENT)
            .env("GIT_ATTR_SOURCE", self.empty_tree)
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_INDEX_FILE", self.tool_index())
            .env("GIT_OBJECT_DIRECTORY", self.tool_objects())
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", alternates);
        command
    }
}

/// Whether the folder `dir` holds a `CACHEDIR.TAG` with the signature.
pub(crate) fn is_tagged(dir: &Path) -> bool {
    let mut head = [0; CACHE_TAG_SIGNATURE.len()];
    File::open(dir.join(CACHE_TAG))
        .and_then(|mut tag| tag.read_exact(&mut head))
        .is_ok_and(|()| &head == CACHE_TAG_SIGNATURE)
}

/// A snapshot commit, the local times of its files, the tree of its
/// outside paths, and the object folders that its pack reads.
#[derive(Debug)]
pub struct Snapshot {
    pub commit: CommitId,
    pub times: FileTimes,
    pub outside: Option<OutsideTree>,
    pub objects: ObjectFolders,
}

/// The object folders of the repositories of a snapshot, besides the tool
/// objects: the pack reads the blobs that a user repository holds from
/// them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectFolders(Vec<PathBuf>);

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
pub(super) fn run(
    step: Step,
    mut command: Command,
    input: Option<&[u8]>,
) -> Result<Vec<u8>, SnapshotError> {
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
pub(super) fn object_id(step: Step, output: &[u8]) -> Result<CommitId, SnapshotError> {
    let text = str::from_utf8(output).map_err(|_| SnapshotError::Output(step))?;
    let line = text.strip_suffix('\n').ok_or(SnapshotError::Output(step))?;
    CommitId::parse(line).map_err(|source| SnapshotError::ObjectId { step, source })
}

/// The git call of a snapshot or a pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Discover,
    ListFiles,
    ChangedFiles,
    Add,
    Unstage,
    WriteTree,
    Join,
    CommitTree,
    Helper,
    Pack,
    FindMissing,
    Metadata,
}

impl Step {
    /// The program of the step.
    const fn program(self) -> &'static str {
        match self {
            Self::Metadata => "cargo",
            Self::Discover
            | Self::ListFiles
            | Self::ChangedFiles
            | Self::Add
            | Self::Unstage
            | Self::WriteTree
            | Self::Join
            | Self::CommitTree
            | Self::Helper
            | Self::Pack
            | Self::FindMissing => "git",
        }
    }

    const fn action(self) -> &'static str {
        match self {
            Self::Discover => "find the git folders (git rev-parse)",
            Self::ListFiles => "list the files of the working tree (git ls-files)",
            Self::ChangedFiles => "list the changed files (git diff-files)",
            Self::Add => "hash the working tree (git add -A)",
            Self::Unstage => "drop the target folders from the snapshot index (git rm --cached)",
            Self::WriteTree => "write the snapshot tree (git write-tree)",
            Self::Join => "join the trees of nested repositories (git read-tree)",
            Self::CommitTree => "write the snapshot commit (git commit-tree)",
            Self::Helper => "write the delta base commit (git commit-tree)",
            Self::Pack => "build the pack (git pack-objects)",
            Self::FindMissing => "look for missing objects (git rev-list --missing=print)",
            Self::Metadata => "find the path dependencies outside the worktree (cargo metadata)",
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
    /// git failed because an object that the tool state names is gone,
    /// probably after `git gc` of the user.
    LostObject,
    /// The local `cargo metadata` printed an output that the client cannot
    /// read.
    Metadata(MetadataError),
    /// An outside path is the local home folder or one of its ancestors.
    OutsidePathContainsHome(PathBuf),
}

impl Display for SnapshotError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { step, .. } => {
                write!(f, "cannot run {} to {}", step.program(), step.action())
            }
            Self::Git { step, status } => {
                write!(f, "cannot {}: {} {status}", step.action(), step.program())
            }
            Self::Output(step) | Self::ObjectId { step, .. } => {
                write!(
                    f,
                    "unexpected output of {} to {}",
                    step.program(),
                    step.action()
                )
            }
            Self::Io { action, path, .. } => write!(f, "cannot {action} at {}", path.display()),
            Self::LostObject => f.write_str("an object of the snapshot state is gone"),
            Self::Metadata(_) => write!(f, "cannot {}", Step::Metadata.action()),
            Self::OutsidePathContainsHome(path) => write!(
                f,
                "outside path dependency {} is the local home folder or its ancestor; \
                 snapshotting it would capture the whole home",
                path.display()
            ),
        }
    }
}

impl Error for SnapshotError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Spawn { source, .. } | Self::Io { source, .. } => Some(source),
            Self::ObjectId { source, .. } => Some(source),
            Self::Metadata(source) => Some(source),
            Self::Git { .. }
            | Self::Output(_)
            | Self::LostObject
            | Self::OutsidePathContainsHome(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod tests;
