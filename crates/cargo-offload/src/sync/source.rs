//! The parts of a snapshot that git hashes on their own: the worktree, each
//! nested repository in it (initialized submodules and other repositories
//! with a work tree of their own), and the outside paths of each repository
//! (see `docs/sync.md`, sections "Submodules" and "Path dependencies
//! outside the repository").
//!
//! `git add` stores a nested repository as a commit pointer (a gitlink),
//! and the remote checkout would leave its folder empty. The snapshot
//! therefore leaves each nested repository out of the tree of its parent,
//! takes its files as a source of their own, and joins the tree of that
//! source into the tree of the parent at its folder. The joined tree holds
//! the files as regular entries, so the remote work tree gets them.

use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

use offload_core::{CommitId, FileTimes, SourceKey, TimeScope};

use super::snapshot::{
    CACHE_TAG, GIT_FATAL, Repository, SnapshotError, Step, is_tagged, object_id, run,
};

/// The lock file that Cargo creates in every profile folder of a target.
const PROFILE_LOCK: &str = ".cargo-lock";

/// The start of the stage of a symbolic link in `git ls-files -s`: its mode.
const SYMLINK_STAGE: &[u8] = b"120000 ";

/// The start of the stage of a gitlink, the commit of a nested repository.
const GITLINK_STAGE: &[u8] = b"160000 ";

/// One set of files that git hashes with one index.
#[derive(Debug)]
pub(super) struct Source {
    /// The folder that the paths of git are relative to.
    root: PathBuf,
    git: SourceGit,
    index: PathBuf,
    /// The paths of the source relative to `root`; empty for all files.
    scope: Vec<PathBuf>,
}

/// How git finds the repository of a source.
#[derive(Debug)]
pub(super) enum SourceGit {
    /// git finds it from the root, the top of its work tree.
    Found,
    /// The files lie in no repository; an empty repository of the tool
    /// (`GIT_DIR`) takes the root as its work tree.
    Tool(PathBuf),
}

impl Source {
    pub(super) const fn new(
        root: PathBuf,
        git: SourceGit,
        index: PathBuf,
        scope: Vec<PathBuf>,
    ) -> Self {
        Self {
            root,
            git,
            index,
            scope,
        }
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }
}

/// The walk of one snapshot over its sources. It collects the local file
/// times of all sources, the object folders that the pack reads, and the
/// keys of the source indexes that the snapshot used.
pub(super) struct Walk<'r> {
    repository: &'r Repository,
    scope: TimeScope,
    /// The object folders of the repositories of the sources. Every git
    /// child reads them as alternates, so a blob that a user repository
    /// holds is never copied into the tool objects.
    objects: Vec<PathBuf>,
    used: BTreeSet<String>,
}

impl<'r> Walk<'r> {
    pub(super) fn new(repository: &'r Repository, scope: TimeScope) -> Self {
        Self {
            repository,
            scope,
            objects: vec![repository.user_objects().to_path_buf()],
            used: BTreeSet::new(),
        }
    }

    /// The object folders that the sources read, for the pack.
    pub(super) fn into_objects(self) -> (Vec<PathBuf>, BTreeSet<String>) {
        (self.objects, self.used)
    }

    /// Adds the object folder of a repository of a source.
    pub(super) fn add_objects(&mut self, objects: &Path) {
        if !self.objects.iter().any(|known| known == objects) {
            self.objects.push(objects.to_path_buf());
        }
    }

    /// The index of a source other than the worktree: one folder of the
    /// tool for each root and scope, `sources/<key>/index`.
    pub(super) fn source_index(
        &mut self,
        root: &Path,
        scope: &[PathBuf],
    ) -> Result<PathBuf, SnapshotError> {
        let key =
            SourceKey::new(root, scope).map_err(|_| SnapshotError::Output(Step::ListFiles))?;
        let dir = self.repository.sources_dir().join(key.as_str());
        fs::create_dir_all(&dir).map_err(|source| SnapshotError::Io {
            action: "create the folder of a source index",
            path: dir.clone(),
            source,
        })?;
        self.used.insert(key.as_str().to_owned());
        Ok(dir.join("index"))
    }

