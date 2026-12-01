//! Nix mode on the client: the mode of the project, the remote system, the
//! local evaluation of the dev shell, and the copy of its derivation to the
//! remote host.
//!
//! See `docs/environment.md`, section "Nix mode". The remote steps come
//! from [`offload_core::NixSteps`].

use std::{
    env,
    error::Error,
    ffi::OsString,
    fmt::{self, Display, Formatter},
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Output, Stdio},
    str,
};

use offload_core::{SshCall, SshOptions, StoreDerivation, WorktreeKey};

use crate::{
    cli::Host,
    local_state::{host_file_name, read_versioned_state_file, write_versioned_state_file},
};

const FLAKE_FILE: &str = "flake.nix";
const STATE_HEADER: &str = "cargo-offload nix state 1";

/// Folder of the cached remote systems in the local state folder: one file
/// for each host.
const SYSTEM_DIR: &str = "nix-system";

/// Folder of the last known dev shell derivations in the local state
/// folder: one file for each worktree and remote system.
const DERIVATION_DIR: &str = "nix-drv";

/// The environment mode of a project (D-003). The project selects it; the
/// tool never changes it silently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvMode {
    /// `flake.nix` at the workspace root: Cargo runs in the default dev
    /// shell of the flake.
    Nix(Flake),
    /// No `flake.nix`: Cargo runs through rustup.
    Plain,
}

impl EnvMode {
    /// The mode of the workspace at `workspace_root`.
    pub fn detect(workspace_root: &Path) -> Result<Self, NixError> {
        let path = workspace_root.join(FLAKE_FILE);
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => Ok(Self::Nix(Flake {
                root: workspace_root.to_path_buf(),
            })),
            Ok(_) => Ok(Self::Plain),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::Plain),
            Err(source) => Err(NixError::Io {
                action: "look for the flake",
                path,
                source,
            }),
        }
    }

    /// Refuses a `+toolchain` argument in both modes: the project owns the
    /// toolchain, the dev shell of the flake or the toolchain file of
    /// plain mode, so local Cargo continues with the same toolchain
    /// (`docs/environment.md`). Cargo takes `+toolchain` only as its first
    /// argument, which is the first element of `cargo_args`.
    pub fn check_cargo_args(cargo_args: &[OsString]) -> Result<(), ToolchainRefused> {
        match cargo_args.first() {
            Some(first) if first.as_encoded_bytes().starts_with(b"+") => {
                Err(ToolchainRefused(first.to_string_lossy().into_owned()))
            }
            Some(_) | None => Ok(()),
        }
    }
}

/// A flake at the root of the local workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flake {
    root: PathBuf,
}

impl Flake {
    /// Finds the derivation of `devShells.<system>.default` locally with
    /// `nix path-info --derivation`, which uses the evaluation cache of Nix.
    /// Evaluation builds nothing, so any `system` works.
    ///
    /// The standard error of Nix is kept and shown only on a failure, so
    /// warnings such as a dirty git tree do not mix with the output of a
    /// call that runs in parallel (D-021).
    pub fn evaluate(&self, nix: &NixCli, system: &NixSystem) -> Result<StoreDerivation, NixError> {
        const ACTION: &str = "evaluate the dev shell of the flake";
        let output = nix
            .command()
            .arg("path-info")
            .arg("--derivation")
            .arg(format!(".#devShells.{}.default", system.as_str()))
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .output()
            .map_err(|source| NixError::Spawn {
                action: ACTION,
                source,
            })?;
        let stdout = succeeded(ACTION, output)?;
        parse_line(ACTION, &stdout, |line| StoreDerivation::parse(line).ok())
    }
}

/// The `nix` program of the local machine.
#[derive(Clone, Debug)]
pub struct NixCli {
    program: OsString,
}

impl Default for NixCli {
    /// `nix` from `PATH`.
    fn default() -> Self {
        Self {
            program: OsString::from("nix"),
        }
    }
}

impl NixCli {
    /// A stand-in program in place of `nix`, for the tests of other
    /// modules.
    #[cfg(test)]
    pub fn with_program(program: OsString) -> Self {
        Self { program }
    }

    fn command(&self) -> Command {
        Command::new(&self.program)
    }

    /// Copies `drv` and its build-time closure of derivations to the remote
    /// host with `nix copy --derivation`, over the shared SSH connection
    /// (`docs/environment.md`, section "Realisation on the remote host").
    ///
    /// The progress of Nix goes to the local standard error.
    pub fn copy_derivation(
        &self,
        ssh: &SshOptions,
        host: &Host,
        drv: &StoreDerivation,
    ) -> Result<(), NixError> {
        const ACTION: &str = "copy the dev shell derivation to the remote host";
        let status = self
            .command()
            .arg("copy")
            .arg("--derivation")
            .arg("--to")
            .arg(format!("ssh-ng://{}", host.as_str()))
            .arg(drv.as_str())
            // Nix puts the host first and these words after it, so the
            // value holds no `--`, which would turn the words after it
            // into the remote command. Nix splits the value at white space
            // and ignores quotes.
            .env("NIX_SSHOPTS", ssh.joined_options(SshCall::Transfer))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .map_err(|source| NixError::Spawn {
                action: ACTION,
                source,
            })?;
        if !status.success() {
            return Err(NixError::Failed {
                action: ACTION,
                status,
                stderr: String::new(),
            });
        }
        Ok(())
    }
}

