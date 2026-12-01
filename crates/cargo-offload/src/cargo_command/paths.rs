//! The same paths of a Cargo command on the client (`docs/target-sync.md`,
//! section "Same paths"): the local `CARGO_HOME`, and the path method that
//! each host reported, with one warning for each host.

use std::{
    env,
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use offload_core::{NamespaceRefusal, PathMethod};

use crate::{
    cli::Host,
    local_state::{
        LocalStateError, host_file_name, read_versioned_state_file, write_versioned_state_file,
    },
};

/// Folder of the last reported path method of each host in the local
/// state folder: one file for each host.
const METHOD_DIR: &str = "path-method";
const METHOD_HEADER: &str = "cargo-offload path method 1";
const CLIPPY_DIR: &str = "clippy-rustup";
const CLIPPY_HEADER: &str = "cargo-offload clippy rustup 1";

/// The local `CARGO_HOME` as Cargo finds it: `CARGO_HOME` when it is set
/// and not empty, relative to `current_dir`; else `$HOME/.cargo`. `None`
/// without both.
pub fn local_cargo_home(
    cargo_home: Option<OsString>,
    home: Option<OsString>,
    current_dir: &Path,
) -> Option<PathBuf> {
    match cargo_home.filter(|value| !value.is_empty()) {
        Some(value) => Some(current_dir.join(value)),
        None => home
            .filter(|value| !value.is_empty())
            .map(|home| PathBuf::from(home).join(".cargo")),
    }
}

/// The local `RUSTUP_HOME` when the Cargo of the call comes from rustup.
/// Rustup takes `RUSTUP_HOME` when it is set and not empty, else
/// `$HOME/.rustup`. `cargo` is the `CARGO` of the subcommand, and `path` is
/// the local `PATH`. A toolchain Cargo below the rustup home qualifies; a
/// proxy qualifies when it is the same file as `rustup` on `PATH`. A Nix or
/// distribution Cargo therefore gives no mirror. Only paths and file
/// metadata are read, never rustup's settings or another secret file.
pub fn local_rustup_home(
    rustup_home: Option<OsString>,
    home: Option<OsString>,
    cargo: &OsStr,
    path: Option<OsString>,
    current_dir: &Path,
) -> Option<PathBuf> {
    let rustup_home = match rustup_home.filter(|value| !value.is_empty()) {
        Some(value) => current_dir.join(value),
        None => {
            current_dir.join(PathBuf::from(home.filter(|value| !value.is_empty())?).join(".rustup"))
        }
    };
    let cargo = executable(cargo, path.as_deref(), current_dir)?;
    if cargo.starts_with(&rustup_home) {
        return Some(rustup_home);
    }
    let rustup = executable(OsStr::new("rustup"), path.as_deref(), current_dir)?;
    let (cargo, rustup) = (fs::metadata(cargo).ok()?, fs::metadata(rustup).ok()?);
    (cargo.dev() == rustup.dev() && cargo.ino() == rustup.ino()).then_some(rustup_home)
}

/// The executable that `program` resolves to, without invoking it.
fn executable(program: &OsStr, path: Option<&OsStr>, current_dir: &Path) -> Option<PathBuf> {
    let program = Path::new(program);
    if program.is_absolute() || program.components().count() > 1 {
        let path = current_dir.join(program);
        return path.is_file().then_some(path);
    }
    env::split_paths(&path?)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// The path method that each host reported last, in the local state
/// folder. Each file is replaced in one rename.
#[derive(Clone, Debug)]
pub struct PathMethods {
    dir: PathBuf,
    clippy_dir: PathBuf,
}

impl PathMethods {
    /// The path methods in the local state folder `state_dir`.
    pub fn new(state_dir: &Path) -> Self {
        Self {
            dir: state_dir.join(METHOD_DIR),
            clippy_dir: state_dir.join(CLIPPY_DIR),
        }
    }

    /// Records `method` as the last method of `host`, and returns the
    /// warning for the user when the method is not the namespace and the
    /// last record differs. Each host therefore warns once, and again only
    /// after its method or its reason changed. A record that is not a
    /// method counts as no record and is replaced.
    pub fn record(
        &self,
        host: &Host,
        method: PathMethod,
    ) -> Result<Option<PathWarning>, LocalStateError> {
        let path = self.dir.join(host_file_name(host.as_str()));
        let io_error = |action| {
            let path = path.clone();
            move |source| LocalStateError::Io {
                action,
                path,
                source,
            }
        };
        let last = read_versioned_state_file(&path, METHOD_HEADER)
            .map_err(io_error("read the path method"))?
            .and_then(|text| PathMethod::parse(text.as_bytes()));
        if last == Some(method) {
            return Ok(None);
        }
        write_versioned_state_file(&path, METHOD_HEADER, &method.to_string())
            .map_err(io_error("store the path method"))?;
        Ok(match method {
            PathMethod::Namespace => None,
            PathMethod::Direct(_) | PathMethod::Unmirrored(_) => Some(PathWarning {
                host: host.clone(),
                method,
            }),
        })
    }

    /// Records why plain-mode `clippy` cannot mirror the rustup folder and
    /// returns its warning once for each host and reason.
    pub fn record_clippy(
        &self,
        host: &Host,
        reason: ClippyWarningReason,
    ) -> Result<Option<ClippyWarning>, LocalStateError> {
        let path = self.clippy_dir.join(host_file_name(host.as_str()));
        let io_error = |action| {
            let path = path.clone();
            move |source| LocalStateError::Io {
                action,
                path,
                source,
            }
        };
        let last = read_versioned_state_file(&path, CLIPPY_HEADER)
            .map_err(io_error("read the clippy rustup warning"))?;
        if last.as_deref() == Some(reason.word()) {
            return Ok(None);
        }
        write_versioned_state_file(&path, CLIPPY_HEADER, reason.word())
            .map_err(io_error("store the clippy rustup warning"))?;
        Ok(Some(ClippyWarning {
            host: host.clone(),
            reason,
        }))
    }
}

/// Why a plain-mode `clippy` call cannot make the `clippy-driver` paths
/// agree without a rustup mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClippyWarningReason {
    NoNamespace(NamespaceRefusal),
    NoRustup,
}

impl ClippyWarningReason {
    const fn word(self) -> &'static str {
        match self {
            Self::NoNamespace(_) => "no-namespace",
            Self::NoRustup => "no-rustup",
        }
    }
}

