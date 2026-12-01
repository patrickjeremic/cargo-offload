//! `cargo offload gc` (`docs/architecture.md`, section "Command surface"):
//! one remote script that deletes what is unused for 30 days, prunes the
//! repositories, and keeps the free-space floor (D-014, D-048). The script
//! prints its own lines; this side passes them through.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    io::{self, Write},
    process::{ExitStatus, Stdio},
};

use offload_core::{GcRun, HostClock};

use crate::{
    cargo_command::remote_housekeeping,
    cli::Host,
    ssh_session::{SessionError, SshSession},
};

/// Runs the gc script of `run` on `host`, with its output on the local
/// standard output and standard error, and returns its exit code.
pub fn run(host: Host, run: GcRun) -> Result<u8, GcError> {
    let session = SshSession::open(host).map_err(GcError::Session)?;
    let script = remote_housekeeping().gc_script(run, HostClock::Host);
    let mut child = session
        .housekeeping_command()
        .stdin(Stdio::piped())
        .spawn()
        .map_err(GcError::Spawn)?;
    let mut stdin = child.stdin.take().expect("standard input is piped");
    let written = stdin.write_all(&script.stdin_prefix());
    // The end of standard input follows the script; the script reads
    // nothing more.
    drop(stdin);
    let status = child.wait().map_err(GcError::Wait)?;
    // A lost connection explains a failed write, so the status comes first.
    match status.code() {
        Some(255) | None => Err(GcError::Connection(status)),
        Some(code) => {
            written.map_err(GcError::Write)?;
            Ok(u8::try_from(code).unwrap_or(u8::MAX))
        }
    }
}

/// `cargo offload gc` could not run its script.
#[derive(Debug)]
pub enum GcError {
    /// The shared connection could not start.
    Session(SessionError),
    /// `ssh` did not start.
    Spawn(io::Error),
    /// The script could not go to `ssh`.
    Write(io::Error),
    /// The wait for `ssh` failed.
    Wait(io::Error),
    /// `ssh` exited with 255 or by a signal: the connection failed or
    /// broke.
    Connection(ExitStatus),
}

impl GcError {
    /// The exit code of the command: 255 for a lost connection, as for a
    /// Cargo call, else 1.
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::Connection(_) => 255,
            Self::Session(_) | Self::Spawn(_) | Self::Write(_) | Self::Wait(_) => 1,
        }
    }
}

impl Display for GcError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(error) => error.fmt(f),
            Self::Spawn(_) => f.write_str("cannot run ssh"),
            Self::Write(_) => f.write_str("cannot send the gc script to ssh"),
            Self::Wait(_) => f.write_str("cannot wait for ssh"),
            Self::Connection(status) => {
                write!(f, "the connection to the remote host failed: ssh {status}")
            }
        }
    }
}

impl Error for GcError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Session(error) => error.source(),
            Self::Spawn(error) | Self::Write(error) | Self::Wait(error) => Some(error),
            Self::Connection(_) => None,
        }
    }
}
