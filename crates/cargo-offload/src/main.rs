//! `cargo offload`: run Cargo on a remote host and continue locally.

mod cargo_command;
mod cli;
mod local_state;
mod nix;
mod runner;
mod ssh_session;
mod sync;

use std::{error::Error, process::ExitCode};

use clap::Parser;

use crate::cli::{CargoCli, Command};

fn main() -> ExitCode {
    let CargoCli::Offload(args) = CargoCli::parse();
    let invocation = match args.resolve() {
        Ok(invocation) => invocation,
        Err(error) => {
            report(&error);
            return ExitCode::FAILURE;
        }
    };
    let name = match invocation.command {
        Command::Cargo(args) => {
            return match cargo_command::run(invocation.host, &args) {
                Ok(code) => ExitCode::from(code),
                Err(error) => {
                    report(&error);
                    ExitCode::from(error.exit_code())
                }
            };
        }
        Command::Gc => "gc",
        Command::Doctor => "doctor",
    };
    eprintln!("error: `cargo offload {name}` is not implemented yet");
    ExitCode::FAILURE
}

/// Prints `error` and its causes on standard error.
fn report(error: &dyn Error) {
    eprintln!("error: {error}");
    let mut source = error.source();
    while let Some(cause) = source {
        eprintln!("  caused by: {cause}");
        source = cause.source();
    }
}