/// The warning of a plain-mode `clippy` call without mirrored rustup
/// paths.
#[derive(Debug, PartialEq, Eq)]
pub struct ClippyWarning {
    host: Host,
    reason: ClippyWarningReason,
}

impl Display for ClippyWarning {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let host = self.host.as_str();
        match self.reason {
            ClippyWarningReason::NoNamespace(refusal) => write!(
                f,
                "cargo-offload: warning: {host} cannot mirror the local rustup folder without \
                 a mount namespace ({}), so remote Cargo uses a different absolute \
                 clippy-driver path; a local `cargo clippy` will rebuild the workspace crates. \
                 This warning appears once for {host}.",
                refusal.description()
            ),
            ClippyWarningReason::NoRustup => write!(
                f,
                "cargo-offload: warning: local Cargo does not come from rustup, so {host} \
                 cannot mirror its rustup folder; remote Cargo uses a different absolute \
                 clippy-driver path, and a local `cargo clippy` will rebuild the workspace \
                 crates. This warning appears once for {host}."
            ),
        }
    }
}

/// The warning of a host whose remote Cargo does not see both local paths.
#[derive(Debug, PartialEq, Eq)]
pub struct PathWarning {
    host: Host,
    method: PathMethod,
}

impl Display for PathWarning {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let (refusal, consequence) = match self.method {
            PathMethod::Direct(refusal) => (
                refusal,
                "Remote Cargo uses the local CARGO_HOME path itself, but the work tree keeps \
                 its remote path; with mbx, local Cargo then needs an mbx-managed target/ to \
                 run synced build scripts.",
            ),
            PathMethod::Unmirrored(refusal) => (
                refusal,
                "The remote user cannot use the local CARGO_HOME path either, so local Cargo \
                 will rebuild what remote Cargo built.",
            ),
            PathMethod::Namespace => {
                debug_assert!(
                    false,
                    "PathMethods::record warns only without the namespace"
                );
                return Ok(());
            }
        };
        let host = self.host.as_str();
        write!(
            f,
            "cargo-offload: warning: {host} cannot show the local paths to Cargo in a mount \
             namespace: {}. {consequence} This warning appears once for {host}.",
            refusal.description()
        )
    }
}

#[cfg(test)]
#[path = "paths_tests.rs"]
mod tests;