/// How the client asks a remote host for its system. Both give the name
/// that Nix uses, so the cache of the remote systems serves both modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemQuery {
    /// `nix config show system`, for Nix mode.
    Nix,
    /// `uname -s -m`, for plain mode, where the host can lack Nix.
    Uname,
}

impl SystemQuery {
    /// The `ssh` command of the query. It is a transfer call, so it does
    /// not forward the agent (D-010). The remote command holds no quote,
    /// so the login shell reads it the same way in POSIX shells and in
    /// fish.
    pub fn command(self, ssh: &SshOptions, host: &Host) -> Command {
        let mut command = Command::new("ssh");
        command.args(ssh.args(SshCall::Transfer, host.as_str()));
        match self {
            Self::Nix => command.args(["nix", "config", "show", "system"]),
            Self::Uname => command.args(["uname", "-s", "-m"]),
        };
        command
    }

    /// The system in the answer line of the query.
    fn parse(self, line: &str) -> Option<NixSystem> {
        match self {
            Self::Nix => NixSystem::parse(line),
            Self::Uname => NixSystem::from_uname(line),
        }
    }
}

/// A Nix system name, for example `x86_64-linux`. It holds only ASCII
/// letters, digits, `_`, and `-`, so it is safe in an attribute path and
/// in a file name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NixSystem(String);

impl NixSystem {
    /// Checks a system name.
    pub fn parse(text: &str) -> Option<Self> {
        let valid = !text.is_empty()
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
        valid.then(|| Self(text.to_owned()))
    }

    /// The system from the output of `uname -s -m`, for example
    /// `Linux x86_64`, as Nix names it: `x86_64-linux`. POSIX fixes the
    /// order of the two fields. macOS calls its 64-bit ARM `arm64`, and
    /// the BSDs call x86-64 `amd64`; Nix and Rust say `aarch64` and
    /// `x86_64`.
    pub fn from_uname(line: &str) -> Option<Self> {
        let mut fields = line.split_whitespace();
        let (os, arch) = (fields.next()?, fields.next()?);
        if fields.next().is_some() {
            return None;
        }
        let arch = match arch {
            "arm64" => "aarch64",
            "amd64" => "x86_64",
            other => other,
        };
        Self::parse(&format!("{arch}-{}", os.to_ascii_lowercase()))
    }

