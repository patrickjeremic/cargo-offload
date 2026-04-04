//! CLI argument definitions and validated types for cargo-offload.

use std::fmt;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};

/// Validated SSH port forward specification.
///
/// Parsed from CLI strings of the form `port` or `local:remote`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortForward {
    pub local: u16,
    pub remote: u16,
}

impl PortForward {
    /// Parse a port forwarding spec string.
    ///
    /// Accepts `"port"` (same port both sides) or `"local:remote"`.
    pub fn parse(spec: &str) -> Result<Self> {
        let parts: Vec<&str> = spec.split(':').collect();
        match parts.len() {
            1 => {
                let port: u16 = parts[0]
                    .parse()
                    .map_err(|_| anyhow::anyhow!("invalid port number: {}", parts[0]))?;
                Ok(Self {
                    local: port,
                    remote: port,
                })
            }
            2 => {
                let local: u16 = parts[0]
                    .parse()
                    .map_err(|_| anyhow::anyhow!("invalid local port: {}", parts[0]))?;
                let remote: u16 = parts[1]
                    .parse()
                    .map_err(|_| anyhow::anyhow!("invalid remote port: {}", parts[1]))?;
                Ok(Self { local, remote })
            }
            _ => bail!(
                "invalid port forwarding spec '{}': expected 'port' or 'local:remote'",
                spec
            ),
        }
    }

    /// Format as an SSH `-L` argument value.
    #[inline]
    pub fn to_ssh_arg(&self) -> String {
        format!("{}:localhost:{}", self.local, self.remote)
    }
}

impl fmt::Display for PortForward {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.local == self.remote {
            write!(f, "{}", self.local)
        } else {
            write!(f, "{}:{}", self.local, self.remote)
        }
    }
}

/// CLI tool for offloading Rust compilation to a remote server.
#[derive(Parser)]
#[command(name = "offload")]
#[command(about = "A CLI tool for remote Rust compilation")]
#[command(disable_help_subcommand = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,

    /// SSH host (user@hostname or just hostname)
    #[arg(short, long, global = true)]
    pub host: Option<String>,

    /// SSH port (defaults to 22, can also be specified in CARGO_OFFLOAD_HOST)
    #[arg(short, long, global = true)]
    pub port: Option<u16>,

    /// Target triple (defaults to x86_64-unknown-linux-gnu)
    #[arg(long, global = true)]
    pub target: Option<String>,

    /// Environment variables to pass to the remote cargo command (e.g. CC=gcc-13)
    #[arg(short = 'e', long = "env", global = true)]
    pub env_vars: Vec<String>,

    /// Copy the .git directory to the remote (needed if the build runs git commands)
    #[arg(long = "sync-git", global = true)]
    pub sync_git: bool,

    /// Copy all artifacts from target directory (including deps, build, etc.)
    #[arg(long = "copy-all-artifacts", global = true)]
    pub copy_all_artifacts: bool,

    /// Forward ports from remote to local (format: local_port:remote_port or just port)
    #[arg(short = 'L', long = "forward", global = true)]
    forward_ports_raw: Vec<String>,
}

impl Cli {
    /// Parse and validate the raw port forwarding specs.
    pub fn forward_ports(&self) -> Result<Vec<PortForward>> {
        self.forward_ports_raw
            .iter()
            .map(|s| PortForward::parse(s))
            .collect()
    }
}

/// Available subcommands.
#[derive(Subcommand)]
pub enum Commands {
    /// Build the project on remote and copy binaries back
    Build {
        /// Arguments to pass to cargo build
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Build on remote, copy binaries, and run locally
    Run {
        /// Arguments to pass to cargo build (and after -- to the binary)
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Alias for `run`
    #[command(name = "run-local", hide = true)]
    RunLocal {
        /// Arguments to pass to cargo build (and after -- to the binary)
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Run cargo run directly on remote host with optional port forwarding
    #[command(name = "run-remote")]
    RunRemote {
        /// Arguments to pass to cargo run
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Run tests on remote
    Test {
        /// Arguments to pass to cargo test
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Run clippy on remote
    Clippy {
        /// Arguments to pass to cargo clippy
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Execute rustup toolchain commands on remote
    Toolchain {
        /// Arguments to pass to rustup toolchain
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Clean remote build directory and local binaries
    Clean,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_forward_single_port() {
        let pf = PortForward::parse("8080").unwrap();
        assert_eq!(pf.local, 8080);
        assert_eq!(pf.remote, 8080);
        assert_eq!(pf.to_ssh_arg(), "8080:localhost:8080");
    }

    #[test]
    fn port_forward_two_ports() {
        let pf = PortForward::parse("3000:8080").unwrap();
        assert_eq!(pf.local, 3000);
        assert_eq!(pf.remote, 8080);
        assert_eq!(pf.to_ssh_arg(), "3000:localhost:8080");
    }

    #[test]
    fn port_forward_display() {
        assert_eq!(PortForward::parse("8080").unwrap().to_string(), "8080");
        assert_eq!(
            PortForward::parse("3000:8080").unwrap().to_string(),
            "3000:8080"
        );
    }

    #[test]
    fn port_forward_rejects_invalid() {
        assert!(PortForward::parse("abc").is_err());
        assert!(PortForward::parse("1:2:3").is_err());
        assert!(PortForward::parse("99999").is_err());
        assert!(PortForward::parse("").is_err());
    }
}
