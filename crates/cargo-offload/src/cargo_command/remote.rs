//! The remote host as a Cargo command uses it, and its implementation over
//! the shared SSH connection.

use std::{ffi::OsString, process::Command};

use offload_core::StoreDerivation;

use super::target::TargetTransfer;
use crate::{
    nix::{NixCli, NixError},
    ssh_session::SshSession,
};

/// The remote host as a Cargo command uses it.
pub trait RemoteHost {
    /// A transport that runs
    /// [`BOOTSTRAP_COMMAND`](offload_core::BOOTSTRAP_COMMAND) on the remote
    /// host. See [`runner::run`](crate::runner::run).
    fn script_command(&self) -> Command;

    /// Copies `drv` to the remote host: the repair of `stale env`.
    fn copy_derivation(&self, drv: &StoreDerivation) -> Result<(), NixError>;

    /// rsync with a transport to the remote host, and the source argument
    /// of the remote folder `remote_dir`, relative to the remote home.
    fn target_transfer(&self, remote_dir: &str) -> TargetTransfer;
}

/// The remote host behind the shared SSH connection.
pub(super) struct SshRemote<'a> {
    pub(super) session: &'a SshSession,
    pub(super) nix: &'a NixCli,
}

impl RemoteHost for SshRemote<'_> {
    fn script_command(&self) -> Command {
        self.session.script_command()
    }

    fn copy_derivation(&self, drv: &StoreDerivation) -> Result<(), NixError> {
        self.nix
            .copy_derivation(self.session.options(), self.session.host(), drv)
    }

    fn target_transfer(&self, remote_dir: &str) -> TargetTransfer {
        let mut source = OsString::from(SshSession::RSYNC_HOST);
        source.push(":");
        source.push(remote_dir);
        source.push("/");
        TargetTransfer {
            rsync: self.session.rsync_command(),
            source,
        }
    }
}
