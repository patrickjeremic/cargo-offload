//! `cargo offload`: run Cargo on a remote host and continue locally.

mod cli;
#[allow(
    dead_code,
    reason = "the Cargo commands use the transport once a remote workspace exists"
)]
mod local_state;
#[allow(
    dead_code,
    reason = "the Cargo commands enter Nix mode once they are wired"
)]
mod nix;
#[allow(
    dead_code,
    reason = "the Cargo commands use the transport once a remote workspace exists"
)]
mod runner;
#[allow(
    dead_code,
    reason = "the Cargo commands use the transport once a remote workspace exists"
)]
mod ssh_session;
#[allow(
    dead_code,
    reason = "the Cargo commands sync the sources once the end-to-end command exists"
)]
mod sync;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::{CargoCli, Command};

fn main() -> ExitCode {
    let CargoCli::Offload(args) = CargoCli::parse();
    let invocation = match args.resolve() {
        Ok(invocation) => invocation,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    // Placeholder until the SSH runner exists.
    let name = match &invocation.command {
        Command::Cargo(args) => args
            .first()
            .map(|arg| arg.to_string_lossy().into_owned())
            .unwrap_or_default(),
        Command::Gc => "gc".to_owned(),
        Command::Doctor => "doctor".to_owned(),
    };
    eprintln!("error: `cargo offload {name}` is not implemented yet");
    ExitCode::FAILURE
}