    /// The tree of `source`, with the trees of its nested repositories
    /// joined in. The times of its files go into `times`, below `prefix`.
    /// `known_targets` are target folders relative to the root.
    ///
    /// The snapshot never holds a Cargo target folder, ignored or not, so
    /// the remote work tree never gets one from it (the rules are at
    /// [`target_folders`]). `git add` skips them, so they cost no hashing,
    /// and a file of them in the source index leaves it.
    pub(super) fn tree(
        &mut self,
        source: &Source,
        known_targets: &[PathBuf],
        prefix: &Path,
        times: &mut FileTimes,
    ) -> Result<CommitId, SnapshotError> {
        let mut list = self.git(source);
        list.args([
            "ls-files",
            "-z",
            "-t",
            "-s",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
        ])
        .args(scope_specs(source));
        let listing = run(Step::ListFiles, list, None)?;

        // An ignore rule does not exclude a file that the user's index
        // tracks. Read that set without replacing GIT_INDEX_FILE, then
        // reconcile it with the files that the tool index tracks and an
        // ignore rule matches. Both listings read only indexes and ignore
        // rules; `git add` below still hashes only changed content.
        let (previous_listing, current_listing) = match source.git {
            SourceGit::Tool(_) => (Vec::new(), Vec::new()),
            SourceGit::Found => {
                let mut previous = self.git(source);
                let mut current = (self.repository.git_fn())();
                current.current_dir(&source.root);
                for list in [&mut previous, &mut current] {
                    list.args([
                        "ls-files",
                        "-z",
                        "-t",
                        "-s",
                        "--cached",
                        "--ignored",
                        "--exclude-standard",
                        "--",
                    ])
                    .args(scope_specs(source));
                }
                (
                    run(Step::ListFiles, previous, None)?,
                    run(Step::ListFiles, current, None)?,
                )
            }
        };
        // git sorts by bytes, `Path` by components ("a-b" against "a/b"),
        // so the searches below need their own order.
        let previous = listed_files(&previous_listing)?;
        let mut current = listed_files(&current_listing)?;
        current.sort_unstable_by_key(|file| file.path);
        let mut stale: Vec<&Path> = previous
            .iter()
            .filter(|file| {
                current
                    .binary_search_by_key(&file.path, |current| current.path)
                    .is_err()
            })
            .map(|file| file.path)
            .collect();
        stale.sort_unstable();
        if !stale.is_empty() {
            let mut unstage = self.git(source);
            unstage
                .args(["rm", "-r", "--cached", "-q", "--ignore-unmatch", "--"])
                .args(stale.iter().map(|path| pathspec(":(top,literal)", path)));
            run(Step::Unstage, unstage, None)?;
        }

        let mut listed = listed_files(&listing)?;
        listed.retain(|file| {
            stale.binary_search(&file.path).is_err()
                && current
                    .binary_search_by_key(&file.path, |current| current.path)
                    .is_err()
        });
        listed.extend(current.iter().copied());
        listed.sort_unstable_by_key(|file| file.path);
        let folders = target_folders(&source.root, &listed, known_targets);
        let nested = self.nested(source, &listed, &folders);
        self.file_times(source, &listed, &folders, prefix, times)?;

        // A folder with an untracked file is no ignored folder, and only
        // such a folder needs an exclusion: `git add` refuses a pathspec
        // that names an ignored path, also an excluding one. A nested
        // repository is untracked or a gitlink, never ignored.
        let holding = |indexed: bool| -> Vec<&Path> {
            folders
                .iter()
                .filter(|folder| {
                    listed
                        .iter()
                        .any(|file| file.indexed() == indexed && file.path.starts_with(folder))
                })
                .map(PathBuf::as_path)
                .chain(
                    nested
                        .iter()
                        .filter(|(path, _)| {
                            listed
                                .iter()
                                .any(|file| file.indexed() == indexed && file.path == path)
                        })
                        .map(|(path, _)| path.as_path()),
                )
                .collect()
        };
        let mut add = self.git(source);
        add.args(["add", "-A", "--no-warn-embedded-repo", "--"])
            .args(if source.scope.is_empty() {
                vec![OsString::from(".")]
            } else {
                scope_specs(source)
            })
            .args(
                holding(false)
                    .into_iter()
                    .map(|folder| pathspec(":(top,exclude,literal)", folder)),
            );
        run(Step::Add, add, None)?;
        let forced: Vec<&Path> = current
            .iter()
            .map(|file| file.path)
            .filter(|path| {
                fs::symlink_metadata(source.root.join(path)).is_ok()
                    && !folders.iter().any(|folder| path.starts_with(folder))
                    && !nested.iter().any(|(nested, _)| *path == nested)
            })
            .collect();
        if !forced.is_empty() {
            let mut add = self.git(source);
            add.args(["add", "-A", "-f", "--"]).args(
                forced
                    .into_iter()
                    .map(|path| pathspec(":(top,literal)", path)),
            );
            run(Step::Add, add, None)?;
        }
        let indexed = holding(true);
        if !indexed.is_empty() {
            let mut unstage = self.git(source);
            unstage
                .args(["rm", "-r", "--cached", "-q", "--ignore-unmatch", "--"])
                .args(
                    indexed
                        .into_iter()
                        .map(|folder| pathspec(":(top,literal)", folder)),
                );
            run(Step::Unstage, unstage, None)?;
        }

        let tree = self.write_tree(source)?;
        let mut grafts = Vec::with_capacity(nested.len());
        for (path, repository) in nested {
            let index = self.source_index(repository.worktree(), &[])?;
            let inner = Source::new(
                repository.worktree().to_path_buf(),
                SourceGit::Found,
                index,
                Vec::new(),
            );
            let inner_targets: Vec<PathBuf> = known_targets
                .iter()
                .filter_map(|folder| folder.strip_prefix(&path).ok())
                .filter(|folder| !folder.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .collect();
            let subtree = self.tree(&inner, &inner_targets, &prefix.join(&path), times)?;
            grafts.push((path, subtree));
        }
        if grafts.is_empty() {
            return Ok(tree);
        }
        self.join(Some(&tree), &grafts)
    }

    /// The nested repositories among the listed files outside the target
    /// `folders`: an untracked folder that git lists as `<folder>/` because
    /// it holds a repository, or a gitlink of the source index, whose
    /// folder is the top of a work tree of its own. Each one is a source of
    /// its own, with the object folder of its repository. Any other gitlink
    /// names a folder without a repository; `git add` drops it.
    fn nested(
        &mut self,
        source: &Source,
        listed: &[ListedFile<'_>],
        folders: &[PathBuf],
    ) -> Vec<(PathBuf, Repository)> {
        let mut nested = Vec::new();
        for file in listed {
            let path = match file.kind {
                Listed::Untracked { folder: true }
                | Listed::Indexed {
                    link: Link::Gitlink,
                } => file.path,
                Listed::Untracked { folder: false }
                | Listed::Indexed {
                    link: Link::No | Link::Symbolic,
                } => continue,
            };
            if folders.iter().any(|folder| path.starts_with(folder)) {
                continue;
            }
            let folder = source.root.join(path);
            let Ok(Some(repository)) = Repository::find(&folder, self.repository.git_fn()) else {
                continue;
            };
            if repository.worktree() != folder {
                continue;
            }
            self.add_objects(repository.user_objects());
            nested.push((path.to_path_buf(), repository));
        }
        nested
    }

    /// The tree of the source index. When git fails with exit code 128
    /// because the user's `git gc` removed an object that the index names,
    /// the error says so (see [`Repository::missing`]).
    fn write_tree(&self, source: &Source) -> Result<CommitId, SnapshotError> {
        let mut write_tree = self.git(source);
        write_tree.arg("write-tree");
        let error = match run(Step::WriteTree, write_tree, None) {
            Ok(output) => return object_id(Step::WriteTree, &output),
            Err(error) => error,
        };
        let SnapshotError::Git { status, .. } = &error else {
            return Err(error);
        };
        if status.code() != Some(GIT_FATAL) {
            return Err(error);
        }
        let mut write_tree = self.git(source);
        write_tree.args(["write-tree", "--missing-ok"]);
        let tree = object_id(
            Step::FindMissing,
            &run(Step::FindMissing, write_tree, None)?,
        )?;
        if self.repository.missing(&self.objects, &[tree.as_str()])? {
            Err(SnapshotError::LostObject)
        } else {
            Err(error)
        }
    }

    /// Joins the trees of `grafts` into `base`, or into an empty tree, each
    /// at its folder. The join uses an index of its own, so the source
    /// indexes keep the stat data of their files.
    pub(super) fn join(
        &self,
        base: Option<&CommitId>,
        grafts: &[(PathBuf, CommitId)],
    ) -> Result<CommitId, SnapshotError> {
        let index = self.repository.join_index();
        let git = || {
            let mut command = self.repository.tool_git(&self.objects);
            command.env("GIT_INDEX_FILE", &index);
            command
        };
        let mut read = git();
        match base {
            Some(tree) => read.args(["read-tree", tree.as_str()]),
            None => read.args(["read-tree", "--empty"]),
        };
        run(Step::Join, read, None)?;
        for (folder, tree) in grafts {
            let mut prefix = OsString::from("--prefix=");
            prefix.push(folder);
            prefix.push("/");
            let mut read = git();
            read.arg("read-tree").arg(prefix).arg(tree.as_str());
            run(Step::Join, read, None)?;
        }
        let mut write_tree = git();
        write_tree.arg("write-tree");
        let tree = object_id(Step::Join, &run(Step::Join, write_tree, None)?);
        // The join index holds no state between snapshots.
        let _ = fs::remove_file(&index);
        tree
    }

    /// The local times of the files of the time scope in `listed`, outside
    /// the target `folders`: the time of each regular file, in
    /// nanoseconds, below `prefix`.
    ///
    /// The client reads each time before `git add` reads the content, so a
    /// file that changes in between carries an older time than its content.
    /// Local Cargo then sees the local file as newer than the remote one and
    /// builds again; it never takes an old remote build of new content as
    /// fresh.
    ///
    /// - [`TimeScope::All`]: every listed file.
    /// - [`TimeScope::Changed`]: the files that are new since the last
    ///   snapshot (untracked in the source index), and the files whose file
    ///   status differs from the source index, as `git diff-files` reports
    ///   them without reading their content. The remote work tree has the
    ///   times of all other files from earlier snapshots.
    ///
    /// A file that is no regular file, a time before the Unix epoch, and a
    /// path that the script cannot carry give no time; that file keeps the
    /// time of its remote checkout, which only makes local Cargo build
    /// again.
    fn file_times(
        &self,
        source: &Source,
        listed: &[ListedFile<'_>],
        folders: &[PathBuf],
        prefix: &Path,
        times: &mut FileTimes,
    ) -> Result<(), SnapshotError> {
        let changed = match self.scope {
            TimeScope::All => Vec::new(),
            TimeScope::Changed => {
                let mut diff = self.git(source);
                diff.args(["diff-files", "-z", "--name-only", "--"])
                    .args(scope_specs(source));
                run(Step::ChangedFiles, diff, None)?
            }
        };
        let listed = listed.iter().filter(|file| match self.scope {
            TimeScope::All => true,
            TimeScope::Changed => !file.indexed(),
        });
        let paths = listed.map(|file| file.path).chain(
            changed
                .split(|&byte| byte == 0)
                .filter(|name| !name.is_empty())
                .map(|name| Path::new(OsStr::from_bytes(name))),
        );
        for path in paths {
            // The script carries UTF-8 paths only; any other path keeps
            // the time of its remote checkout.
            if path.to_str().is_none() || folders.iter().any(|folder| path.starts_with(folder)) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(source.root.join(path)) else {
                continue;
            };
            let nanos = u64::try_from(metadata.mtime())
                .ok()
                .and_then(|secs| secs.checked_mul(1_000_000_000))
                .and_then(|nanos| nanos.checked_add(u64::try_from(metadata.mtime_nsec()).ok()?));
            if let (true, Some(nanos)) = (metadata.file_type().is_file(), nanos) {
                times
                    .insert(prefix.join(path).as_os_str(), nanos)
                    .expect("a UTF-8 path from git holds no NUL byte");
            }
        }
        Ok(())
    }

    /// A git child for `source`: its index, the tool objects, and the
    /// object folders of all sources so far as alternates.
    fn git(&self, source: &Source) -> Command {
        let mut command = self.repository.tool_git(&self.objects);
        command
            .current_dir(&source.root)
            .env("GIT_INDEX_FILE", &source.index);
        if let SourceGit::Tool(git_dir) = &source.git {
            command
                .env("GIT_DIR", git_dir)
                .env("GIT_WORK_TREE", &source.root);
        }
        command
    }
}

/// The pathspecs of the scope of `source`, each one literal from the top.
fn scope_specs(source: &Source) -> Vec<OsString> {
    source
        .scope
        .iter()
        .map(|path| {
            if path.as_os_str().is_empty() {
                OsString::from(":/")
            } else {
                pathspec(":(top,literal)", path)
            }
        })
        .collect()
}

/// The Cargo target folders among `listed`, relative to `root`, that the
/// snapshot leaves out:
///
/// 1. Each folder of a `CACHEDIR.TAG` with the signature.
/// 2. Each symbolic link to a folder with such a tag or with a profile
///    folder. mbx keeps `target` as a link to a folder of its own, which
///    Cargo does not tag, because Cargo tags only a folder that it
///    creates.
/// 3. and 4. `known_targets`: the folder that the last target report named
///    (D-040), and the target folder that mbx names for the workspace of
///    the call, which can still be an empty link.
///
/// Only the files outside the found folders that can be links are checked
/// on disk: the untracked ones and the links of the index.
fn target_folders(
    root: &Path,
    listed: &[ListedFile<'_>],
    known_targets: &[PathBuf],
) -> Vec<PathBuf> {
    let mut folders = known_targets.to_vec();
    for file in listed {
        let Some(folder) = file.path.parent() else {
            continue;
        };
        let tag = file.path.file_name() == Some(OsStr::new(CACHE_TAG));
        if tag && !folder.as_os_str().is_empty() && is_tagged(&root.join(folder)) {
            folders.push(folder.to_path_buf());
        }
    }
    for file in listed {
        let path = file.path;
        if !file.can_be_link() || folders.iter().any(|folder| path.starts_with(folder)) {
            continue;
        }
        let full = root.join(path);
        let link =
            fs::symlink_metadata(&full).is_ok_and(|metadata| metadata.file_type().is_symlink());
        if link && (is_tagged(&full) || holds_profile(&full)) {
            folders.push(path.to_path_buf());
        }
    }
    folders.sort();
    folders.dedup();
    folders
}

/// Whether the folder `dir` holds a profile folder one or two levels below
/// it: a folder with Cargo's `.cargo-lock`, as `target/debug/` and
/// `target/check/debug/`.
fn holds_profile(dir: &Path) -> bool {
    let folders = |dir: &Path| -> Vec<PathBuf> {
        fs::read_dir(dir).map_or_else(
            |_| Vec::new(),
            |entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir())
                    .collect()
            },
        )
    };
    folders(dir).iter().any(|child| {
        child.join(PROFILE_LOCK).is_file()
            || folders(child)
                .iter()
                .any(|grandchild| grandchild.join(PROFILE_LOCK).is_file())
    })
}

/// One record of `git ls-files -z -t -s --cached --others`.
#[derive(Clone, Copy)]
struct ListedFile<'a> {
    path: &'a Path,
    kind: Listed,
}

#[derive(Clone, Copy)]
enum Listed {
    /// In the source index, with the kind of link that its mode names.
    Indexed { link: Link },
    /// Neither in the source index nor ignored, so its mode is unknown.
    /// git lists a folder that holds a repository as `<folder>/`.
    Untracked { folder: bool },
}

#[derive(Clone, Copy)]
enum Link {
    No,
    Symbolic,
    Gitlink,
}

impl ListedFile<'_> {
    const fn indexed(&self) -> bool {
        matches!(self.kind, Listed::Indexed { .. })
    }

