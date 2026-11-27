//! The shared SSH connection to one host (`docs/transport.md`, section
//! "SSH session").

use std::{
    env,
    error::Error,
    fmt::{self, Display, Formatter},
    io,
    process::{Command, ExitStatus, Stdio},
};

use offload_core::{BOOTSTRAP_COMMAND, SshCall, SshOptions};

use crate::{
    cli::Host,
    local_state::{LocalStateError, control_dir_path, prepare_control_dir},
};

/// A host with a running master connection.
#[derive(Debug)]
pub struct SshSession {
    host: Host,
    options: SshOptions,
}

impl SshSession {
    /// Prepares the control socket folder of this user and starts the
    /// master connection when none runs.
    ///
    /// The master opens with `ForwardAgent=yes` before any other call,
    /// because a master that a call with `ForwardAgent=no` opened never
    /// forwards the agent (`docs/transport.md`, section "Agent
    /// forwarding").
    pub fn open(host: Host) -> Result<Self, SessionError> {
        let uid = rustix::process::getuid().as_raw();
        let path = control_dir_path(env::var_os("XDG_RUNTIME_DIR"), &env::temp_dir(), uid);
        let control_dir = prepare_control_dir(&path, uid).map_err(SessionError::LocalState)?;
        let session = Self {
            host,
            options: SshOptions::new(control_dir),
        };
        if !session.master_runs()? {
            session.open_master()?;
        }
        Ok(session)
    }

    /// `ssh -O check` asks the local master socket only.
    fn master_runs(&self) -> Result<bool, SessionError> {
        let status = self
            .ssh(SshCall::CheckMaster)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(SessionError::Spawn)?;
        Ok(status.success())
    }

    /// `ssh -fN` returns after the authentication; the master then runs in
    /// the background. Standard error stays the terminal, for prompts and
    /// errors of `ssh`.
    fn open_master(&self) -> Result<(), SessionError> {
        let status = self
            .ssh(SshCall::OpenMaster)
            .stdin(Stdio::null())
            .status()
            .map_err(SessionError::Spawn)?;
        if !status.success() {
            return Err(SessionError::OpenMaster(status));
        }
        Ok(())
    }

    fn ssh(&self, call: SshCall) -> Command {
        let mut command = Command::new("ssh");
        command.args(self.options.args(call, self.host.as_str()));
        command
    }

    /// The `ssh` command of a Cargo call: it runs the bootstrap, which reads
    /// the remote script from standard input. See `runner::run`.
    pub fn script_command(&self) -> Command {
        let mut command = self.ssh(SshCall::Cargo);
        command.arg(BOOTSTRAP_COMMAND);
        command
    }

    /// The host of the connection.
    #[inline]
    pub fn host(&self) -> &Host {
        &self.host
    }

    /// The options of every call over the connection, for `nix copy` and
    /// other transfer calls.
    #[inline]
    pub fn options(&self) -> &SshOptions {
        &self.options
    }
}

/// The shared connection cannot start.
#[derive(Debug)]
pub enum SessionError {
    /// The control socket folder is not usable. Displays as the inner
    /// error, so the source chain skips it.
    LocalState(LocalStateError),
    /// `ssh` did not start.
    Spawn(io::Error),
    /// `ssh -fN` failed; `ssh` printed the reason on standard error.
    OpenMaster(ExitStatus),
}

impl Display for SessionError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::LocalState(error) => error.fmt(f),
            Self::Spawn(_) => f.write_str("cannot run ssh"),
            Self::OpenMaster(status) => {
                write!(f, "cannot open the SSH connection: ssh {status}")
            }
        }
    }
}

impl Error for SessionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::LocalState(error) => error.source(),
            Self::Spawn(error) => Some(error),
            Self::OpenMaster(_) => None,
        }
    }
}
