//! The path packages outside the worktree that a Cargo command needs, from
//! the local `cargo metadata` (`docs/sync.md`, section "Path dependencies
//! outside the repository").
//!
//! The client runs `cargo metadata --no-deps` for the workspace of the
//! call, and then for each path dependency of a needed package that no
//! earlier output listed, so it also finds the path dependencies of path
//! dependencies. The members of the workspace are needed, and so is each
//! path dependency of a needed package. `--no-deps` resolves no registry
//! and writes no `Cargo.lock`, so the questions need neither the network
//! nor the local crate folder. Each folder is asked about at most once, so
//! the questions end.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt::{self, Display, Formatter},
    path::{Component, Path, PathBuf},
};

use serde_json::Value;

/// The manifest file of a package and of a workspace root.
const MANIFEST: &str = "Cargo.toml";

/// Collects the outside paths from the outputs of `cargo metadata
/// --no-deps --format-version 1`.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::OutsidePaths;
///
/// let mut paths = OutsidePaths::new(Path::new("/home/me/app"));
/// paths.add_metadata(br#"{"workspace_root": "/home/me/app", "packages": [
///     {"manifest_path": "/home/me/app/Cargo.toml",
///      "dependencies": [{"path": "/home/me/lib"}]}]}"#)?;
/// assert_eq!(paths.next_manifest(), Some(Path::new("/home/me/lib/Cargo.toml").to_path_buf()));
/// paths.add_metadata(br#"{"workspace_root": "/home/me/lib", "packages": [
///     {"manifest_path": "/home/me/lib/Cargo.toml", "dependencies": []}]}"#)?;
/// assert_eq!(paths.next_manifest(), None);
/// let items = paths.finish();
/// assert_eq!(items.binds(), [Path::new("/home/me/lib").to_path_buf()]);
/// # Ok::<(), offload_core::MetadataError>(())
/// ```
#[derive(Clone, Debug)]
pub struct OutsidePaths {
    worktree: PathBuf,
    /// The packages that an output listed, by their folder.
    packages: BTreeMap<PathBuf, Package>,
    /// The folders of the needed packages, and those of them whose path
    /// dependencies are needed too.
    needed: BTreeSet<PathBuf>,
    expanded: BTreeSet<PathBuf>,
    asked: BTreeSet<PathBuf>,
    /// The workspace root of the first output, the workspace of the call.
    root: Option<PathBuf>,
}

/// A package of an output.
#[derive(Clone, Debug)]
struct Package {
    /// The root of its workspace.
    root: PathBuf,
    /// The folders of its path dependencies.
    dependencies: Vec<PathBuf>,
}

/// One outside path that the snapshot holds.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Item {
    /// The folder of a package.
    Package(PathBuf),
    /// The `Cargo.toml` of a workspace root, which a member reads for the
    /// values that it inherits from its workspace.
    RootManifest(PathBuf),
}

impl Item {
    fn path(&self) -> &Path {
        match self {
            Self::Package(path) | Self::RootManifest(path) => path,
        }
    }

    /// The folder that the namespace shows at its local path.
    fn folder(&self) -> &Path {
        match self {
            Self::Package(folder) => folder,
            Self::RootManifest(manifest) => manifest
                .parent()
                .expect("a root manifest is `<absolute folder>/Cargo.toml`"),
        }
    }
}

impl OutsidePaths {
    /// No package yet, for a call in the worktree `worktree`.
    #[must_use]
    pub fn new(worktree: &Path) -> Self {
        Self {
            worktree: normalized(worktree),
            packages: BTreeMap::new(),
            needed: BTreeSet::new(),
            expanded: BTreeSet::new(),
            asked: BTreeSet::new(),
            root: None,
        }
    }

