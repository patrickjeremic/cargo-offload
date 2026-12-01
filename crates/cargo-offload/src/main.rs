//! `cargo offload`: run Cargo on a remote host and continue locally.

mod cargo_command;
mod cli;
mod dashboard;
mod doctor;
mod local_state;
mod nix;
mod plain;
mod runner;
mod ssh_session;
mod sync;

use std::{
    error::Error,
    io::{self, Write},
    process::ExitCode,
};

use clap::Parser;

use crate::cli::{CargoCli, Invocation, RemoteCommand};

/// The usage guide for coding agents of `cargo offload skill` (D-036).
const SKILL: &str = include_str!("skill.md");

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
        Invocation::Skill => {
            return match io::stdout().lock().write_all(SKILL.as_bytes()) {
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
            command: RemoteCommand::Doctor,
        } => return ExitCode::from(doctor::run(&host)),
        Invocation::Remote {
            command: RemoteCommand::Gc,
            ..
        } => "gc",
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

#[cfg(test)]
mod tests {
    use super::SKILL;

    /// The guide starts with front matter that names the skill and says
    /// when to use it, as skill files do.
    #[test]
    fn the_skill_has_front_matter() {
        let rest = SKILL.strip_prefix("---\n").expect("front matter opens");
        let (front, body) = rest.split_once("\n---\n").expect("front matter closes");
        let field = |key: &str| {
            front
                .lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix(": "))
                .filter(|value| !value.trim().is_empty())
        };
        assert_eq!(field("name"), Some("cargo-offload"));
        assert!(field("description").is_some(), "{front}");
        assert!(
            body.contains("cargo offload doctor"),
            "the guide names the commands"
        );
    }
}
