//! `cargo offload run [args] [-- program args]`: build on the remote host,
//! then run locally (D-007). After the target sync, local Cargo finds every
//! unit fresh and starts the program without a compile.

use std::{ffi::OsString, process::Command};

/// The arguments of `cargo offload run`.
#[derive(Debug, PartialEq, Eq)]
pub struct LocalRun {
    /// The Cargo arguments, before the first `--`.
    cargo_args: Vec<OsString>,
    /// The arguments of the program, after the first `--`. `None` without
    /// a `--`.
    program_args: Option<Vec<OsString>>,
}

impl LocalRun {
    /// Splits `args` (`run` or its alias `r`, then its arguments) at the
    /// first `--`. `None` for any other subcommand.
    pub fn split(args: &[OsString]) -> Option<Self> {
        let (subcommand, rest) = args.split_first()?;
        if subcommand != "run" && subcommand != "r" {
            return None;
        }
        Some(match rest.iter().position(|arg| arg == "--") {
            Some(dash) => Self {
                cargo_args: rest[..dash].to_vec(),
                program_args: Some(rest[dash + 1..].to_vec()),
            },
            None => Self {
                cargo_args: rest.to_vec(),
                program_args: None,
            },
        })
    }

    /// The remote command: `build` with the Cargo arguments.
    pub fn remote_args(&self) -> Vec<OsString> {
        let mut args = Vec::with_capacity(self.cargo_args.len() + 1);
        args.push(OsString::from("build"));
        args.extend(self.cargo_args.iter().cloned());
        args
    }

    /// The local command: `cargo run` with the Cargo arguments, then `--`
    /// and the program arguments when the call had a `--`. `cargo` comes
    /// from `PATH`, so a dev shell with mbx runs it through mbx, as the
    /// local target expects.
    pub fn command(&self) -> Command {
        let mut command = Command::new("cargo");
        command.arg("run").args(&self.cargo_args);
        if let Some(program_args) = &self.program_args {
            command.arg("--").args(program_args);
        }
        command
    }
}

#[cfg(test)]
#[path = "local_run_tests.rs"]
mod tests;