    /// Adds the packages of one output `json`. The packages of the first
    /// output, the members of the workspace of the call, are needed.
    ///
    /// # Errors
    ///
    /// [`MetadataError`] when `json` is not the output of `cargo metadata`
    /// or names a relative path.
    pub fn add_metadata(&mut self, json: &[u8]) -> Result<(), MetadataError> {
        let metadata: Value = serde_json::from_slice(json).map_err(MetadataError::Json)?;
        let root = absolute(&metadata["workspace_root"])?;
        let packages = metadata["packages"]
            .as_array()
            .ok_or(MetadataError::Shape("packages"))?;
        let first = self.root.is_none();
        if first {
            self.root = Some(root.clone());
        }
        for package in packages {
            let manifest = absolute(&package["manifest_path"])?;
            let folder = manifest
                .parent()
                .ok_or(MetadataError::Shape("manifest_path"))?
                .to_path_buf();
            let mut dependencies = Vec::new();
            for dependency in package["dependencies"]
                .as_array()
                .ok_or(MetadataError::Shape("dependencies"))?
            {
                let path = &dependency["path"];
                if !path.is_null() {
                    dependencies.push(absolute(path)?);
                }
            }
            if first {
                self.needed.insert(folder.clone());
            }
            self.packages.insert(
                folder,
                Package {
                    root: root.clone(),
                    dependencies,
                },
            );
        }
        self.expand();
        Ok(())
    }

    /// The workspace root of the call, whose manifest holds the `[patch]`
    /// tables of the workspace, once the first output is added.
    #[must_use]
    pub fn workspace_root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// Adds the folders of the `[patch.<source>]` entries with a `path` in
    /// `toml`, the text of the workspace root manifest or of a Cargo
    /// configuration, and their path dependencies. A relative path counts
    /// from `base`, as Cargo resolves it: the folder of the manifest, the
    /// folder that holds the `.cargo` folder of a configuration file, or
    /// the folder of the call for a `--config` value. Cargo loads each
    /// patched package, so each one is needed. The client adds the
    /// patches after the first output.
    ///
    /// # Errors
    ///
    /// [`MetadataError`] when `toml` is not TOML, or `patch` is no table of
    /// tables.
    pub fn add_patches(&mut self, toml: &str, base: &Path) -> Result<(), MetadataError> {
        let table: toml::Table = toml.parse().map_err(MetadataError::Toml)?;
        let Some(patch) = table.get("patch") else {
            return Ok(());
        };
        let sources = patch.as_table().ok_or(MetadataError::Shape("patch"))?;
        for source in sources.values() {
            let dependencies = source.as_table().ok_or(MetadataError::Shape("patch"))?;
            for dependency in dependencies.values() {
                if let Some(path) = dependency.get("path") {
                    let path = path.as_str().ok_or(MetadataError::Shape("path"))?;
                    self.needed.insert(normalized(&base.join(path)));
                }
            }
        }
        self.expand();
        Ok(())
    }

    /// Marks the path dependencies of each needed package as needed, until
    /// no known needed package is left to expand.
    fn expand(&mut self) {
        while let Some(folder) = self
            .needed
            .iter()
            .find(|folder| self.packages.contains_key(*folder) && !self.expanded.contains(*folder))
            .cloned()
        {
            let dependencies = self.packages[&folder].dependencies.clone();
            self.needed.extend(dependencies);
            self.expanded.insert(folder);
        }
    }

    /// The manifest of the next needed path dependency that no output
    /// listed and that was not asked about before. The client adds the
    /// output of `cargo metadata --no-deps --manifest-path <manifest>`.
    pub fn next_manifest(&mut self) -> Option<PathBuf> {
        let folder = self
            .needed
            .iter()
            .find(|folder| !self.packages.contains_key(*folder) && !self.asked.contains(*folder))?
            .clone();
        let manifest = folder.join(MANIFEST);
        self.asked.insert(folder);
        Some(manifest)
    }

