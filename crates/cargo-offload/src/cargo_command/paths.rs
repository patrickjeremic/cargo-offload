//! The same paths of a Cargo command on the client (`docs/target-sync.md`,
//! section "Same paths"): the local `CARGO_HOME`, and the path method that
//! each host reported, with one warning for each host.

use std::{
    ffi::OsString,
    fmt::{self, Display, Formatter},
    path::{Path, PathBuf},
};

use offload_core::PathMethod;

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

/// The path method that each host reported last, in the local state
/// folder. Each file is replaced in one rename.
#[derive(Clone, Debug)]
pub struct PathMethods {
    dir: PathBuf,
}

impl PathMethods {
    /// The path methods in the local state folder `state_dir`.
    pub fn new(state_dir: &Path) -> Self {
        Self {
            dir: state_dir.join(METHOD_DIR),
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
