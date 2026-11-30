//! Options of every `ssh` call.
//!
//! See `docs/transport.md`, sections "SSH session" and "Agent forwarding".
//! All calls to one host share one multiplexed connection. The master
//! decides whether a session may forward the agent, so the client opens it
//! with `ForwardAgent=yes` and each call kind then asks for what it needs.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    path::{Path, PathBuf},
};

use crate::limits::{
    CONNECT_TIMEOUT, CONTROL_PERSIST, SERVER_ALIVE_COUNT_MAX, SERVER_ALIVE_INTERVAL,
};

/// Local folder of the control sockets of the shared connections.
///
/// Nix splits `NIX_SSHOPTS` at white space and ignores quotes, so a
/// `ControlPath` with white space breaks `nix copy` (`docs/environment.md`).
/// This type therefore holds only absolute UTF-8 paths without white space.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::ControlDir;
///
/// assert!(ControlDir::new(Path::new("/run/user/1000/cargo-offload")).is_ok());
/// assert!(ControlDir::new(Path::new("/tmp/my dir")).is_err());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlDir(String);

impl ControlDir {
    /// Checks a folder for the control sockets.
    ///
    /// # Errors
    ///
    /// [`ControlDirError`] when `path` is relative, not UTF-8, or holds
    /// white space.
    pub fn new(path: &Path) -> Result<Self, ControlDirError> {
        let error = |kind| ControlDirError {
            path: path.to_path_buf(),
            kind,
        };
        if !path.is_absolute() {
            return Err(error(ControlDirProblem::Relative));
        }
        let text = path
            .to_str()
            .ok_or_else(|| error(ControlDirProblem::NotUtf8))?;
        if text.chars().any(char::is_whitespace) {
            return Err(error(ControlDirProblem::WhiteSpace));
        }
        Ok(Self(text.to_owned()))
    }

    /// The `ControlPath` value: one socket for each connection hash `%C`.
    /// `ssh` expands `%` tokens in the value, so a `%` of the folder is
    /// doubled.
    fn control_path(&self) -> String {
        format!("{}/%C", self.0.replace('%', "%%"))
    }
}

/// A folder that cannot hold the control sockets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlDirError {
    path: PathBuf,
    kind: ControlDirProblem,
}

impl ControlDirError {
    /// What is wrong with the folder.
    #[must_use]
    pub const fn problem(&self) -> ControlDirProblem {
        self.kind
    }
}

/// The reason of a [`ControlDirError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlDirProblem {
    /// The path is relative.
    Relative,
    /// The path is not UTF-8, so it cannot go into an option text.
    NotUtf8,
    /// The path holds white space, which `NIX_SSHOPTS` cannot carry.
    WhiteSpace,
}

impl Display for ControlDirError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let reason = match self.kind {
            ControlDirProblem::Relative => "it is not absolute",
            ControlDirProblem::NotUtf8 => "it is not valid UTF-8",
            ControlDirProblem::WhiteSpace => {
                "it contains white space, which NIX_SSHOPTS cannot carry; \
                 set XDG_RUNTIME_DIR or TMPDIR to a path without white space"
            }
        };
        write!(
            f,
            "cannot use {} for the SSH control sockets: {reason}",
            self.path.display()
        )
    }
}

impl Error for ControlDirError {}

/// The kinds of `ssh` call. Each kind sets its agent forwarding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshCall {
    /// The call that runs the remote script and Cargo. It forwards the
    /// agent (`-A`, D-010) and asks for no TTY, because standard input
    /// carries the binary pack.
    Cargo,
    /// Artifact transfer and `nix copy`: no agent forwarding.
    Transfer,
    /// Opens the shared connection in the background (`-fN`) with
    /// `ForwardAgent=yes`, so that later Cargo calls can forward the agent.
    OpenMaster,
    /// Asks the local master whether it runs (`-O check`). It does not
    /// contact the remote host.
    CheckMaster,
}

