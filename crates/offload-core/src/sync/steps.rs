//! Script steps that apply a snapshot pack on the remote host.
//!
//! See `docs/sync.md`, sections "Apply on the remote host" and "Confirmed
//! state". Every value goes into the step text as a [`ShellWord`]; the rest
//! is fixed text of this module.

use std::{
    error::Error,
    fmt::{self, Display, Formatter, Write},
};

use super::file_times::{FileTimes, TimeScope};
use crate::{
    QuoteError, Repair, RepositoryKey, ScriptBuilder, ScriptCommand, ScriptStep, ShellWord,
    WorktreeKey,
};

/// The content of the file-time version file of a current workspace once
/// its work tree has had the local times of all its files and has its git
/// folder (D-043). A fresh workspace has no file-time version file.
const WORKSPACE_VERSION: &str = "1";

/// The start of a git command of the checkout that writes the bytes of the
/// snapshot as they are, since the client hashed the raw local bytes
/// (`docs/sync.md`, section "Snapshot"): `GIT_ATTR_SOURCE` names the empty
/// tree, so git reads no `.gitattributes` file of the work tree, and the
/// options turn off the line-ending conversion of `core.autocrlf` and the
/// attributes file of the user. `attr_source` holds the empty tree of the
/// object format of `repo.git`. A git before 2.41 does not know
/// `GIT_ATTR_SOURCE` and applies the attributes of the work tree.
const RAW_GIT: &str = "GIT_ATTR_SOURCE=\"$attr_source\" GIT_ATTR_NOSYSTEM=1 git \
                       -c core.autocrlf=false -c core.attributesFile=/dev/null";

/// The ID of a snapshot commit: the lowercase hex object name that git
/// prints, 40 characters for SHA-1 and 64 for SHA-256 repositories.
///
/// ```
/// use offload_core::CommitId;
///
/// let id = CommitId::parse("21e9ae40bd8a8a983fd858d9a253887f37d219e0")?;
/// assert_eq!(id.as_str().len(), 40);
/// assert!(CommitId::parse("--all").is_err());
/// # Ok::<(), offload_core::CommitIdError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommitId(String);

impl CommitId {
    const SHA1_LEN: usize = 40;
    const SHA256_LEN: usize = 64;

    /// Checks one object name, without a trailing newline.
    ///
    /// # Errors
    ///
    /// [`CommitIdError`] when `text` is not 40 or 64 lowercase hex
    /// characters. Such a value could be read by git as an option or a
    /// revision expression.
    pub fn parse(text: &str) -> Result<Self, CommitIdError> {
        let hex = text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if !hex || !matches!(text.len(), Self::SHA1_LEN | Self::SHA256_LEN) {
            return Err(CommitIdError(text.to_owned()));
        }
        Ok(Self(text.to_owned()))
    }

    /// The object name.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn word(&self) -> ShellWord {
        ShellWord::quote(&self.0).expect("a commit ID is hex, so it has no NUL byte")
    }
}

impl Display for CommitId {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A value that is not a commit ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitIdError(String);

impl Display for CommitIdError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "not a git object name: {:?}", self.0)
    }
}

impl Error for CommitIdError {}

/// The object format of a git repository (D-057).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFormat {
    Sha1,
    Sha256,
}

impl ObjectFormat {
    /// The name that `git init --object-format` and git configuration use.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
        }
    }

    /// The `config` file of a worktree git folder in this format.
    fn worktree_config(self) -> &'static str {
        match self {
            Self::Sha1 => "[core]\\n\\trepositoryformatversion = 0\\n\\tbare = false\\n",
            Self::Sha256 => {
                "[core]\\n\\trepositoryformatversion = 1\\n\\tbare = false\\n\
                 [extensions]\\n\\tobjectFormat = sha256\\n"
            }
        }
    }
}

/// What one call syncs: the new snapshot, and the snapshots that the
/// client assumes the remote repository has.
///
/// The assumed snapshots are the confirmed snapshots of all worktrees of
/// the repository on this host (D-019). The pack excludes them; the remote
/// script checks that it has each of them.
///
/// ```
/// use offload_core::{CommitId, SyncPlan};
///
/// let old = CommitId::parse("21e9ae40bd8a8a983fd858d9a253887f37d219e0")?;
/// let new = CommitId::parse("8c0fa1fb714f871705960b82b588a39cc75e2693")?;
/// assert!(SyncPlan::new(new.clone(), [old.clone()]).needs_pack());
/// assert!(!SyncPlan::new(new.clone(), [old, new]).needs_pack());
/// # Ok::<(), offload_core::CommitIdError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncPlan {
    snapshot: CommitId,
    /// Sorted and without duplicates.
    assumed: Vec<CommitId>,
}