    /// The system of this binary, as Nix names it: `<arch>-<os>`, with
    /// `darwin` for macOS. The client runs where it was built for, so this
    /// is the local system.
    pub fn local() -> Self {
        let os = match env::consts::OS {
            "macos" => "darwin",
            other => other,
        };
        Self::parse(&format!("{}-{os}", env::consts::ARCH))
            .expect("Rust names architectures and systems with ASCII letters, digits, and `_`")
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The Nix part of the local state folder: the remote system of each host,
/// and the last known dev shell derivation of each worktree and system.
///
/// Each file is written to a temporary file of this process and renamed
/// into place, so a reader sees an old or a new value, never a part.
#[derive(Clone, Debug)]
pub struct NixState {
    dir: PathBuf,
}

impl NixState {
    /// The Nix state in the local state folder `state_dir`.
    pub const fn new(state_dir: PathBuf) -> Self {
        Self { dir: state_dir }
    }

    /// The system of `host`: from the cache, or from `query` on the first
    /// use of the host. `query` runs the [`SystemQuery`] `kind`, which
    /// prints the system on standard output; see [`SystemQuery::command`].
    pub fn remote_system(
        &self,
        host: &Host,
        kind: SystemQuery,
        query: impl FnOnce() -> Command,
    ) -> Result<NixSystem, NixError> {
        const ACTION: &str = "ask the remote host for its system";
        let path = self
            .dir
            .join(SYSTEM_DIR)
            .join(host_file_name(host.as_str()));
        if let Some(text) = read_state(&path)? {
            return NixSystem::parse(&text).ok_or(NixError::CorruptState(path));
        }
        let output = query()
            .stdin(Stdio::null())
            .output()
            .map_err(|source| NixError::Spawn {
                action: ACTION,
                source,
            })?;
        let stdout = succeeded(ACTION, output)?;
        let system = parse_line(ACTION, &stdout, |line| kind.parse(line))?;
        write_state(&path, system.as_str())?;
        Ok(system)
    }

    /// The derivation that [`remember`](Self::remember) last stored for
    /// `worktree` and `system`, if any.
    pub fn last_known(
        &self,
        worktree: &WorktreeKey,
        system: &NixSystem,
    ) -> Result<Option<StoreDerivation>, NixError> {
        let path = self.derivation_path(worktree, system);
        let Some(text) = read_state(&path)? else {
            return Ok(None);
        };
        StoreDerivation::parse(&text)
            .map(Some)
            .map_err(|_| NixError::CorruptState(path))
    }

    /// Stores `drv` as the last known derivation of `worktree` and
    /// `system`. The caller stores it only after the evaluation confirmed
    /// it (D-021).
    pub fn remember(
        &self,
        worktree: &WorktreeKey,
        system: &NixSystem,
        drv: &StoreDerivation,
    ) -> Result<(), NixError> {
        write_state(&self.derivation_path(worktree, system), drv.as_str())
    }

    fn derivation_path(&self, worktree: &WorktreeKey, system: &NixSystem) -> PathBuf {
        self.dir
            .join(DERIVATION_DIR)
            .join(worktree.as_str())
            .join(system.as_str())
    }
}

/// The content of a Nix state file without its newline, or `None` when the
/// file does not exist.
fn read_state(path: &Path) -> Result<Option<String>, NixError> {
    read_versioned_state_file(path, STATE_HEADER).map_err(|source| NixError::Io {
        action: "read the Nix state",
        path: path.to_path_buf(),
        source,
    })
}

/// Stores `value` in the Nix state file `path`; see [`write_state_file`].
fn write_state(path: &Path, value: &str) -> Result<(), NixError> {
    write_versioned_state_file(path, STATE_HEADER, value).map_err(|source| NixError::Io {
        action: "store the Nix state",
        path: path.to_path_buf(),
        source,
    })
}

/// The standard output of a process that succeeded.
fn succeeded(action: &'static str, output: Output) -> Result<Vec<u8>, NixError> {
    if !output.status.success() {
        return Err(NixError::Failed {
            action,
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr)
                .trim_end()
                .to_owned(),
        });
    }
    Ok(output.stdout)
}

/// Parses standard output that is exactly one line.
fn parse_line<T>(
    action: &'static str,
    stdout: &[u8],
    parse: impl FnOnce(&str) -> Option<T>,
) -> Result<T, NixError> {
    let unexpected = || NixError::UnexpectedOutput {
        action,
        output: String::from_utf8_lossy(stdout).into_owned(),
    };
    let text = str::from_utf8(stdout).map_err(|_| unexpected())?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.contains('\n') {
        return Err(unexpected());
    }
    parse(line).ok_or_else(unexpected)
}

/// A `+toolchain` argument. It holds the argument.
#[derive(Debug, PartialEq, Eq)]
pub struct ToolchainRefused(String);

impl Display for ToolchainRefused {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`{}` selects a rustup toolchain for this call only, but the project owns \
             the toolchain: the dev shell of its flake.nix, else its rust-toolchain.toml \
             or rust-toolchain, else stable, so local Cargo continues with the same \
             toolchain. Remove the argument, or change the toolchain of the project",
            self.0
        )
    }
}

impl Error for ToolchainRefused {}

/// A Nix step of the client that failed.
#[derive(Debug)]
pub enum NixError {
    /// A process did not start.
    Spawn {
        action: &'static str,
        source: io::Error,
    },
    /// A process failed. `stderr` holds its kept standard error; it is
    /// empty when the standard error went to the terminal.
    Failed {
        action: &'static str,
        status: ExitStatus,
        stderr: String,
    },
    /// A process printed something other than the one expected line.
    UnexpectedOutput {
        action: &'static str,
        output: String,
    },
    /// A local state file holds no valid value.
    CorruptState(PathBuf),
    /// A file system call failed.
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
}

impl Display for NixError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { action, .. } => write!(f, "cannot {action}: the process did not start"),
            Self::Failed {
                action,
                status,
                stderr,
            } => {
                write!(f, "cannot {action}: {status}")?;
                if !stderr.is_empty() {
                    write!(f, "\n{stderr}")?;
                }
                Ok(())
            }
            Self::UnexpectedOutput { action, output } => {
                write!(f, "cannot {action}: unexpected output {output:?}")
            }
            Self::CorruptState(path) => write!(
                f,
                "the Nix state file {} holds no valid value; delete it",
                path.display()
            ),
            Self::Io { action, path, .. } => write!(f, "cannot {action} at {}", path.display()),
        }
    }
}

impl Error for NixError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Spawn { source, .. } | Self::Io { source, .. } => Some(source),
            Self::Failed { .. } | Self::UnexpectedOutput { .. } | Self::CorruptState(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "env_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "script_tests.rs"]
mod script_tests;