/// The option set of all calls to one host.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::{ControlDir, SshCall, SshOptions};
///
/// let dir = ControlDir::new(Path::new("/run/user/1000/cargo-offload"))?;
/// let args = SshOptions::new(dir).args(SshCall::Cargo, "build-box");
/// assert_eq!(args[args.len() - 2..], ["--", "build-box"]);
/// assert!(args.contains(&"-A".to_owned()));
/// # Ok::<(), offload_core::ControlDirError>(())
/// ```
#[derive(Clone, Debug)]
pub struct SshOptions {
    control_dir: ControlDir,
}

impl SshOptions {
    /// Options with the control sockets in `control_dir`.
    #[must_use]
    pub const fn new(control_dir: ControlDir) -> Self {
        Self { control_dir }
    }

    /// The arguments of `ssh` for one call, up to and including the host.
    /// A remote command goes after them.
    ///
    /// The options end with `--` before the host, so a host that starts
    /// with `-` can never become an option (D-030).
    #[must_use]
    pub fn args(&self, call: SshCall, host: &str) -> Vec<String> {
        let mut args = self.options(call);
        args.push("--".to_owned());
        args.push(host.to_owned());
        args
    }

    /// The options of one call as one text, joined by spaces, without the
    /// `--` and the host: the value of `NIX_SSHOPTS` and of
    /// [`RSYNC_SHELL_OPTIONS`]. The words hold no white space, because
    /// [`ControlDir`] holds none and the other options are fixed words.
    #[must_use]
    pub fn joined_options(&self, call: SshCall) -> String {
        let options = self.options(call);
        debug_assert!(
            options
                .iter()
                .all(|option| !option.contains(char::is_whitespace)),
            "ControlDir holds no white space and the other options are fixed words"
        );
        options.join(" ")
    }

    fn options(&self, call: SshCall) -> Vec<String> {
        let mut args = Vec::new();
        for option in [
            "ControlMaster=auto".to_owned(),
            format!("ControlPath={}", self.control_dir.control_path()),
            format!("ControlPersist={}", CONTROL_PERSIST.as_secs()),
            format!("ConnectTimeout={}", CONNECT_TIMEOUT.as_secs()),
            format!("ServerAliveInterval={}", SERVER_ALIVE_INTERVAL.as_secs()),
            format!("ServerAliveCountMax={SERVER_ALIVE_COUNT_MAX}"),
        ] {
            args.push("-o".to_owned());
            args.push(option);
        }
        let call_args: &[&str] = match call {
            SshCall::Cargo => &["-T", "-A"],
            SshCall::Transfer => &["-o", "ForwardAgent=no"],
            SshCall::OpenMaster => &["-f", "-N", "-o", "ForwardAgent=yes"],
            SshCall::CheckMaster => &["-O", "check"],
        };
        args.extend(call_args.iter().map(|&arg| arg.to_owned()));
        args
    }
}

/// The variable of [`RSYNC_SHELL`] that holds the `ssh` options, from
/// [`SshOptions::joined_options`].
pub const RSYNC_SHELL_OPTIONS: &str = "CARGO_OFFLOAD_SSH_OPTIONS";

/// The variable of [`RSYNC_SHELL`] that holds the host.
pub const RSYNC_SHELL_HOST: &str = "CARGO_OFFLOAD_SSH_HOST";

/// The remote shell of rsync (`rsync -e`): `ssh` with the options of
/// [`RSYNC_SHELL_OPTIONS`], `--`, and the host of [`RSYNC_SHELL_HOST`]
/// (D-030).
///
/// rsync appends its own host and the remote command. rsync would split a
/// `user@` from the host and pass `-l user` after the words of this
/// command, which would land after the `--`, and it cannot parse an
/// `ssh://` destination. The client therefore gives rsync a fixed host
/// without `@` and `:`, which `sh` receives as `$0` and drops, and passes
/// the real host in the variable. rsync splits this command at spaces and
/// keeps the text inside single quotes as one word. The options split at
/// spaces; `set -f` keeps a `*` or `?` of the control path literal.
pub const RSYNC_SHELL: &str = r#"sh -c 'IFS=" "; set -f; exec ssh $CARGO_OFFLOAD_SSH_OPTIONS -- "$CARGO_OFFLOAD_SSH_HOST" "$@"'"#;

#[cfg(test)]
#[path = "ssh_options_tests.rs"]
mod tests;
