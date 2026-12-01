//! Command line of `cargo offload`.
//!
//! Cargo runs an external subcommand `cargo offload ...` as
//! `cargo-offload offload ...`, so the parser expects `offload` first.

use std::{
    error::Error,
    ffi::OsString,
    fmt::{self, Display, Formatter},
};

use clap::{Args, Parser, Subcommand};
use offload_core::GcRun;

/// Top level as Cargo calls the binary.
#[derive(Debug, Parser)]
#[command(name = "cargo", bin_name = "cargo")]
pub enum CargoCli {
    /// Run Cargo on a remote host and continue locally.
    #[command(version, about)]
    Offload(OffloadArgs),
}

/// Arguments of `cargo offload`.
#[derive(Debug, Args)]
pub struct OffloadArgs {
    /// SSH host to build on: any destination that `ssh` accepts, including
    /// host aliases of `~/.ssh/config`.
    #[arg(long, env = "CARGO_OFFLOAD_HOST", hide_env_values = true)]
    host: Option<String>,

    #[command(subcommand)]
    command: Command,
}

/// What `cargo offload` runs.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Delete remote workspaces and dev shell profiles that are unused for
    /// 30 days, prune the remote repositories, and keep the free-space
    /// floor of the remote disk.
    Gc(GcArgs),
    /// Check the SSH connection and the tools on the remote host.
    Doctor,
    /// Print a usage guide for coding agents.
    Skill,
    /// Show the running and recently finished calls of this machine.
    Tui,
    /// Any other Cargo subcommand, with all its arguments unchanged. The
    /// first element is the subcommand name.
    #[command(external_subcommand)]
    Cargo(Vec<OsString>),
}

/// Arguments of `cargo offload gc`.
#[derive(Debug, PartialEq, Eq, Args)]
pub struct GcArgs {
    /// Only list what gc would delete.
    #[arg(long)]
    dry_run: bool,
}

/// A command that works on the remote host.
#[derive(Debug, PartialEq, Eq)]
pub enum RemoteCommand {
    Gc(GcRun),
    Doctor,
    /// The Cargo subcommand and its arguments.
    Cargo(Vec<OsString>),
}

/// SSH destination of the remote host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host(String);

impl Host {
    /// Checks a destination from `--host` or `CARGO_OFFLOAD_HOST`.
    ///
    /// An empty value names no host. A value that starts with `-` would be
    /// read by `ssh` as an option, not as a destination.
    pub fn parse(value: String) -> Result<Self, CliError> {
        if value.is_empty() || value.starts_with('-') {
            return Err(CliError::InvalidHost(value));
        }
        Ok(Self(value))
    }

    /// The destination as `ssh` takes it.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The Nix store URL of the host for `nix copy`.
    ///
    /// An `ssh://` destination keeps its user, host, and port; only its
    /// scheme changes to `ssh-ng://`.
    pub fn nix_store_url(&self) -> String {
        let destination = self.0.strip_prefix("ssh://").unwrap_or(&self.0);
        format!("ssh-ng://{destination}")
    }
}

/// A parsed command, with its resolved host when it needs one.
#[derive(Debug, PartialEq, Eq)]
pub enum Invocation {
    /// `cargo offload tui`, which reads only local files.
    Dashboard,
    /// `cargo offload skill`, which prints the embedded guide.
    Skill,
    /// A command on the remote host `host`.
    Remote { host: Host, command: RemoteCommand },
}

impl OffloadArgs {
    /// Resolves the host of a remote command. clap has already read
    /// `CARGO_OFFLOAD_HOST` when `--host` is absent.
    pub fn resolve(self) -> Result<Invocation, CliError> {
        let command = match self.command {
            Command::Tui => return Ok(Invocation::Dashboard),
            Command::Skill => return Ok(Invocation::Skill),
            Command::Gc(GcArgs { dry_run: true }) => RemoteCommand::Gc(GcRun::DryRun),
            Command::Gc(GcArgs { dry_run: false }) => RemoteCommand::Gc(GcRun::Delete),
            Command::Doctor => RemoteCommand::Doctor,
            Command::Cargo(args) => RemoteCommand::Cargo(args),
        };
        let host = self.host.ok_or(CliError::MissingHost)?;
        Ok(Invocation::Remote {
            host: Host::parse(host)?,
            command,
        })
    }
}

/// Command line errors after clap parsing.
#[derive(Debug, PartialEq, Eq)]
pub enum CliError {
    /// Neither `--host` nor `CARGO_OFFLOAD_HOST` is set.
    MissingHost,
    /// The host value is empty or starts with `-`.
    InvalidHost(String),
}

impl Display for CliError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHost => {
                f.write_str("no remote host: pass `--host <HOST>` or set CARGO_OFFLOAD_HOST")
            }
            Self::InvalidHost(value) => write!(
                f,
                "invalid remote host {value:?}: it must be non-empty and must not start with `-`"
            ),
        }
    }
}

impl Error for CliError {}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
