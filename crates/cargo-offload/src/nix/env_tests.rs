//! The client side of Nix mode, with a fake `nix` script in a temporary
//! folder in place of Nix.

use std::{os::unix::fs::PermissionsExt, path::Path};

use offload_core::{ClientId, ControlDir};
use tempfile::TempDir;

use super::*;

const DRV: &str = "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell.drv";

fn host(name: &str) -> Host {
    Host::parse(name.to_owned()).expect("valid host")
}

fn system(name: &str) -> NixSystem {
    NixSystem::parse(name).expect("valid system")
}

fn worktree(path: &str) -> WorktreeKey {
    WorktreeKey::new(ClientId::from_bytes([7; 16]), Path::new(path)).expect("key")
}

/// Writes an executable `sh` script `name` into `dir`.
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}")).expect("write script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// A fake `nix` that records its arguments, its folder, and `NIX_SSHOPTS`
/// in `log`, then runs `body`.
fn fake_nix(dir: &Path, body: &str) -> (NixCli, PathBuf) {
    let log = dir.join("nix.log");
    let program = script(
        dir,
        "nix",
        &format!(
            "printf 'args=%s\\npwd=%s\\nopts=%s\\n' \"$*\" \"$PWD\" \"${{NIX_SSHOPTS-}}\" >>'{}'\n{body}",
            log.display()
        ),
    );
    let nix = NixCli {
        program: program.into_os_string(),
    };
    (nix, log)
}

#[test]
fn flake_at_the_workspace_root_selects_nix_mode() {
    let root = TempDir::new().expect("temp dir");
    assert_eq!(
        EnvMode::detect(root.path()).expect("detect"),
        EnvMode::Plain
    );

    fs::create_dir(root.path().join("flake.nix")).expect("folder");
    assert_eq!(
        EnvMode::detect(root.path()).expect("detect"),
        EnvMode::Plain
    );

    fs::remove_dir(root.path().join("flake.nix")).expect("remove");
    fs::write(root.path().join("flake.nix"), "{ }").expect("flake");
    assert_eq!(
        EnvMode::detect(root.path()).expect("detect"),
        EnvMode::Nix(Flake {
            root: root.path().to_path_buf()
        })
    );
}

#[test]
fn both_modes_refuse_a_toolchain_argument() {
    let toolchain = [OsString::from("+nightly"), OsString::from("build")];
    assert_eq!(
        EnvMode::check_cargo_args(&toolchain),
        Err(ToolchainRefused("+nightly".to_owned()))
    );
    assert_eq!(
        EnvMode::check_cargo_args(&[OsString::from("build"), OsString::from("+x")]),
        Ok(())
    );
    assert_eq!(EnvMode::check_cargo_args(&[]), Ok(()));
}

#[test]
fn uname_answers_name_the_system_as_nix_does() {
    for (line, name) in [
        ("Linux x86_64", "x86_64-linux"),
        ("Linux aarch64", "aarch64-linux"),
        ("Darwin arm64", "aarch64-darwin"),
        ("FreeBSD amd64", "x86_64-freebsd"),
    ] {
        assert_eq!(NixSystem::from_uname(line), Some(system(name)), "{line}");
    }
    for line in ["", "Linux", "Linux x86_64 extra", "Linux x86/64"] {
        assert_eq!(NixSystem::from_uname(line), None, "{line:?}");
    }
}

#[test]
fn evaluate_runs_path_info_in_the_workspace_root() {
    let dir = TempDir::new().expect("temp dir");
    let (nix, log) = fake_nix(dir.path(), &format!("echo '{DRV}'\n"));
    let flake = Flake {
        root: dir.path().to_path_buf(),
    };

    let drv = flake
        .evaluate(&nix, &system("aarch64-darwin"))
        .expect("evaluate");
    assert_eq!(drv.as_str(), DRV);
    let log = fs::read_to_string(log).expect("log");
    assert_eq!(
        log,
        format!(
            "args=path-info --derivation .#devShells.aarch64-darwin.default\npwd={}\nopts=\n",
            dir.path().display()
        )
    );
}

#[test]
fn failed_evaluation_keeps_the_nix_error() {
    let dir = TempDir::new().expect("temp dir");
    let (nix, _) = fake_nix(dir.path(), "echo 'error: syntax error' >&2\nexit 1\n");
    let flake = Flake {
        root: dir.path().to_path_buf(),
    };

    let error = flake
        .evaluate(&nix, &system("x86_64-linux"))
        .expect_err("nix failed");
    assert!(
        matches!(&error, NixError::Failed { stderr, .. } if stderr == "error: syntax error"),
        "{error:?}"
    );
}