impl SyncPlan {
    /// Syncs `snapshot`, assuming that the remote repository has `assumed`.
    /// An empty `assumed` means a full pack.
    #[must_use]
    pub fn new(snapshot: CommitId, assumed: impl IntoIterator<Item = CommitId>) -> Self {
        let mut assumed: Vec<CommitId> = assumed.into_iter().collect();
        assumed.sort_unstable();
        assumed.dedup();
        Self { snapshot, assumed }
    }

    /// The snapshot that the work tree receives.
    #[inline]
    #[must_use]
    pub fn snapshot(&self) -> &CommitId {
        &self.snapshot
    }

    /// The snapshots that the remote repository must have, sorted and
    /// without duplicates.
    #[inline]
    #[must_use]
    pub fn assumed(&self) -> &[CommitId] {
        &self.assumed
    }

    /// Whether the call carries a pack. When the snapshot is itself
    /// assumed, the remote repository already has all its objects, so the
    /// call sends none.
    #[must_use]
    pub fn needs_pack(&self) -> bool {
        self.assumed.binary_search(&self.snapshot).is_err()
    }
}

/// The tree of the outside paths of a snapshot (`docs/sync.md`, section
/// "Path dependencies outside the repository"): a commit whose tree holds
/// each outside path at its absolute local path without the leading `/`,
/// and the local times of its files. The snapshot commit names it as its
/// parent, so a pack of the snapshot carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutsideTree {
    commit: CommitId,
    times: FileTimes,
}

impl OutsideTree {
    /// The outside tree of the commit `commit`, with the local `times` of
    /// its files, relative to the top of the tree.
    #[must_use]
    pub const fn new(commit: CommitId, times: FileTimes) -> Self {
        Self { commit, times }
    }

    /// The commit of the tree.
    #[inline]
    #[must_use]
    pub const fn commit(&self) -> &CommitId {
        &self.commit
    }
}

/// The remote folders of one worktree and of its repository, and the
/// steps that sync a snapshot into them.
///
/// The layout follows `docs/architecture.md`, section "Remote layout":
/// `repos/v1/<repository key>/repo.git` and `ws/<worktree key>/` with `git/`,
/// `src/`, `version`, and `last-use`.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::{
///     ClientId, CommitId, FileTimes, ObjectFormat, RemoteScript, RepositoryKey, ScriptCommand,
///     ShellWord, SourceSync, SyncPlan, TimeScope, WorktreeKey,
/// };
///
/// let client = ClientId::from_bytes([7; ClientId::LEN]);
/// let repository = RepositoryKey::new(client, Path::new("/home/me/project/.git"))?;
/// let worktree = WorktreeKey::new(client, Path::new("/home/me/project"))?;
/// let sync = SourceSync::new(
///     ".cache/cargo-offload",
///     &repository,
///     &worktree,
///     ObjectFormat::Sha1,
/// )?;
/// let snapshot = CommitId::parse("8c0fa1fb714f871705960b82b588a39cc75e2693")?;
///
/// let builder = RemoteScript::builder(
///     sync.workspace(),
///     sync.work_dir(),
///     ScriptCommand::new(ShellWord::quote("cargo")?),
/// );
/// let times = FileTimes::new(TimeScope::All);
/// let script = sync.apply_to(builder, &SyncPlan::new(snapshot, []), &times, None).build();
/// assert!(script.reads_pack());
/// assert!(script.as_str().contains("read-tree"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct SourceSync {
    object_format: ObjectFormat,
    repo_parent: ShellWord,
    repo: ShellWord,
    git_dir: ShellWord,
    workspace: ShellWord,
    work_dir: ShellWord,
    /// The git folder of the work tree, which its `.git` file names.
    tree_git: ShellWord,
    /// The index of the work tree, in `tree_git`.
    tree_index: ShellWord,
    /// The folder of the outside paths of the snapshot, and its index.
    outside_dir: ShellWord,
    outside_index: ShellWord,
    /// The object folder of `repo.git`, relative to the object folder of
    /// `tree_git`, as `objects/info/alternates` names it.
    alternate: ShellWord,
    version: ShellWord,
    last_use: ShellWord,
    offload_ref: ShellWord,
}

