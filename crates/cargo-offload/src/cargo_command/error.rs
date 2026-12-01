//! The errors of a Cargo command, and the exit codes of Cargo and of
//! `cargo offload`.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    io,
    path::PathBuf,
    process::ExitStatus,
};

use offload_core::{CargoBuildEnvError, KeyError, LocalPathError, QuoteError, Repair};

use super::{check_lane::CheckLaneError, local_run::MissingInterpreter, target::TargetSyncError};
use crate::{
    local_state::LocalStateError,
    nix::{NixError, NixSystem, ToolchainRefused},
    plain::PlainError,
    runner::RunError,
    ssh_session::SessionError,
    sync::{confirmed::ConfirmedError, snapshot::SnapshotError},
};

/// `ssh` exits with 255 when the connection fails, and when the remote
/// command ends by a signal, as after a stop by the remote watchdog.
const SSH_FAILED: i32 = 255;

/// A Cargo command that did not run to the end of Cargo.
#[derive(Debug)]
pub enum CargoError {
    /// The current folder cannot be read.
    CurrentDir(io::Error),
    /// The local state folder or the client ID is not usable.
    LocalState(LocalStateError),
    /// The snapshot or its pack failed.
    Snapshot(SnapshotError),
    /// The snapshot or its pack failed again after the reset of the tool
    /// index.
    SnapshotAfterReset(SnapshotError),
    /// The record of confirmed snapshots is not usable.
    Confirmed(ConfirmedError),
    /// `run` with a remote host of another system: the binary would not
    /// run here (D-006, D-025).
    RunCrossSystem { local: NixSystem, remote: NixSystem },
    /// The local `cargo run` did not start.
    LocalRun(io::Error),
    /// The program of `run` needs an ELF interpreter that this machine
    /// does not have (D-054).
    MissingInterpreter(MissingInterpreter),
    /// The random value of the target report cannot be read.
    Random(io::Error),
    /// Cargo ran, but its target did not sync into the local target.
    TargetSync(TargetSyncError),
    /// The check lane of local mbx cannot be decided.
    CheckLane(CheckLaneError),
    /// A `+toolchain` argument in Nix mode.
    Toolchain(ToolchainRefused),
    /// The current folder is not inside the worktree that git reports.
    OutsideWorktree {
        current_dir: PathBuf,
        worktree: PathBuf,
    },
    /// The current folder, relative to the worktree, is not valid UTF-8.
    FolderNotUtf8(PathBuf),
    /// A Cargo argument cannot go into the remote script.
    Argument {
        argument: String,
        source: QuoteError,
    },
    /// A local build setting cannot go into the remote script (D-059).
    BuildEnvironment(CargoBuildEnvError),
    /// A key of the remote layout cannot be derived.
    Key(KeyError),
    /// Neither `CARGO_HOME` nor `HOME` names the local `CARGO_HOME`.
    NoCargoHome,
    /// The local `CARGO_HOME` or worktree cannot go to the remote host.
    LocalPath(LocalPathError),
    /// The SSH connection cannot start.
    Session(SessionError),
    /// A Nix step failed: the remote system, the evaluation, the state, or
    /// the copy of the derivation.
    Nix(NixError),
    /// A plain mode step failed: the toolchain file, or the rustup prompt.
    Plain(PlainError),
    /// The remote call failed outside Cargo.
    Run(RunError),
    /// The remote host answered a repair status again after its repair.
    RepeatedRepair(Repair),
    /// The remote host answered a repair status that this mode does not
    /// expect.
    UnexpectedRepair(Repair),
    /// The remote script reported `ready` without a path method.
    NoPathMethod,
    /// `ssh` exited with 255: the connection failed or broke, or the
    /// remote watchdog stopped the call (D-027).
    Connection,
    /// The transport ended by a signal.
    Signal(ExitStatus),
}

impl CargoError {
    /// A call that ended without a status line and with exit code 255 lost
    /// its connection.
    pub(super) fn from_run(error: RunError) -> Self {
        match &error {
            RunError::Status { exit, .. } if exit.code() == Some(SSH_FAILED) => Self::Connection,
            _ => Self::Run(error),
        }
    }

    /// The exit code of `cargo offload` for this error: 255 when `ssh`
    /// failed, as `ssh` itself exits; [`TargetSyncError::EXIT_CODE`] when
    /// the target did not sync; else 1.
    pub fn exit_code(&self) -> u8 {
        const SSH_EXIT: u8 = 255;
        match self {
            Self::Connection => SSH_EXIT,
            Self::Session(SessionError::OpenMaster(status))
                if status.code() == Some(SSH_FAILED) =>
            {
                SSH_EXIT
            }
            Self::TargetSync(_) => TargetSyncError::EXIT_CODE,
            _ => 1,
        }
    }
}

