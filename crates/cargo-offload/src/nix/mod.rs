//! Nix mode on the client: the mode of the project, the remote system, the
//! local evaluation of the dev shell, and the copy of its derivation to the
//! remote host.
//!
//! See `docs/environment.md`, section "Nix mode". The remote steps come
//! from [`offload_core::NixSteps`].

use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    process::{self, Command, ExitStatus, Output, Stdio},
    str,
};

use offload_core::{SshCall, SshOptions, StoreDerivation, WorktreeKey};

use crate::{cli::Host, local_state::write_synced};

const FLAKE_FILE: &str = "flake.nix";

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

    /// Refuses a `+toolchain` argument in Nix mode: the flake owns the
    /// toolchain (`docs/environment.md`, section "Consequences"). Cargo
    /// takes `+toolchain` only as its first argument, which is the first
    /// element of `cargo_args`.
    pub fn check_cargo_args(&self, cargo_args: &[OsString]) -> Result<(), ToolchainRefused> {
        match (self, cargo_args.first()) {
            (Self::Nix(_), Some(first)) if first.as_encoded_bytes().starts_with(b"+") => {
                Err(ToolchainRefused(first.to_string_lossy().into_owned()))
            }
            (Self::Nix(_) | Self::Plain, _) => Ok(()),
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
            .env("NIX_SSHOPTS", nix_ssh_opts(ssh, host))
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

/// The value of `NIX_SSHOPTS`: the options of a transfer call, without the
/// `--` and the host. Nix puts the host first and these words after it, so
/// a `--` would turn the words after it into the remote command. Nix splits
/// the value at white space and ignores quotes; [`ControlDir`] holds no
/// white space.
///
/// [`ControlDir`]: offload_core::ControlDir
fn nix_ssh_opts(ssh: &SshOptions, host: &Host) -> String {
    let mut args = ssh.args(SshCall::Transfer, host.as_str());
    let tail = args.split_off(args.len() - 2);
    debug_assert_eq!(
        tail,
        ["--", host.as_str()],
        "SshOptions::args ends with `--` and the host (D-030)"
    );
    debug_assert!(
        args.iter().all(|arg| !arg.contains(char::is_whitespace)),
        "ControlDir holds no white space and the other options are fixed words"
    );
    args.join(" ")
}

/// The `ssh` command that asks the remote host for its Nix system. It is a
/// transfer call, so it does not forward the agent (D-010). The remote
/// command holds no quote, so the login shell reads it the same way in
/// POSIX shells and in fish.
pub fn system_query(ssh: &SshOptions, host: &Host) -> Command {
    let mut command = Command::new("ssh");
    command
        .args(ssh.args(SshCall::Transfer, host.as_str()))
        .args(["nix", "config", "show", "system"]);
    command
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

    /// The Nix system of `host`: from the cache, or from `query` on the
    /// first use of the host. `query` prints the system on standard output;
    /// see [`system_query`].
    pub fn remote_system(
        &self,
        host: &Host,
        query: impl FnOnce() -> Command,
    ) -> Result<NixSystem, NixError> {
        const ACTION: &str = "ask the remote host for its Nix system";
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
        let system = parse_line(ACTION, &stdout, NixSystem::parse)?;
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

/// A file name for `host`, which can be any `ssh` destination. ASCII
/// letters, digits, `_`, `@`, `-`, and a `.` after the first byte stay;
/// every other byte becomes `%XX`. No name is then `.`, `..`, or hidden,
/// and no name holds `/`.
fn host_file_name(host: &str) -> String {
    let mut name = String::with_capacity(host.len());
    for (index, byte) in host.bytes().enumerate() {
        let plain = byte.is_ascii_alphanumeric()
            || matches!(byte, b'_' | b'@' | b'-')
            || (byte == b'.' && index > 0);
        if plain {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    name
}

/// The content of a state file without its newline, or `None` when the
/// file does not exist.
fn read_state(path: &Path) -> Result<Option<String>, NixError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.strip_suffix('\n').unwrap_or(&text).to_owned())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(NixError::Io {
            action: "read the Nix state",
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Writes `value` and a newline to a temporary file next to `path`, syncs
/// it, and renames it over `path`. The temporary name holds the process ID,
/// so parallel processes never share one.
fn write_state(path: &Path, value: &str) -> Result<(), NixError> {
    let io_error = |action, path: &Path| {
        let path = path.to_path_buf();
        move |source| NixError::Io {
            action,
            path,
            source,
        }
    };
    let dir = path.parent().expect("state files live in a folder");
    fs::create_dir_all(dir).map_err(io_error("create the Nix state folder", dir))?;
    let mut temp_name = OsString::from(".");
    temp_name.push(path.file_name().unwrap_or(OsStr::new("state")));
    temp_name.push(format!(".{}.tmp", process::id()));
    let temp = dir.join(temp_name);
    write_synced(&temp, format!("{value}\n").as_bytes())
        .map_err(io_error("write the Nix state", &temp))?;
    fs::rename(&temp, path).map_err(io_error("store the Nix state", path))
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

/// A `+toolchain` argument in Nix mode. It holds the argument.
#[derive(Debug, PartialEq, Eq)]
pub struct ToolchainRefused(String);

impl Display for ToolchainRefused {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`{}` selects a rustup toolchain, but this project has a flake.nix: \
             the dev shell of the flake owns the toolchain. Remove the argument, \
             or change the toolchain in the flake",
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