impl SourceSync {
    /// The folders under `root`, the remote state folder. A relative
    /// `root` is relative to the home folder of the remote user, where the
    /// script starts.
    ///
    /// # Errors
    ///
    /// [`QuoteError`] when `root` holds a NUL byte.
    ///
    /// # Panics
    ///
    /// When `root` is empty: the paths would then start at `/`.
    pub fn new(
        root: &str,
        repository: &RepositoryKey,
        worktree: &WorktreeKey,
        object_format: ObjectFormat,
    ) -> Result<Self, QuoteError> {
        assert!(
            !root.is_empty(),
            "the remote state folder is a fixed path or a test folder, never empty"
        );
        let repo_parent = format!("{root}/repos/v1/{}", repository.as_str());
        let repo = format!("{repo_parent}/repo.git");
        let workspace = format!("{root}/ws/{}", worktree.as_str());
        Ok(Self {
            object_format,
            git_dir: ShellWord::quote(&format!("--git-dir={repo}"))?,
            repo_parent: ShellWord::quote(&repo_parent)?,
            repo: ShellWord::quote(&repo)?,
            work_dir: ShellWord::quote(&format!("{workspace}/src"))?,
            tree_git: ShellWord::quote(&format!("{workspace}/git"))?,
            tree_index: ShellWord::quote(&format!("{workspace}/git/index"))?,
            outside_dir: ShellWord::quote(&format!("{workspace}/outside"))?,
            outside_index: ShellWord::quote(&format!("{workspace}/git/outside-index"))?,
            // From `<root>/ws/<worktree key>/git/objects` up to `<root>`.
            alternate: ShellWord::quote(&format!(
                "../../../../repos/v1/{}/repo.git/objects",
                repository.as_str()
            ))?,
            version: ShellWord::quote(&format!("{workspace}/version"))?,
            last_use: ShellWord::quote(&format!("{workspace}/last-use"))?,
            workspace: ShellWord::quote(&workspace)?,
            offload_ref: ShellWord::quote(&format!("refs/offload/{}", worktree.as_str()))?,
        })
    }

    /// The workspace folder, for [`RemoteScript::builder`](crate::RemoteScript::builder):
    /// it holds the workspace lock.
    #[must_use]
    pub fn workspace(&self) -> ShellWord {
        self.workspace.clone()
    }

    /// The work tree, where Cargo runs.
    #[must_use]
    pub fn work_dir(&self) -> ShellWord {
        self.work_dir.clone()
    }

    /// Adds the sync of `plan` with the local file `times` to a script: a
    /// guard that creates the bare repository, checks the assumed
    /// snapshots, and answers `stale times` when the work tree needs the
    /// times of all files; the pack reader when the plan [needs a
    /// pack](SyncPlan::needs_pack); and the [source
    /// apply](ScriptBuilder::source_apply) that writes the snapshot into the
    /// work tree, and its `outside` tree, the parent of the snapshot
    /// commit, into the folder of the outside paths. The script holds the
    /// lock of the repository shared from the guard to the ref update, so
    /// the pruning of `cargo offload gc` never runs in between.
    pub fn apply_to(
        &self,
        builder: ScriptBuilder,
        plan: &SyncPlan,
        times: &FileTimes,
        outside: Option<&OutsideTree>,
    ) -> ScriptBuilder {
        let builder = builder.guard(self.guard(plan.assumed(), times.scope()));
        let builder = if plan.needs_pack() {
            builder.pack_reader(self.pack_reader())
        } else {
            builder
        };
        builder.source_apply(
            self.repo_parent.clone(),
            self.apply(plan.snapshot(), times, outside),
        )
    }

