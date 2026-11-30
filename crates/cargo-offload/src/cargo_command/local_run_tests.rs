use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

use tempfile::TempDir;

use super::*;

fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

fn words(command: &Command) -> Vec<String> {
    let mut words = vec![command.get_program().to_string_lossy().into_owned()];
    words.extend(
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned()),
    );
    words
}

fn local_command(run: &LocalRun) -> Vec<String> {
    words(&run.command())
}

#[test]
fn run_splits_at_the_first_double_dash() {
    for subcommand in ["run", "r"] {
        let run = LocalRun::split(&args(&[
            subcommand,
            "--release",
            "-p",
            "app",
            "--",
            "serve",
            "--",
            "-x",
        ]))
        .expect("run");
        assert_eq!(
            run.remote_args(),
            args(&["build", "--release", "-p", "app"])
        );
        assert_eq!(
            local_command(&run),
            [
                "cargo",
                "run",
                "--release",
                "-p",
                "app",
                "--",
                "serve",
                "--",
                "-x"
            ]
        );
    }
}

#[test]
fn run_without_program_arguments_passes_no_double_dash() {
    let run = LocalRun::split(&args(&["run", "--bin", "app"])).expect("run");
    assert_eq!(run.remote_args(), args(&["build", "--bin", "app"]));
    assert_eq!(local_command(&run), ["cargo", "run", "--bin", "app"]);

    let run = LocalRun::split(&args(&["run", "--"])).expect("run");
    assert_eq!(run.remote_args(), args(&["build"]));
    assert_eq!(local_command(&run), ["cargo", "run", "--"]);
}

#[test]
fn other_subcommands_are_no_local_run() {
    for other in [&["build"][..], &["test", "run"], &["runner"], &[]] {
        assert_eq!(LocalRun::split(&args(other)), None, "{other:?}");
    }
}

#[test]
fn the_program_query_builds_with_the_cargo_arguments_and_json_messages() {
    let run = LocalRun::split(&args(&["run", "--example", "demo", "--", "x"])).expect("run");
    assert_eq!(
        words(&run.program_query()),
        [
            "cargo",
            "build",
            "--message-format=json",
            "--example",
            "demo"
        ]
    );
}

/// A 64-bit little-endian ELF file with one program header: `PT_INTERP`
/// with `interpreter` when it is given, else a `PT_LOAD`, as in a
/// statically linked program.
fn elf_fixture(interpreter: Option<&Path>) -> Vec<u8> {
    let path = interpreter.map_or(&b""[..], |path| path.as_os_str().as_bytes());
    let mut bytes = vec![0_u8; 64 + 56];
    bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
    bytes[0x20..0x28].copy_from_slice(&64_u64.to_le_bytes());
    bytes[0x36..0x38].copy_from_slice(&56_u16.to_le_bytes());
    bytes[0x38..0x3a].copy_from_slice(&1_u16.to_le_bytes());
    let kind: u32 = if interpreter.is_some() { 3 } else { 1 };
    bytes[64..68].copy_from_slice(&kind.to_le_bytes());
    bytes[72..80].copy_from_slice(&120_u64.to_le_bytes());
    let len = u64::try_from(path.len() + 1).expect("short path");
    bytes[96..104].copy_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(path);
    bytes.push(0);
    bytes
}

/// A stand-in `cargo` in `dir` that prints the artifact message of a bin
/// at `program`, as `cargo build --message-format=json` does, and exits
/// with `exit_code`.
fn fake_cargo(dir: &Path, program: &Path, exit_code: u8) -> Command {
    let path = dir.join("cargo");
    fs::write(
        &path,
        format!(
            "#!/bin/sh\nprintf '%s\\n' '{{\"reason\":\"compiler-artifact\",\"target\":\
             {{\"kind\":[\"bin\"],\"name\":\"app\"}},\"executable\":\"{}\",\"fresh\":true}}'\n\
             exit {exit_code}\n",
            program.display()
        ),
    )
    .expect("write fake cargo");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
    Command::new(path)
}

#[test]
fn a_program_whose_interpreter_is_missing_stops_the_run() {
    let dir = TempDir::new().expect("temp dir");
    let program = dir.path().join("app");
    let missing = dir.path().join("lib64/ld-linux-x86-64.so.2");
    fs::write(&program, elf_fixture(Some(&missing))).expect("program");

    let error = check_interpreter(fake_cargo(dir.path(), &program, 0)).expect_err("missing");
    assert_eq!(
        error,
        MissingInterpreter {
            program: program.clone(),
            interpreter: missing.clone(),
        }
    );
    let message = error.to_string();
    assert!(
        message.contains(&format!("needs the loader {}", missing.display())),
        "{message}"
    );
    assert!(message.contains("programs.nix-ld"), "{message}");

    fs::create_dir(dir.path().join("lib64")).expect("folder");
    fs::write(&missing, "").expect("interpreter");
    assert_eq!(
        check_interpreter(fake_cargo(dir.path(), &program, 0)),
        Ok(())
    );
}

/// A file at `path`, with its folders.
fn file_at(path: &Path) {
    fs::create_dir_all(path.parent().expect("a file in a folder")).expect("folders");
    fs::write(path, "").expect("file");
}

#[test]
fn the_stub_loader_of_nixos_counts_as_missing_and_nix_ld_passes() {
    let dir = TempDir::new().expect("temp dir");
    let store = dir.path().join("nix/store");
    let stub = store.join("x3s75zb4sv65p0m8cs5mhgy4ai6ci474-stub-ld-x86_64-unknown-linux-musl");
    let nix_ld = store.join("0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-ld-2.0.4/libexec/nix-ld");
    file_at(&stub);
    file_at(&nix_ld);
    // As NixOS links it: the loader path, then a store path.
    let loader = dir.path().join("lib64/ld-linux-x86-64.so.2");
    fs::create_dir(dir.path().join("lib64")).expect("folder");
    let program = dir.path().join("app");
    fs::write(&program, elf_fixture(Some(&loader))).expect("program");

    symlink(&stub, &loader).expect("stub link");
    let error = check_interpreter(fake_cargo(dir.path(), &program, 0)).expect_err("stub");
    assert_eq!(error.interpreter, loader);
    assert!(
        error.to_string().contains("only the stub of NixOS"),
        "{error}"
    );

    fs::remove_file(&loader).expect("unlink");
    symlink(&nix_ld, &loader).expect("nix-ld link");
    assert_eq!(
        check_interpreter(fake_cargo(dir.path(), &program, 0)),
        Ok(())
    );
}

#[test]
fn the_check_passes_when_it_cannot_decide_or_needs_no_interpreter() {
    let dir = TempDir::new().expect("temp dir");
    let missing = dir.path().join("missing/ld.so");
    let dynamic = dir.path().join("dynamic");
    fs::write(&dynamic, elf_fixture(Some(&missing))).expect("program");
    let static_program = dir.path().join("static");
    fs::write(&static_program, elf_fixture(None)).expect("program");
    let script = dir.path().join("script");
    fs::write(&script, "#!/bin/sh\n").expect("script");

    for (program, exit_code) in [
        (&static_program, 0),
        (&script, 0),
        (&dir.path().join("gone"), 0),
        (&dynamic, 101),
    ] {
        assert_eq!(
            check_interpreter(fake_cargo(dir.path(), program, exit_code)),
            Ok(()),
            "{} {exit_code}",
            program.display()
        );
    }
    let no_cargo = Command::new(dir.path().join("no-cargo"));
    assert_eq!(check_interpreter(no_cargo), Ok(()));
}
