//! The plain mode steps of the remote script against a local `sh`. `PATH`
//! holds links to the tools of the script only, so the test decides
//! whether the host has rustup: the host of the test runner can have its
//! own. Fake `uname`, `curl`, `rustup-init`, and `rustup` scripts stand in
//! for the system and the network; nothing leaves the temporary folder.

use std::{
    env,
    fs::{self, File},
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
};

use offload_core::{
    BOOTSTRAP_COMMAND, PlainSteps, RUSTUP_PHASE_LINE, RemoteScript, Repair, RustupInstall,
    ScriptCommand, ShellWord, TOOLCHAIN_PHASE_LINE, ToolchainSource,
};
use tempfile::TempDir;

use crate::{
    dashboard::Publisher,
    runner::{CallOutput, CallStop, LocalStreams, RunOutcome, run},
};

/// The tools of the script, of its bootstrap, and of the fakes.
const TOOLS: [&str; 10] = [
    "sh", "dd", "env", "mkdir", "rm", "chmod", "cp", "flock", "wc", "sleep",
];

/// The remote root, relative to `$HOME`, which the transport sets to the
/// temporary folder.
const ROOT: &str = "root";
const WORK_DIR: &str = "root/ws/key/src";

fn word(value: &str) -> ShellWord {
    ShellWord::quote(value).expect("test values have no NUL byte")
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("temp paths are UTF-8")
}

fn find_tool(name: &str) -> PathBuf {
    let path = env::var_os("PATH").expect("PATH names the shell tools");
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("{name} is on PATH"))
}

fn fake(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}")).expect("write fake");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// The remote host in a temporary folder: `bin/` with the tools and the
/// fakes, the home folder, the stand-ins that the download delivers, and
/// the logs.
struct Remote {
    dir: TempDir,
}

impl Remote {
    fn new() -> Self {
        let remote = Self {
            dir: TempDir::new().expect("temp dir"),
        };
        for dir in ["bin", "stand-ins", WORK_DIR] {
            fs::create_dir_all(remote.path(dir)).expect("folder");
        }
        for tool in TOOLS {
            symlink(find_tool(tool), remote.path("bin").join(tool)).expect("link tool");
        }
        let log = remote.path("log");
        let (log, stand_ins) = (path_str(&log), remote.path("stand-ins"));
        let stand_ins = path_str(&stand_ins);
        fake(
            &remote.path("bin/uname"),
            "case $1 in -s) echo Linux ;; -m) echo x86_64 ;; *) exit 64 ;; esac\n",
        );
        // Records its arguments, and delivers the stand-in rustup-init.
        fake(
            &remote.path("bin/curl"),
            &format!(
                "printf '%s\\n' \"$@\" >'{log}.curl'\n\
                 while [ \"$#\" -gt 0 ]; do\n  \
                 if [ \"$1\" = --output ]; then out=$2; fi\n  shift\ndone\n\
                 cp '{stand_ins}/rustup-init' \"$out\"\n"
            ),
        );
        // Records its arguments and its homes, and installs the stand-in
        // rustup.
        fake(
            &remote.path("stand-ins/rustup-init"),
            &format!(
                "printf 'rustup-init %s RUSTUP_HOME=%s CARGO_HOME=%s\\n' \"$*\" \"$RUSTUP_HOME\" \
                 \"$CARGO_HOME\" >>'{log}'\n\
                 mkdir -p \"$CARGO_HOME/bin\" \"$RUSTUP_HOME\"\n\
                 cp '{stand_ins}/rustup' \"$CARGO_HOME/bin/rustup\"\n"
            ),
        );
        // A toolchain is a folder with a `cargo` that prints its arguments.
        // A missing one is installed by `toolchain install`, or by `which`
        // unless `RUSTUP_AUTO_INSTALL=0`, as rustup does.
        fake(
            &remote.path("stand-ins/rustup"),
            &format!(
                r#"printf 'rustup %s RUSTUP_TOOLCHAIN=%s\n' "$*" "${{RUSTUP_TOOLCHAIN-}}" >>'{log}'
bin=$RUSTUP_HOME/toolchains/${{RUSTUP_TOOLCHAIN:-file}}/bin
install() {{
  mkdir -p "$bin"
  printf '#!/bin/sh\necho "toolchain cargo $*"\n' >"$bin/cargo"
  chmod +x "$bin/cargo"
}}
case $1 in
  which)
    if [ ! -x "$bin/cargo" ]; then
      [ "${{RUSTUP_AUTO_INSTALL-}}" != 0 ] || exit 1
      install
    fi
    echo "$bin/cargo" ;;
  toolchain) install ;;
  *) exit 64 ;;
esac
"#
            ),
        );
        remote
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The script of one call: the plain steps around `cargo build`, with
    /// all remote paths as home paths, as in production.
    fn script(&self, toolchain: ToolchainSource, install: RustupInstall) -> RemoteScript {
        let home_path = |path: &str| ShellWord::home_path(path).expect("relative path");
        let plain =
            PlainSteps::new(ROOT, home_path(WORK_DIR), toolchain, install).expect("relative root");
        RemoteScript::builder(
            home_path("root/ws/key"),
            home_path(WORK_DIR),
            ScriptCommand::new(word("cargo")).arg(word("build")),
        )
        .guard(plain.guard())
        .after_pack(plain.rustup())
        .after_pack(plain.toolchain())
        .build()
    }

    /// Runs `script` with `sh`, `$HOME` in the temporary folder, only
    /// `bin/` on `PATH`, and the variables `host_env` of the host. An outer
    /// `sh` appends the standard error of the call to the file `stderr`.
    fn run(&self, script: &RemoteScript, host_env: &[(&str, &Path)]) -> (RunOutcome, String) {
        let stderr = word(path_str(&self.path("stderr")));
        let mut transport = Command::new(self.path("bin/sh"));
        transport
            .arg("-c")
            .arg(format!("exec 2>>{stderr}; {BOOTSTRAP_COMMAND}"))
            .env("PATH", self.path("bin"))
            .env("HOME", self.dir.path())
            .envs(host_env.iter().copied())
            .current_dir(self.path("bin"))
            .process_group(0);
        let mut output = Vec::new();
        let outcome = run(
            transport,
            script,
            None,
            &mut CallOutput {
                output: &mut output,
                publisher: &Publisher::disabled(),
                streams: LocalStreams::TERMINALS,
            },
            &CallStop::default(),
        )
        .expect("run");
        (outcome, String::from_utf8(output).expect("UTF-8 output"))
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }
}

