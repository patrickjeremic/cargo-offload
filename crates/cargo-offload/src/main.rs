//! `cargo offload`: run Cargo on a remote host and continue locally.

mod cargo_command;
mod cli;
mod dashboard;
mod gc;
mod local_state;
mod nix;
mod plain;
mod runner;
mod ssh_session;
mod sync;

use std::{error::Error, process::ExitCode};

use clap::Parser;

use crate::cli::{CargoCli, Invocation, RemoteCommand};

fn main() -> ExitCode {
    let CargoCli::Offload(args) = CargoCli::parse();
    let invocation = match args.resolve() {
        Ok(invocation) => invocation,
        Err(error) => {
            report(&error);
            return ExitCode::FAILURE;
        }
    };
    let name = match invocation {
        Invocation::Dashboard => {
            return match dashboard::show() {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    report(&error);
                    ExitCode::FAILURE
                }
            };
        }
        Invocation::Remote {
            host,
            command: RemoteCommand::Cargo(args),
        } => {
            return match cargo_command::run(host, &args) {
                Ok(code) => ExitCode::from(code),
                Err(error) => {
                    report(&error);
                    ExitCode::from(error.exit_code())
                }
            };
        }
        Invocation::Remote {
            host,
            command: RemoteCommand::Gc(run),
        } => {
            return match gc::run(host, run) {
                Ok(code) => ExitCode::from(code),
                Err(error) => {
                    report(&error);
                    ExitCode::from(error.exit_code())
                }
            };
        }
        Invocation::Remote {
            command: RemoteCommand::Doctor,
            ..
        } => "doctor",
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