    /// Creates `repo.git` when it is absent, then answers `stale tree` when
    /// it lacks an assumed snapshot. With the times of the changed files
    /// only, it answers `stale times` when the workspace has no version
    /// file: its work tree has never had the local times of all its files.
    ///
    /// Two worktrees can create the repository at the same time, and
    /// parallel `git init` calls on one folder fail. Each call therefore
    /// initialises its own folder and renames it into place. `rename(2)`
    /// is atomic, so the first rename wins. A later `mv` either fails on the
    /// non-empty target or moves its folder into the target; both leftovers
    /// are removed.
    ///
    /// The check covers the commit object only. `index-pack` stores only
    /// complete packs, and the ref of each worktree keeps its snapshot
    /// reachable, so a present commit has its tree.
    fn guard(&self, assumed: &[CommitId], scope: TimeScope) -> ScriptStep {
        let parent = self.repo_parent.as_str();
        let repo = self.repo.as_str();
        let mut text = String::new();
        writeln!(
            text,
            "if [ ! -d {repo} ]; then\n  mkdir -p -- {parent}\n  \
             git init -q --bare --object-format={object_format} -- {parent}/init.\"$$\"\n  \
             mv -- {parent}/init.\"$$\" {repo} 2>/dev/null || :\n  \
             rm -rf -- {parent}/init.\"$$\" {repo}/init.\"$$\"\nfi",
            object_format = self.object_format.as_str()
        )
        .expect("writing to a String cannot fail");
        let stale =
            ShellWord::quote(Repair::StaleTree.line()).expect("status lines hold no NUL byte");
        for commit in assumed {
            writeln!(
                text,
                "if ! git {} cat-file -e {}; then\n  printf '%s\\n' {stale}\n  exit 0\nfi",
                self.git_dir,
                commit.word()
            )
            .expect("writing to a String cannot fail");
        }
        match scope {
            TimeScope::Changed => {
                let stale = ShellWord::quote(Repair::StaleTimes.line())
                    .expect("status lines hold no NUL byte");
                writeln!(
                    text,
                    "if [ \"$(cat -- {} 2>/dev/null)\" != {WORKSPACE_VERSION} ]; then\n  \
                     printf '%s\\n' {stale}\n  exit 0\nfi",
                    self.version
                )
                .expect("writing to a String cannot fail");
            }
            TimeScope::All => {}
        }
        ScriptStep::trusted(text)
    }

    /// `git index-pack --stdin --fix-thin` stops at the end of the pack and
    /// adds the delta bases that the thin pack left out.
    fn pack_reader(&self) -> ScriptCommand {
        ScriptCommand::new(word("git"))
            .arg(self.git_dir.clone())
            .arg(word("index-pack"))
            .arg(word("--stdin"))
            .arg(word("--fix-thin"))
    }

