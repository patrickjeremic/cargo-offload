use clap::{CommandFactory, Parser};

use super::*;

fn parse(args: &[&str]) -> Result<OffloadArgs, clap::Error> {
    let argv = ["cargo-offload", "offload"].iter().chain(args);
    CargoCli::try_parse_from(argv).map(|CargoCli::Offload(args)| args)
}

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

#[test]
fn clap_definition_is_valid() {
    CargoCli::command().debug_assert();
}

#[test]
fn passes_cargo_arguments_through_verbatim() {
    let args = parse(&[
        "--host",
        "box",
        "test",
        "-p",
        "x",
        "--release",
        "--",
        "--nocapture",
        "--host",
        "gc",
    ])
    .unwrap();
    assert_eq!(args.host.as_deref(), Some("box"));
    assert_eq!(
        args.command,
        Command::Cargo(os(&[
            "test",
            "-p",
            "x",
            "--release",
            "--",
            "--nocapture",
            "--host",
            "gc"
        ]))
    );
}

#[test]
fn parses_host_with_equals_sign() {
    let args = parse(&["--host=box", "build"]).unwrap();
    assert_eq!(args.host.as_deref(), Some("box"));
    assert_eq!(args.command, Command::Cargo(os(&["build"])));
}

#[test]
fn parses_reserved_subcommands() {
    assert_eq!(
        parse(&["--host", "h", "gc"]).unwrap().command,
        Command::Gc(GcArgs { dry_run: false })
    );
    assert_eq!(
        parse(&["--host", "h", "doctor"]).unwrap().command,
        Command::Doctor
    );
    assert_eq!(parse(&["tui"]).unwrap().command, Command::Tui);
}

#[test]
fn gc_dry_run_resolves_to_a_dry_run() {
    for (args, run) in [
        (&["--host", "h", "gc"][..], GcRun::Delete),
        (&["--host", "h", "gc", "--dry-run"][..], GcRun::DryRun),
    ] {
        let invocation = parse(args).unwrap().resolve().unwrap();
        assert_eq!(
            invocation,
            Invocation::Remote {
                host: Host("h".to_owned()),
                command: RemoteCommand::Gc(run),
            }
        );
    }
}

#[test]
fn requires_a_subcommand() {
    assert!(parse(&["--host", "h"]).is_err());
}

#[test]
fn requires_offload_as_first_argument() {
    assert!(CargoCli::try_parse_from(["cargo-offload", "build"]).is_err());
}

#[test]
fn resolves_host_and_command() {
    let invocation = parse(&["--host", "user@box", "check"])
        .unwrap()
        .resolve()
        .unwrap();
    assert_eq!(
        invocation,
        Invocation::Remote {
            host: Host("user@box".to_owned()),
            command: RemoteCommand::Cargo(os(&["check"])),
        }
    );
}

#[test]
fn missing_host_is_an_error_except_for_the_local_commands() {
    let args = OffloadArgs {
        host: None,
        command: Command::Gc(GcArgs { dry_run: false }),
    };
    assert_eq!(args.resolve(), Err(CliError::MissingHost));
    let args = OffloadArgs {
        host: None,
        command: Command::Tui,
    };
    assert_eq!(args.resolve(), Ok(Invocation::Dashboard));
    let args = parse(&["skill"]).unwrap();
    assert_eq!(args.command, Command::Skill);
    assert_eq!(args.resolve(), Ok(Invocation::Skill));
}

#[test]
fn nix_store_url_prefixes_plain_ssh_destinations() {
    for (destination, expected) in [
        ("box.example.com", "ssh-ng://box.example.com"),
        ("user@box.example.com", "ssh-ng://user@box.example.com"),
        ("builder", "ssh-ng://builder"),
    ] {
        let host = Host::parse(destination.to_owned()).expect("valid host");
        assert_eq!(host.nix_store_url(), expected);
    }
}

#[test]
fn nix_store_url_replaces_ssh_scheme() {
    let host = Host::parse("ssh://user@box.example.com:2222".to_owned()).expect("valid host");
    assert_eq!(host.nix_store_url(), "ssh-ng://user@box.example.com:2222");
}

#[test]
fn rejects_empty_host_and_option_like_host() {
    assert_eq!(
        Host::parse(String::new()),
        Err(CliError::InvalidHost(String::new()))
    );
    assert_eq!(
        Host::parse("-oProxyCommand=x".to_owned()),
        Err(CliError::InvalidHost("-oProxyCommand=x".to_owned()))
    );
}