#[test]
fn remote_system_is_asked_once_for_each_host() {
    let dir = TempDir::new().expect("temp dir");
    let state = NixState::new(dir.path().join("state"));
    let query = |answer: &str| {
        let mut command = Command::new("sh");
        command.arg("-c").arg(format!("echo {answer}"));
        command
    };

    let first = state
        .remote_system(&host("user@build.example"), SystemQuery::Nix, || {
            query("x86_64-linux")
        })
        .expect("query");
    assert_eq!(first, system("x86_64-linux"));
    let cached = state
        .remote_system(&host("user@build.example"), SystemQuery::Uname, || {
            panic!("the cached system needs no query")
        })
        .expect("cache");
    assert_eq!(cached, first);
    let other = state
        .remote_system(&host("arm-box"), SystemQuery::Uname, || {
            query("Linux aarch64")
        })
        .expect("query");
    assert_eq!(other, system("aarch64-linux"));
}

#[test]
fn another_nix_state_version_is_ignored_and_replaced() {
    let dir = TempDir::new().expect("temp dir");
    let state = NixState::new(dir.path().join("state"));
    let system_path = dir.path().join("state/nix-system/box");
    fs::create_dir_all(system_path.parent().expect("parent")).expect("system folder");
    fs::write(&system_path, "cargo-offload nix state 0\nold-system\n").expect("old system");

    let queried = state
        .remote_system(&host("box"), SystemQuery::Nix, || {
            let mut command = Command::new("sh");
            command.arg("-c").arg("echo x86_64-linux");
            command
        })
        .expect("another version is queried again");
    assert_eq!(queried, system("x86_64-linux"));
    assert!(
        fs::read_to_string(&system_path)
            .expect("new system")
            .starts_with("cargo-offload nix state 1\n")
    );

    let worktree = worktree("/w/main");
    let system = system("x86_64-linux");
    let drv_path = dir
        .path()
        .join("state/nix-drv")
        .join(worktree.as_str())
        .join(system.as_str());
    fs::create_dir_all(drv_path.parent().expect("parent")).expect("drv folder");
    fs::write(&drv_path, "cargo-offload nix state 0\nold-drv\n").expect("old drv");
    assert_eq!(state.last_known(&worktree, &system).expect("read"), None);
    let drv = StoreDerivation::parse(DRV).expect("valid");
    state.remember(&worktree, &system, &drv).expect("replace");
    assert_eq!(
        state.last_known(&worktree, &system).expect("read"),
        Some(drv)
    );
}

#[test]
fn unexpected_system_answer_is_an_error_and_not_cached() {
    let dir = TempDir::new().expect("temp dir");
    let state = NixState::new(dir.path().join("state"));
    let query = || {
        let mut command = Command::new("sh");
        command.arg("-c").arg("echo 'Welcome to the host'");
        command
    };

    let error = state
        .remote_system(&host("box"), SystemQuery::Nix, query)
        .expect_err("not a system");
    assert!(
        matches!(error, NixError::UnexpectedOutput { .. }),
        "{error:?}"
    );
    assert!(
        !dir.path()
            .join("state")
            .join(SYSTEM_DIR)
            .join("box")
            .exists()
    );
}

#[test]
fn last_known_derivation_is_kept_for_each_worktree_and_system() {
    let dir = TempDir::new().expect("temp dir");
    let state = NixState::new(dir.path().to_path_buf());
    let (main, linked) = (worktree("/w/main"), worktree("/w/linked"));
    let (x86, arm) = (system("x86_64-linux"), system("aarch64-linux"));
    let drv = StoreDerivation::parse(DRV).expect("valid");

    assert_eq!(state.last_known(&main, &x86).expect("read"), None);
    state.remember(&main, &x86, &drv).expect("write");
    assert_eq!(state.last_known(&main, &x86).expect("read"), Some(drv));
    assert_eq!(state.last_known(&main, &arm).expect("read"), None);
    assert_eq!(state.last_known(&linked, &x86).expect("read"), None);
}

#[test]
fn copy_derivation_uses_the_shared_connection_without_the_host_separator() {
    let dir = TempDir::new().expect("temp dir");
    let (nix, log) = fake_nix(dir.path(), "");
    let ssh = SshOptions::new(ControlDir::new(Path::new("/run/user/1000/co")).expect("dir"));
    let drv = StoreDerivation::parse(DRV).expect("valid");

    nix.copy_derivation(&ssh, &host("hetzner"), &drv)
        .expect("copy");
    let log = fs::read_to_string(log).expect("log");
    let expected_opts = "-o ControlMaster=auto -o ControlPath=/run/user/1000/co/%C \
        -o ControlPersist=3600 -o ConnectTimeout=30 -o ServerAliveInterval=15 \
        -o ServerAliveCountMax=4 -o ForwardAgent=no";
    assert!(
        log.starts_with(&format!(
            "args=copy --derivation --to ssh-ng://hetzner {DRV}\n"
        )),
        "{log}"
    );
    assert!(log.ends_with(&format!("opts={expected_opts}\n")), "{log}");
}