    /// Points the ref of this worktree to the snapshot, writes it into the
    /// work tree with its local file `times`, and runs the automatic
    /// housekeeping of git.
    ///
    /// - The git folder `git/` of the workspace makes the work tree a git
    ///   work tree, so remote Cargo lists the package files through git as
    ///   local Cargo does (D-043): `HEAD` names the snapshot, the objects
    ///   come from `repo.git` through `alternates`, and the index is the
    ///   index of this worktree. It is a repository of its own with
    ///   `bare = false`: a folder of `git worktree` reads the configuration
    ///   of the bare `repo.git`, and Cargo then refuses it as bare.
    /// - The `.git` file names the git folder by its absolute path, which
    ///   the namespace shows at the same path. git never writes a path
    ///   `.git` into a tree, so the snapshot never holds it, and
    ///   `read-tree` keeps the untracked file; the step writes it after each
    ///   checkout anyway.
    /// - A symbolic link `target` in the work tree is the managed target
    ///   that mbx placed in an earlier call, often a dangling one after the
    ///   collection of mbx removed its folder. The step removes the link
    ///   itself, never the folder that it leads to, so Cargo creates a
    ///   plain folder (D-045). It runs before `read-tree`, so a link
    ///   `target` of the snapshot comes back.
    /// - `read-tree --reset -u` with the index of this worktree writes only
    ///   the files with changed content, so unchanged files keep their file
    ///   times. It deletes the files that the snapshot removed. It touches
    ///   no shared ref; `git reset --hard` would update `HEAD` of the shared
    ///   repository, so parallel worktrees would fail.
    /// - The checkout writes the bytes of the snapshot, which are the local
    ///   bytes: no attribute and no line-ending setting of the host applies
    ///   (see [`RAW_GIT`]).
    /// - Each file of `times` gets its local time. After the times of all
    ///   files, the version file records it, so later calls send only the
    ///   times of changed files.
    /// - With an `outside` tree, `outside/` of the workspace gets it in the
    ///   same way, with its own index; the namespace shows each outside
    ///   path at its local path from there (D-026). Without one, the folder
    ///   and its index go.
    /// - `gc --auto` uses the built-in thresholds of git and sets no
    ///   `gc.*` option (D-024).
    /// - `last-use` gives the age that `cargo offload gc` reads (D-014).
    fn apply(
        &self,
        snapshot: &CommitId,
        times: &FileTimes,
        outside: Option<&OutsideTree>,
    ) -> ScriptStep {
        let git_dir = &self.git_dir;
        let tree_git = &self.tree_git;
        let snapshot = snapshot.word();
        let mut text = format!(
            "git {git_dir} update-ref {offload_ref} {snapshot}\n\
             attr_source=$(git {git_dir} hash-object -t tree /dev/null)\n\
             mkdir -p -- {work_dir} {tree_git}/objects/info {tree_git}/refs\n\
             printf '%s\\n' {alternate} >{tree_git}/objects/info/alternates\n\
             printf '{tree_config}' >{tree_git}/config\n\
             printf '%s\\n' {snapshot} >{tree_git}/HEAD\n\
             if [ -L {work_dir}/target ]; then rm -f -- {work_dir}/target; fi\n",
            offload_ref = self.offload_ref,
            work_dir = self.work_dir,
            alternate = self.alternate,
            tree_config = self.object_format.worktree_config(),
        );
        self.checkout(
            &mut text,
            &self.tree_index,
            &self.work_dir,
            &snapshot,
            times,
        );
        writeln!(
            text,
            "printf 'gitdir: %s/git\\n' \"$ws\" >{}/.git",
            self.work_dir
        )
        .expect("writing to a String cannot fail");
        match outside {
            Some(outside) => {
                writeln!(text, "mkdir -p -- {}", self.outside_dir)
                    .expect("writing to a String cannot fail");
                self.checkout(
                    &mut text,
                    &self.outside_index,
                    &self.outside_dir,
                    &outside.commit.word(),
                    &outside.times,
                );
            }
            None => writeln!(
                text,
                "rm -rf -- {} {}",
                self.outside_dir, self.outside_index
            )
            .expect("writing to a String cannot fail"),
        }
        match times.scope() {
            TimeScope::All => {
                writeln!(text, "printf '%s\\n' {WORKSPACE_VERSION} >{}", self.version)
                    .expect("writing to a String cannot fail");
            }
            TimeScope::Changed => {}
        }
        writeln!(
            text,
            "git {git_dir} gc --auto --quiet\ntouch -- {}",
            self.last_use
        )
        .expect("writing to a String cannot fail");
        ScriptStep::trusted(text)
    }

    /// Writes `commit` into `work_dir` with the index `index`, and sets the
    /// local file `times` of its files.
    fn checkout(
        &self,
        text: &mut String,
        index: &ShellWord,
        work_dir: &ShellWord,
        commit: &ShellWord,
        times: &FileTimes,
    ) {
        let git_dir = &self.git_dir;
        writeln!(
            text,
            "GIT_INDEX_FILE={index} GIT_WORK_TREE={work_dir} {RAW_GIT} {git_dir} \
             read-tree --reset -u {commit}"
        )
        .expect("writing to a String cannot fail");
        if times.is_empty() {
            return;
        }
        times.push_touches(text, work_dir);
        // The new times make the index entries of these files stale, and
        // `read-tree --reset -u` writes a file with a stale entry again,
        // which would give it the time of the next checkout. The refresh
        // reads only these files and records their times; `-q` keeps it
        // from failing on a file that differs from the index.
        writeln!(
            text,
            "GIT_INDEX_FILE={index} GIT_WORK_TREE={work_dir} {RAW_GIT} {git_dir} \
             update-index -q --refresh"
        )
        .expect("writing to a String cannot fail");
    }
}

fn word(value: &'static str) -> ShellWord {
    ShellWord::quote(value).expect("fixed words hold no NUL byte")
}

#[cfg(test)]
#[path = "steps_tests.rs"]
mod tests;