    const fn can_be_link(&self) -> bool {
        match self.kind {
            Listed::Indexed { link } => matches!(link, Link::Symbolic),
            Listed::Untracked { folder } => !folder,
        }
    }
}

/// The records of `git ls-files -z -t -s`: `? <path>` for an untracked
/// file, else a tag, a space, `<mode> <object> <stage>`, a tab, and the
/// path.
fn listed_files(listing: &[u8]) -> Result<Vec<ListedFile<'_>>, SnapshotError> {
    let path = |bytes| Path::new(OsStr::from_bytes(bytes));
    listing
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
        .map(|record| match record {
            [b'?', b' ', file @ ..] => Ok(match file.strip_suffix(b"/") {
                Some(folder) => ListedFile {
                    path: path(folder),
                    kind: Listed::Untracked { folder: true },
                },
                None => ListedFile {
                    path: path(file),
                    kind: Listed::Untracked { folder: false },
                },
            }),
            [_, b' ', rest @ ..] => {
                let tab = rest
                    .iter()
                    .position(|&byte| byte == b'\t')
                    .ok_or(SnapshotError::Output(Step::ListFiles))?;
                let link = if rest.starts_with(SYMLINK_STAGE) {
                    Link::Symbolic
                } else if rest.starts_with(GITLINK_STAGE) {
                    Link::Gitlink
                } else {
                    Link::No
                };
                Ok(ListedFile {
                    path: path(&rest[tab + 1..]),
                    kind: Listed::Indexed { link },
                })
            }
            _ => Err(SnapshotError::Output(Step::ListFiles)),
        })
        .collect()
}

/// `folder` behind the pathspec `magic`. `literal` keeps git from reading
/// a wildcard in it.
fn pathspec(magic: &str, folder: &Path) -> OsString {
    let mut spec = OsString::from(magic);
    spec.push(folder);
    spec
}