impl Display for CargoError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::CurrentDir(_) => f.write_str("cannot read the current folder"),
            Self::LocalState(error) => error.fmt(f),
            Self::Snapshot(error) => error.fmt(f),
            Self::SnapshotAfterReset(error) => {
                write!(f, "{error}, also after a reset of the snapshot index")
            }
            Self::Confirmed(error) => error.fmt(f),
            Self::RunCrossSystem { local, remote } => write!(
                f,
                "`cargo offload run` runs the binary on this machine ({}), but the remote \
                 host builds for {}; cross-system use is not supported yet",
                local.as_str(),
                remote.as_str()
            ),
            Self::LocalRun(_) => f.write_str("cannot run the local `cargo run`"),
            Self::MissingInterpreter(error) => error.fmt(f),
            Self::Random(_) => f.write_str("cannot read random bytes from /dev/urandom"),
            Self::TargetSync(error) => error.fmt(f),
            Self::CheckLane(error) => error.fmt(f),
            Self::Toolchain(error) => error.fmt(f),
            Self::OutsideWorktree {
                current_dir,
                worktree,
            } => write!(
                f,
                "the current folder {} is not inside the git worktree {}",
                current_dir.display(),
                worktree.display()
            ),
            Self::FolderNotUtf8(relative) => write!(
                f,
                "the current folder {} in the worktree is not valid UTF-8; the remote \
                 script takes only UTF-8 paths",
                relative.display()
            ),
            Self::Argument { argument, .. } => {
                write!(
                    f,
                    "the Cargo argument {argument:?} cannot go to the remote host"
                )
            }
            Self::BuildEnvironment(error) => error.fmt(f),
            Self::Key(error) => error.fmt(f),
            Self::NoCargoHome => f.write_str("no local CARGO_HOME: set CARGO_HOME or HOME"),
            Self::LocalPath(error) => error.fmt(f),
            Self::Session(error) => error.fmt(f),
            Self::Nix(error) => error.fmt(f),
            Self::Plain(error) => error.fmt(f),
            Self::Run(error) => error.fmt(f),
            Self::RepeatedRepair(repair) => write!(
                f,
                "the remote host answered `{}` again after its repair",
                repair.line()
            ),
            Self::UnexpectedRepair(repair) => write!(
                f,
                "the remote host answered `{}`, which the mode of this project does not expect",
                repair.line()
            ),
            Self::NoPathMethod => {
                f.write_str("the remote script reported `ready` without a path method")
            }
            Self::Connection => {
                f.write_str("the SSH connection failed or broke (ssh exit code 255)")
            }
            Self::Signal(status) => write!(f, "the remote call ended by a signal ({status})"),
        }
    }
}

impl Error for CargoError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::CurrentDir(error) => Some(error),
            Self::Argument { source, .. } => Some(source),
            Self::BuildEnvironment(error) => error.source(),
            // These display as the inner error, so the chain skips it.
            Self::LocalState(error) => error.source(),
            Self::Snapshot(error) | Self::SnapshotAfterReset(error) => error.source(),
            Self::Confirmed(error) => error.source(),
            Self::Toolchain(error) => error.source(),
            Self::Key(error) => error.source(),
            Self::Session(error) => error.source(),
            Self::Nix(error) => error.source(),
            Self::Plain(error) => error.source(),
            Self::Run(error) => error.source(),
            Self::LocalPath(error) => error.source(),
            Self::TargetSync(error) => error.source(),
            Self::CheckLane(error) => error.source(),
            Self::LocalRun(error) | Self::Random(error) => Some(error),
            Self::RunCrossSystem { .. }
            | Self::OutsideWorktree { .. }
            | Self::FolderNotUtf8(_)
            | Self::NoCargoHome
            | Self::RepeatedRepair(_)
            | Self::UnexpectedRepair(_)
            | Self::NoPathMethod
            | Self::Connection
            | Self::MissingInterpreter(_)
            | Self::Signal(_) => None,
        }
    }
}

impl From<LocalStateError> for CargoError {
    fn from(error: LocalStateError) -> Self {
        Self::LocalState(error)
    }
}

impl From<SnapshotError> for CargoError {
    fn from(error: SnapshotError) -> Self {
        Self::Snapshot(error)
    }
}

impl From<ConfirmedError> for CargoError {
    fn from(error: ConfirmedError) -> Self {
        Self::Confirmed(error)
    }
}

impl From<ToolchainRefused> for CargoError {
    fn from(error: ToolchainRefused) -> Self {
        Self::Toolchain(error)
    }
}

impl From<CargoBuildEnvError> for CargoError {
    fn from(error: CargoBuildEnvError) -> Self {
        Self::BuildEnvironment(error)
    }
}

impl From<KeyError> for CargoError {
    fn from(error: KeyError) -> Self {
        Self::Key(error)
    }
}

impl From<LocalPathError> for CargoError {
    fn from(error: LocalPathError) -> Self {
        Self::LocalPath(error)
    }
}

impl From<SessionError> for CargoError {
    fn from(error: SessionError) -> Self {
        Self::Session(error)
    }
}

impl From<NixError> for CargoError {
    fn from(error: NixError) -> Self {
        Self::Nix(error)
    }
}

impl From<PlainError> for CargoError {
    fn from(error: PlainError) -> Self {
        Self::Plain(error)
    }
}

impl From<TargetSyncError> for CargoError {
    fn from(error: TargetSyncError) -> Self {
        Self::TargetSync(error)
    }
}

impl From<MissingInterpreter> for CargoError {
    fn from(error: MissingInterpreter) -> Self {
        Self::MissingInterpreter(error)
    }
}

impl From<CheckLaneError> for CargoError {
    fn from(error: CheckLaneError) -> Self {
        Self::CheckLane(error)
    }
}

/// The exit code of Cargo from the exit status of the transport after
/// `ready`.
pub(super) fn cargo_exit(status: ExitStatus) -> Result<u8, CargoError> {
    match status.code() {
        Some(SSH_FAILED) => Err(CargoError::Connection),
        Some(code) => Ok(u8::try_from(code).expect("an exit code on Unix is 0 to 255")),
        None => Err(CargoError::Signal(status)),
    }
}
