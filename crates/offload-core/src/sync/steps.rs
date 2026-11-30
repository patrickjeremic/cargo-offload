//! Script steps that apply a snapshot pack on the remote host.
//!
//! See `docs/sync.md`, sections "Apply on the remote host" and "Confirmed
//! state". Every value goes into the step text as a [`ShellWord`]; the rest
//! is fixed text of this module.

use std::{
    error::Error,
    fmt::{self, Display, Formatter, Write},
};

use crate::{
    QuoteError, Repair, RepositoryKey, ScriptBuilder, ScriptCommand, ScriptStep, ShellWord,
    WorktreeKey,
};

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

/// The remote folders of one worktree and of its repository, and the
/// steps that sync a snapshot into them.
///
/// The layout follows `docs/architecture.md`, section "Remote layout":
/// `repos/<repository key>/repo.git` and `ws/<worktree key>/` with
/// `index`, `src/`, and `last-use`.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::{
///     ClientId, CommitId, RemoteScript, RepositoryKey, ScriptCommand, ShellWord, SourceSync,
///     SyncPlan, WorktreeKey,
/// };
///
/// let client = ClientId::from_bytes([7; ClientId::LEN]);
/// let repository = RepositoryKey::new(client, Path::new("/home/me/project/.git"))?;
/// let worktree = WorktreeKey::new(client, Path::new("/home/me/project"))?;
/// let sync = SourceSync::new(".cache/cargo-offload", &repository, &worktree)?;
/// let snapshot = CommitId::parse("8c0fa1fb714f871705960b82b588a39cc75e2693")?;
///
/// let builder = RemoteScript::builder(
///     sync.workspace(),
///     sync.work_dir(),
///     ScriptCommand::new(ShellWord::quote("cargo")?),
/// );
/// let script = sync.apply_to(builder, &SyncPlan::new(snapshot, [])).build();
/// assert!(script.reads_pack());
/// assert!(script.as_str().contains("read-tree"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct SourceSync {
    repo_parent: ShellWord,
    repo: ShellWord,
    git_dir: ShellWord,
    workspace: ShellWord,
    work_dir: ShellWord,
    index: ShellWord,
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
    ) -> Result<Self, QuoteError> {
        assert!(
            !root.is_empty(),
            "the remote state folder is a fixed path or a test folder, never empty"
        );
        let repo_parent = format!("{root}/repos/{}", repository.as_str());
        let repo = format!("{repo_parent}/repo.git");
        let workspace = format!("{root}/ws/{}", worktree.as_str());
        Ok(Self {
            git_dir: ShellWord::quote(&format!("--git-dir={repo}"))?,
            repo_parent: ShellWord::quote(&repo_parent)?,
            repo: ShellWord::quote(&repo)?,
            work_dir: ShellWord::quote(&format!("{workspace}/src"))?,
            index: ShellWord::quote(&format!("{workspace}/index"))?,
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

    /// Adds the sync of `plan` to a script: a guard that creates the bare
    /// repository and checks the assumed snapshots, the pack reader when
    /// the plan [needs a pack](SyncPlan::needs_pack), and the steps that
    /// write the snapshot into the work tree.
    pub fn apply_to(&self, builder: ScriptBuilder, plan: &SyncPlan) -> ScriptBuilder {
        let builder = builder.guard(self.guard(plan.assumed()));
        let builder = if plan.needs_pack() {
            builder.pack_reader(self.pack_reader())
        } else {
            builder
        };
        builder.after_pack(self.apply(plan.snapshot()))
    }

    /// Creates `repo.git` when it is absent, then answers `stale tree` when
    /// it lacks an assumed snapshot.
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
    fn guard(&self, assumed: &[CommitId]) -> ScriptStep {
        let parent = self.repo_parent.as_str();
        let repo = self.repo.as_str();
        let mut text = String::new();
        writeln!(
            text,
            "if [ ! -d {repo} ]; then\n  mkdir -p -- {parent}\n  \
             git init -q --bare -- {parent}/init.\"$$\"\n  \
             mv -- {parent}/init.\"$$\" {repo} 2>/dev/null || :\n  \
             rm -rf -- {parent}/init.\"$$\" {repo}/init.\"$$\"\nfi"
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
    /// work tree, and runs the automatic housekeeping of git.
    ///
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
    /// - `gc --auto` uses the built-in thresholds of git and sets no
    ///   `gc.*` option (D-024).
    /// - `last-use` gives the age that `cargo offload gc` reads (D-014).
    fn apply(&self, snapshot: &CommitId) -> ScriptStep {
        let git_dir = &self.git_dir;
        let snapshot = snapshot.word();
        let text = format!(
            "git {git_dir} update-ref {offload_ref} {snapshot}\n\
             mkdir -p -- {work_dir}\n\
             if [ -L {work_dir}/target ]; then rm -f -- {work_dir}/target; fi\n\
             GIT_INDEX_FILE={index} GIT_WORK_TREE={work_dir} git {git_dir} read-tree --reset -u {snapshot}\n\
             git {git_dir} gc --auto --quiet\n\
             touch -- {last_use}\n",
            offload_ref = self.offload_ref,
            work_dir = self.work_dir,
            index = self.index,
            last_use = self.last_use,
        );
        ScriptStep::trusted(text)
    }
}

fn word(value: &'static str) -> ShellWord {
    ShellWord::quote(value).expect("fixed words hold no NUL byte")
}

#[cfg(test)]
#[path = "steps_tests.rs"]
mod tests;