fn exit_code(outcome: &RunOutcome) -> Option<i32> {
    match outcome {
        RunOutcome::Finished { exit, .. } => exit.code(),
        RunOutcome::Repair(_) | RunOutcome::Stopped => None,
    }
}

#[test]
fn a_host_without_rustup_answers_missing_rustup_and_changes_nothing() {
    let remote = Remote::new();
    let (outcome, output) = remote.run(
        &remote.script(ToolchainSource::Stable, RustupInstall::Ask),
        &[],
    );
    assert!(
        matches!(outcome, RunOutcome::Repair(Repair::MissingRustup)),
        "{outcome:?}"
    );
    assert_eq!(output, "");
    assert!(!remote.path("root/rustup").exists());
    assert_eq!(remote.read("log"), "", "no rustup and no download ran");
    assert!(!remote.path("log.curl").exists());
}

#[test]
fn after_a_yes_the_call_installs_rustup_and_the_toolchain_once() {
    let remote = Remote::new();
    let (outcome, output) = remote.run(
        &remote.script(ToolchainSource::Stable, RustupInstall::Approved),
        &[],
    );
    assert_eq!(exit_code(&outcome), Some(0), "{outcome:?}");
    assert_eq!(output, "toolchain cargo build\n");

    // D-049: exactly these options, and the system of the host.
    let rustup = remote.path("root/rustup");
    let init = rustup.join("rustup-init");
    assert_eq!(
        remote.read("log.curl"),
        format!(
            "--proto\n=https\n--tlsv1.2\n--fail\n--silent\n--show-error\n--location\n\
             --connect-timeout\n30\n--speed-limit\n1\n--speed-time\n60\n--output\n{}\n--\n\
             https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init\n",
            init.display()
        )
    );
    assert!(!init.exists(), "the installer is removed after the run");
    assert!(rustup.join("lock").exists());
    let stable = rustup.join("home/toolchains/stable/bin");
    assert_eq!(
        remote.read("log"),
        format!(
            "rustup-init -y --no-modify-path --default-toolchain none RUSTUP_HOME={home} \
             CARGO_HOME={cargo}\n\
             rustup which cargo RUSTUP_TOOLCHAIN=stable\n\
             rustup toolchain install --no-self-update stable RUSTUP_TOOLCHAIN=stable\n\
             rustup which cargo RUSTUP_TOOLCHAIN=stable\n",
            home = rustup.join("home").display(),
            cargo = rustup.join("cargo").display(),
        )
    );
    assert!(stable.join("cargo").is_file());
    let stderr = remote.read("stderr");
    assert_eq!(
        stderr.lines().collect::<Vec<_>>(),
        [RUSTUP_PHASE_LINE, TOOLCHAIN_PHASE_LINE]
    );

    // The next call finds both, asks nothing, and downloads nothing.
    File::create(remote.path("log")).expect("clear log");
    fs::remove_file(remote.path("log.curl")).expect("clear curl log");
    let (outcome, output) = remote.run(
        &remote.script(ToolchainSource::Stable, RustupInstall::Ask),
        &[],
    );
    assert_eq!(exit_code(&outcome), Some(0), "{outcome:?}");
    assert_eq!(output, "toolchain cargo build\n");
    assert_eq!(
        remote.read("log"),
        "rustup which cargo RUSTUP_TOOLCHAIN=stable\n"
    );
    assert!(!remote.path("log.curl").exists());
    assert_eq!(remote.read("stderr"), stderr, "no new phase line");
}

#[test]
fn rustup_on_the_path_wins_and_a_toolchain_file_decides_the_toolchain() {
    let remote = Remote::new();
    fs::copy(remote.path("stand-ins/rustup"), remote.path("bin/rustup")).expect("rustup");
    // The rustup of the host keeps its own RUSTUP_HOME; the toolchain file
    // wins over RUSTUP_TOOLCHAIN of the host.
    let (outcome, output) = remote.run(
        &remote.script(ToolchainSource::ProjectFile, RustupInstall::Ask),
        &[
            ("RUSTUP_HOME", &remote.path("rustup-home")),
            ("RUSTUP_TOOLCHAIN", Path::new("nightly")),
        ],
    );
    assert_eq!(exit_code(&outcome), Some(0), "{outcome:?}");
    assert_eq!(output, "toolchain cargo build\n");
    assert_eq!(
        remote.read("log"),
        "rustup which cargo RUSTUP_TOOLCHAIN=\n\
         rustup toolchain install --no-self-update RUSTUP_TOOLCHAIN=\n\
         rustup which cargo RUSTUP_TOOLCHAIN=\n",
        "the toolchain file decides, not RUSTUP_TOOLCHAIN of the host"
    );
    assert!(
        remote
            .path("rustup-home/toolchains/file/bin/cargo")
            .is_file()
    );
    assert!(!remote.path("root/rustup").exists());
}