    /// The outside paths: each needed package outside the worktree, and the
    /// root manifest of its workspace when that root lies outside the
    /// worktree, without an item in another package folder, and without an
    /// item whose folder holds the worktree. Such a folder cannot go to the
    /// remote host beside the worktree.
    #[must_use]
    pub fn finish(self) -> OutsideItems {
        let worktree = &self.worktree;
        let mut items = BTreeSet::new();
        for folder in &self.needed {
            if !folder.starts_with(worktree) {
                items.insert(Item::Package(folder.clone()));
            }
            let root = self.packages.get(folder).map(|package| &package.root);
            if let Some(root) = root.filter(|root| *root != folder && !root.starts_with(worktree)) {
                items.insert(Item::RootManifest(root.join(MANIFEST)));
            }
        }
        let kept: Vec<&Item> = items
            .iter()
            .filter(|item| !worktree.starts_with(item.folder()))
            .filter(|item| {
                !items.iter().any(|other| match other {
                    Item::Package(folder) => other != *item && item.path().starts_with(folder),
                    Item::RootManifest(_) => false,
                })
            })
            .collect();
        let mut binds: Vec<PathBuf> = Vec::new();
        for folder in kept.iter().map(|item| item.folder()) {
            if !binds.iter().any(|bind| folder.starts_with(bind)) {
                binds.retain(|bind| !bind.starts_with(folder));
                binds.push(folder.to_path_buf());
            }
        }
        binds.sort();
        OutsideItems {
            items: kept.iter().map(|item| item.path().to_path_buf()).collect(),
            binds,
        }
    }
}

/// The outside paths of a call: the files and folders that the snapshot
/// takes, and the folders that hold them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutsideItems {
    items: Vec<PathBuf>,
    binds: Vec<PathBuf>,
}

impl OutsideItems {
    /// The package folders and the root manifests, absolute, sorted, none
    /// inside another one.
    #[inline]
    #[must_use]
    pub fn items(&self) -> &[PathBuf] {
        &self.items
    }

    /// The folders that hold the items, absolute, sorted, none inside
    /// another one. The namespace shows each one at its local path (D-026);
    /// a package folder is its own folder, a root manifest gives its
    /// workspace root.
    #[inline]
    #[must_use]
    pub fn binds(&self) -> &[PathBuf] {
        &self.binds
    }

    /// Whether the call needs no outside path.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// The absolute path of a string value, without `.` and `..` parts, as
/// Cargo joins and normalizes its paths.
fn absolute(value: &Value) -> Result<PathBuf, MetadataError> {
    let text = value.as_str().ok_or(MetadataError::Shape("path"))?;
    let path = Path::new(text);
    if !path.is_absolute() {
        return Err(MetadataError::Relative(path.to_path_buf()));
    }
    Ok(normalized(path))
}

fn normalized(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normal.pop();
            }
            Component::CurDir => {}
            Component::RootDir | Component::Normal(_) | Component::Prefix(_) => {
                normal.push(component);
            }
        }
    }
    normal
}

/// An output of `cargo metadata` that the client cannot read.
#[derive(Debug)]
pub enum MetadataError {
    /// The output is not JSON.
    Json(serde_json::Error),
    /// A manifest or a Cargo configuration is not TOML.
    Toml(toml::de::Error),
    /// A field is missing or has another type.
    Shape(&'static str),
    /// A path is relative.
    Relative(PathBuf),
}

impl Display for MetadataError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(_) => f.write_str("the output of `cargo metadata` is not JSON"),
            Self::Toml(_) => f.write_str("a manifest or a Cargo configuration is not TOML"),
            Self::Shape(field) => {
                write!(
                    f,
                    "`cargo metadata` or a `[patch]` table has no valid `{field}`"
                )
            }
            Self::Relative(path) => write!(
                f,
                "`cargo metadata` names the relative path {}",
                path.display()
            ),
        }
    }
}

impl Error for MetadataError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::Toml(error) => Some(error),
            Self::Shape(_) | Self::Relative(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "outside_tests.rs"]
mod tests;
