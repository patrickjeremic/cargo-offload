//! Keys that name the remote folders of a repository and of a worktree.
//!
//! See `docs/architecture.md`, section "Remote layout". A key is the
//! lowercase hex form of a SHA-256 hash. SHA-256 is fixed by its standard,
//! so a key stays the same across Rust versions, platforms, and releases of
//! this tool. The full 32-byte hash is kept: 64 hex characters fit in one
//! folder name, and no truncation means no extra collision argument.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

/// Random identity of one client machine.
///
/// The `cargo-offload` binary fills it with random bytes once and stores it
/// in its local state folder. The core only reads it. Two clients with the
/// same local paths thus get different remote workspaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClientId([u8; ClientId::LEN]);

impl ClientId {
    /// Size of the ID in bytes: 128 random bits, the size of a random UUID.
    pub const LEN: usize = 16;

    /// Wraps bytes that the caller took from a random source.
    #[inline]
    #[must_use]
    pub const fn from_bytes(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// The raw bytes, for the local state file.
    #[inline]
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }
}

/// Key of the remote folder of one repository: `repos/v1/<key>/`.
///
/// It hashes the client ID and the absolute path of the common git dir
/// (`git rev-parse --git-common-dir`), so all worktrees of a repository
/// share it.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::{ClientId, RepositoryKey};
///
/// let client = ClientId::from_bytes([7; ClientId::LEN]);
/// let key = RepositoryKey::new(client, Path::new("/home/me/project/.git"))?;
/// assert_eq!(key.as_str().len(), 64);
/// assert!(key.as_str().bytes().all(|b| b.is_ascii_hexdigit()));
/// # Ok::<(), offload_core::KeyError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RepositoryKey(HexDigest);

impl RepositoryKey {
    /// Derives the key from the client ID and the common git dir.
    ///
    /// # Errors
    ///
    /// [`KeyError::RelativePath`] when `common_git_dir` is not absolute.
    pub fn new(client: ClientId, common_git_dir: &Path) -> Result<Self, KeyError> {
        HexDigest::derive(KeyKind::Repository, client, common_git_dir).map(Self)
    }

    /// The key as a folder name: 64 lowercase hex characters.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// Key of the remote folder of one worktree: `ws/<key>/`.
///
/// It hashes the client ID and the absolute worktree path, so each worktree
/// has its own work tree, index, ref, and lock.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::{ClientId, WorktreeKey};
///
/// let client = ClientId::from_bytes([7; ClientId::LEN]);
/// let key = WorktreeKey::new(client, Path::new("/home/me/project"))?;
/// assert_eq!(key.as_str().len(), 64);
/// # Ok::<(), offload_core::KeyError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorktreeKey(HexDigest);

impl WorktreeKey {
    /// Derives the key from the client ID and the worktree path.
    ///
    /// # Errors
    ///
    /// [`KeyError::RelativePath`] when `worktree` is not absolute.
    pub fn new(client: ClientId, worktree: &Path) -> Result<Self, KeyError> {
        HexDigest::derive(KeyKind::Worktree, client, worktree).map(Self)
    }

    /// The key as a folder name: 64 lowercase hex characters.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// Key of the local folder of the index of one source of a snapshot
/// besides the worktree: a nested repository, or the outside paths of one
/// repository or folder (`docs/sync.md`, section "Snapshot").
///
/// It hashes the absolute root of the source and the paths of its scope,
/// relative to the root, in their order; an empty scope means all files.
/// A source with another scope gets another index, so no index holds the
/// files of an old scope.
///
/// ```
/// use std::path::{Path, PathBuf};
///
/// use offload_core::SourceKey;
///
/// let key = SourceKey::new(Path::new("/home/me/lib"), &[PathBuf::from("crates/a")])?;
/// assert_eq!(key.as_str().len(), 64);
/// assert_ne!(key, SourceKey::new(Path::new("/home/me/lib"), &[])?);
/// # Ok::<(), offload_core::KeyError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceKey(HexDigest);

impl SourceKey {
    /// Derives the key from the root of a source and its scope.
    ///
    /// # Errors
    ///
    /// [`KeyError::RelativePath`] when `root` is not absolute.
    pub fn new(root: &Path, scope: &[PathBuf]) -> Result<Self, KeyError> {
        if !root.is_absolute() {
            return Err(KeyError::RelativePath(root.to_path_buf()));
        }
        let fields = [
            KeyKind::Source.domain(),
            root.as_os_str().as_encoded_bytes(),
        ]
        .into_iter()
        .chain(scope.iter().map(|path| path.as_os_str().as_encoded_bytes()));
        Ok(Self(HexDigest::of(fields)))
    }

    /// The key as a folder name: 64 lowercase hex characters.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// A path that cannot give a workspace key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyError {
    /// The path is relative. A relative path names different folders from
    /// different working folders, so it cannot identify one.
    RelativePath(PathBuf),
}

impl Display for KeyError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativePath(path) => {
                write!(f, "workspace path is not absolute: {}", path.display())
            }
        }
    }
}

impl Error for KeyError {}

/// The key kinds. Each hashes a different domain tag, so a repository key
/// never equals a worktree key, even for the same path.
#[derive(Clone, Copy)]
enum KeyKind {
    Repository,
    Worktree,
    Source,
}

impl KeyKind {
    const fn domain(self) -> &'static [u8] {
        match self {
            Self::Repository => b"cargo-offload repository key v1",
            Self::Worktree => b"cargo-offload worktree key v1",
            Self::Source => b"cargo-offload source key v1",
        }
    }
}

/// Lowercase hex of a SHA-256 digest.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct HexDigest(String);

impl HexDigest {
    const LEN: usize = 64;

    /// Hashes the domain tag, the client ID, and the path bytes.
    ///
    /// On Unix the path bytes are the raw bytes of the path, so a path that
    /// is not UTF-8 still gets a key. Version 1 supports Linux clients only
    /// (D-025); other platforms encode paths differently.
    fn derive(kind: KeyKind, client: ClientId, path: &Path) -> Result<Self, KeyError> {
        if !path.is_absolute() {
            return Err(KeyError::RelativePath(path.to_path_buf()));
        }
        Ok(Self::of([
            kind.domain(),
            client.as_bytes().as_slice(),
            path.as_os_str().as_encoded_bytes(),
        ]))
    }

    /// Hashes `fields`. Each field has a length prefix, so no two inputs
    /// give the same byte stream.
    fn of<'a>(fields: impl IntoIterator<Item = &'a [u8]>) -> Self {
        let mut hasher = Sha256::new();
        for field in fields {
            hasher.update((field.len() as u64).to_le_bytes());
            hasher.update(field);
        }
        let digest = hasher.finalize();

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut text = String::with_capacity(Self::LEN);
        for byte in digest {
            text.push(char::from(HEX[usize::from(byte >> 4)]));
            text.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        debug_assert_eq!(text.len(), Self::LEN, "SHA-256 gives 32 bytes");
        Self(text)
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
#[path = "workspace_key_tests.rs"]
mod tests;
