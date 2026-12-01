//! The path dependencies outside the worktree: the local `cargo metadata`
//! finds them, and the snapshot takes their files as sources of their own
//! (`docs/sync.md`, section "Path dependencies outside the repository").

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
};

use offload_core::{OutsideItems, OutsidePaths, TargetArgs};

use super::{
    snapshot::{Repository, SnapshotError, Step, run},
    source::{Source, SourceGit, Walk},
};

/// The names of a Cargo configuration file, the old one without an
/// extension last.
const CONFIG_FILES: [&str; 2] = ["config.toml", "config"];

/// The outside paths of a call in `current_dir` of `worktree`, from the
/// local `cargo metadata --no-deps` of `cargo`, with the arguments of
/// `target_args` that move the workspace (D-040): first for the workspace
/// of the call, then for each needed path dependency or patched folder
/// that no earlier output listed as a package, with its manifest instead
/// of `--manifest-path`. The `[patch]` tables come from the workspace root
/// manifest and the Cargo configuration of the call (see [`add_patches`]),
/// with `cargo_home` the local `CARGO_HOME`.
///
/// A failed `cargo metadata` is an error: local Cargo cannot build the
/// workspace either, so the call could not continue locally.
pub fn outside_items(
    cargo: &OsStr,
    current_dir: &Path,
    worktree: &Path,
    cargo_home: &Path,
    target_args: &TargetArgs,
) -> Result<OutsideItems, SnapshotError> {
    let metadata = |manifest: Option<&Path>| -> Result<Vec<u8>, SnapshotError> {
        let mut command = Command::new(cargo);
        command
            .current_dir(current_dir)
            .args(["metadata", "--no-deps", "--format-version", "1"]);
        match manifest {
            None => command.args(target_args.metadata_args()),
            Some(manifest) => command
                .args(target_args.config_args())
                .arg("--manifest-path")
                .arg(manifest),
        };
        run(Step::Metadata, command, None)
    };
    let mut paths = OutsidePaths::new(worktree);
    paths
        .add_metadata(&metadata(None)?)
        .map_err(SnapshotError::Metadata)?;
    add_patches(&mut paths, current_dir, cargo_home, target_args)?;
    while let Some(manifest) = paths.next_manifest() {
        paths
            .add_metadata(&metadata(Some(&manifest))?)
            .map_err(SnapshotError::Metadata)?;
    }
    Ok(paths.finish())
}

/// Adds the `[patch]` tables that apply to the call, each with the folder
/// that Cargo resolves its relative paths from:
///
/// - the workspace root manifest, from its folder;
/// - each `.cargo/config.toml` (and the old `.cargo/config`) from the
///   folder of the call up to `/`, and those of `cargo_home`, each from
///   the folder that holds its `.cargo` or `CARGO_HOME` folder;
/// - each `--config` argument: a file from the folder that holds its
///   folder, else a TOML value from the folder of the call.
///
/// A file that does not exist adds nothing.
fn add_patches(
    paths: &mut OutsidePaths,
    current_dir: &Path,
    cargo_home: &Path,
    target_args: &TargetArgs,
) -> Result<(), SnapshotError> {
    let parent = |file: &Path| -> PathBuf {
        file.parent()
            .and_then(Path::parent)
            .unwrap_or(Path::new("/"))
            .to_path_buf()
    };
    let mut files: Vec<(PathBuf, PathBuf)> = Vec::new();
    if let Some(root) = paths.workspace_root() {
        files.push((root.join("Cargo.toml"), root.to_path_buf()));
    }
    for dir in current_dir.ancestors() {
        for name in CONFIG_FILES {
            files.push((dir.join(".cargo").join(name), dir.to_path_buf()));
        }
    }
    for name in CONFIG_FILES {
        let file = cargo_home.join(name);
        let base = parent(&file);
        files.push((file, base));
    }
    let mut values = Vec::new();
    let mut args = target_args.config_args().into_iter();
    while let Some(arg) = args.next() {
        let value = match arg.strip_prefix("--config=") {
            Some(value) => value,
            None if arg == "--config" => args.next().unwrap_or_default(),
            None => continue,
        };
        let file = current_dir.join(value);
        if file.is_file() {
            let base = parent(&file);
            files.push((file, base));
        } else {
            values.push(value);
        }
    }

    let mut read = BTreeSet::new();
    for (file, base) in files {
        if !read.insert(file.clone()) {
            continue;
        }
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                continue;
            }
            Err(source) => {
                return Err(SnapshotError::Io {
                    action: "read a manifest or a Cargo configuration for its `[patch]` table",
                    path: file,
                    source,
                });
            }
        };
        paths
            .add_patches(&text, &base)
            .map_err(SnapshotError::Metadata)?;
    }
    for value in values {
        paths
            .add_patches(value, current_dir)
            .map_err(SnapshotError::Metadata)?;
    }
    Ok(())
}

/// How the outside paths of one root go into the snapshot.
enum Group {
    /// The root is the top of a repository.
    Repository,
    /// The root is a folder of `OutsideItems::binds` in no repository.
    Plain,
}

/// The sources of the `outside` paths: one for each repository that holds
/// outside paths, with those paths as its scope, so git applies the ignore
/// rules of that repository; and one for each folder of
/// [`OutsideItems::binds`] in no repository, with an empty repository of
/// the tool, so only the ignore files of the folder and of the user apply.
pub(super) fn outside_sources(
    walk: &mut Walk<'_>,
    repository: &Repository,
    outside: &OutsideItems,
) -> Result<Vec<Source>, SnapshotError> {
    let mut groups: BTreeMap<PathBuf, (Group, Vec<PathBuf>)> = BTreeMap::new();
    for item in outside.items() {
        let folder = if item.is_dir() {
            item.as_path()
        } else {
            item.parent()
                .expect("an outside item is an absolute file or folder")
        };
        let (root, group) = match Repository::find(folder, repository.git_fn())? {
            Some(found) => {
                walk.add_objects(found.user_objects());
                (found.worktree().to_path_buf(), Group::Repository)
            }
            None => {
                let bind = outside
                    .binds()
                    .iter()
                    .find(|bind| item.starts_with(bind))
                    .expect("each outside item lies in a folder of its binds");
                (bind.clone(), Group::Plain)
            }
        };
        let relative = item
            .strip_prefix(&root)
            .expect("the root of an item holds it")
            .to_path_buf();
        groups
            .entry(root)
            .or_insert_with(|| (group, Vec::new()))
            .1
            .push(relative);
    }
    let mut sources = Vec::with_capacity(groups.len());
    for (root, (group, scope)) in groups {
        let index = walk.source_index(&root, &scope)?;
        let git = match group {
            Group::Repository => SourceGit::Found,
            Group::Plain => {
                let git_dir = index.with_file_name("git");
                if !git_dir.is_dir() {
                    let mut init = (repository.git_fn())();
                    init.args(["init", "-q", "--bare"])
                        .arg(format!(
                            "--object-format={}",
                            repository.object_format().as_str()
                        ))
                        .arg("--")
                        .arg(&git_dir);
                    run(Step::Discover, init, None)?;
                }
                SourceGit::Tool(git_dir)
            }
        };
        sources.push(Source::new(root, git, index, scope));
    }
    Ok(sources)
}

#[cfg(test)]
#[path = "outside_tests.rs"]
mod tests;
