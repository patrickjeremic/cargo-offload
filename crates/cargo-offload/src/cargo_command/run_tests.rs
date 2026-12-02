//! The Cargo command end to end, with a local `sh` in place of `ssh`. The
//! user repository is a real git repository. The remote `PATH` starts with
//! fake `nix`, `nix-store`, `cargo`, and `flock` scripts; a fake local
//! `nix` answers the evaluation. Each call starts in its own process group,
//! as sshd starts a session without a TTY.
//!
//! The fakes write to a log file, and report events on a FIFO that the
//! test holds open for reading and writing, so a write never blocks and
//! the test waits for each event without a sleep. With the control file
//! `eval-gate`, the fake evaluation waits for its answer on a second FIFO,
//! the gate.

use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    os::unix::{
        ffi::OsStringExt,
        fs::{PermissionsExt, symlink},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use offload_core::{
    BOOTSTRAP_COMMAND, CommitId, NamespaceRefusal, QuoteError, Repair, StoreDerivation, Terminal,
    dashboard::{CallProcess, CallState, ProcessStart},
};
use tempfile::TempDir;

use super::*;
use crate::{
    cargo_command::target::{TargetSyncError, TargetTransfer},
    cli::CargoRequest,
    nix::NixError,
    plain::PlainError,
};

const CLIENT: ClientId = ClientId::from_bytes([7; ClientId::LEN]);
const DRV_A: &str = "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell.drv";
const HASH_A: &str = "0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc";
const DRV_B: &str = "/nix/store/1d9l4hfsz6i5bd1qacil2g9x1sswdlyd-nix-shell.drv";
const HASH_B: &str = "1d9l4hfsz6i5bd1qacil2g9x1sswdlyd";

/// git without the system and global configuration of the host, with a
/// fixed identity for the commits of the fixture.
fn isolated_git() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid");
    command
}

/// Runs git in `dir` and tells whether it succeeded.
fn git_status(dir: &Path, args: &[&str]) -> bool {
    isolated_git()
        .current_dir(dir)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run git")
        .success()
}

fn git(dir: &Path, args: &[&str]) {
    assert!(git_status(dir, args), "git {args:?} failed");
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().expect("a file in a folder")).expect("create folder");
    fs::write(path, content).expect("write file");
}

fn executable(path: &Path, body: &str) {
    write(path, &format!("#!/bin/sh\n{body}"));
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("temp paths are UTF-8")
}

fn host() -> Host {
    Host::parse("test-host".to_owned()).expect("valid host")
}

fn system() -> NixSystem {
    NixSystem::parse("x86_64-linux").expect("valid system")
}

fn drv(path: &str) -> StoreDerivation {
    StoreDerivation::parse(path).expect("valid derivation")
}

/// A user repository: `flake.nix`, ten files of 2 KB that zlib cannot
/// shrink much, and a small `crates/app/lib.rs`.
fn user_repo(dir: &Path, flake: bool) {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    for index in 0..10 {
        let content: String = (0..120)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                format!("{state:016x}\n")
            })
            .collect();
        write(&dir.join(format!("data/file{index}.txt")), &content);
    }
    write(&dir.join("crates/app/lib.rs"), "fn one() {}\nfn two() {}\n");
    // As `cargo new` writes it: the snapshot then leaves the local target
    // out.
    write(&dir.join(".gitignore"), "/target\n");
    if flake {
        write(&dir.join("flake.nix"), "{ }\n");
    }
    git(dir, &["init", "-q"]);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
}

/// The local machine and the remote home in one temporary folder.
struct Fixture {
    _temp: TempDir,
    /// The canonical path of the temporary folder: git reports the
    /// worktree as a canonical path.
    root: PathBuf,
}

/// The test ends of the FIFOs, held open for reading and writing.
struct Fifos {
    events: BufReader<File>,
    gate: File,
}

impl Fifos {
    fn next_event(&mut self) -> String {
        let mut line = String::new();
        self.events.read_line(&mut line).expect("event");
        line
    }

    fn answer_evaluation(&mut self, drv: &str) {
        writeln!(self.gate, "{drv}").expect("gate");
    }
}

impl Fixture {
    fn new() -> (Self, Fifos) {
        let temp = TempDir::new().expect("temp dir");
        let root = fs::canonicalize(temp.path()).expect("canonical temp dir");
        let fixture = Self { _temp: temp, root };
        for dir in ["home", "store", "ctl", "state"] {
            fs::create_dir(fixture.path(dir)).expect("folder");
        }
        for fifo in ["events", "gate", "never", "exited"] {
            let status = Command::new("mkfifo")
                .arg(fixture.path(fifo))
                .status()
                .expect("mkfifo");
            assert!(status.success());
        }
        fixture.write_fakes();
        fixture.control("exit", "0");
        fixture.control("eval", DRV_A);
        user_repo(&fixture.user(), true);
        let open = |name| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(fixture.path(name))
                .expect("open FIFO")
        };
        let fifos = Fifos {
            events: BufReader::new(open("events")),
            gate: open("gate"),
        };
        (fixture, fifos)
    }

    /// A fixture whose remote store holds the dev shell `DRV_A` and whose
    /// Cargo builds `LIB_UNIT` as `lib-v1`.
    fn building_the_library() -> (Self, Fifos) {
        let (fixture, fifos) = Self::new();
        fixture.in_remote_store(DRV_A);
        fixture.control("units", &format!("{LIB_UNIT} lib-v1"));
        (fixture, fifos)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn user(&self) -> PathBuf {
        self.path("user")
    }

    fn app(&self) -> PathBuf {
        self.user().join("crates/app")
    }

    /// Writes the control file `name` of the fakes.
    fn control(&self, name: &str, value: &str) {
        write(&self.path("ctl").join(name), &format!("{value}\n"));
    }

    /// Marks `drv` as valid in the fake remote store.
    fn in_remote_store(&self, drv: &str) {
        let name = Path::new(drv).file_name().expect("store path name");
        write(&self.path("store").join(name), "");
    }

    fn write_fakes(&self) {
        let [log, store, ctl, events, gate, never] =
            ["log", "store", "ctl", "events", "gate", "never"].map(|name| self.path(name));
        let [log, store, ctl, events, gate, never] =
            [&log, &store, &ctl, &events, &gate, &never].map(|path| path_str(path));
        let rbin = self.path("rbin");
        executable(
            &rbin.join("nix-store"),
            &format!(
                "printf 'nix-store %s\\n' \"$*\" >>'{log}'\n[ -e '{store}'/\"${{2##*/}}\" ]\n"
            ),
        );
        // Realises a profile as a folder, and enters it with its path in
        // FAKE_PROFILE.
        executable(
            &rbin.join("nix"),
            &format!(
                r#"printf 'nix %s\n' "$*" >>'{log}'
[ "$1" = develop ] || exit 64
if [ "$3" = --profile ]; then mkdir -p -- "$4"; exit 0; fi
[ "$3" = -c ] || exit 64
FAKE_PROFILE=$2
export FAKE_PROFILE
shift 3
exec "$@"
"#
            ),
        );
        // `cargo metadata` logs its arguments and names the target folder
        // of the control file `target-dir`, relative to the folder of the
        // call as `CARGO_TARGET_DIR`, else `target` of the work tree, or
        // fails with the control file `metadata-fail`.
        //
        // A build logs the derivation hash of its dev shell, its folder, and
        // its arguments. With `block-<hash>`, it blocks until a signal ends
        // it. It writes each unit of the control file `units` (`<unit
        // folder> <content>` per line) in the build-dir layout of the target
        // folder. The script maps the units to calls by the change time of
        // their files, which the clock gives in the order of the writes, and
        // gives every unit file the local time of its call.
        let target = self.remote_src().join("target");
        let target = path_str(&target);
        executable(
            &rbin.join("cargo"),
            &format!(
                r#"t=$(cat '{ctl}'/target-dir 2>/dev/null || echo '{target}')
case $t in /*) ;; *) t=$(pwd -P)/$t ;; esac
printf 'environment %s CI=%s CARGO_INCREMENTAL=%s CARGO_PROFILE_DEV_DEBUG=%s CARGO_PROFILE_REMOTE_ONLY=%s\n' \
  "$1" "${{CI-unset}}" "${{CARGO_INCREMENTAL-unset}}" \
  "${{CARGO_PROFILE_DEV_DEBUG-unset}}" "${{CARGO_PROFILE_REMOTE_ONLY-unset}}" >>'{log}'
if [ "$1" = metadata ]; then
  printf '%s\n' "$*" >>'{log}'
  if [ -e '{ctl}'/metadata-fail ]; then
    echo 'error: could not find `Cargo.toml`' >&2
    exit 101
  fi
  printf '{{"packages":[],"resolve":null,"target_directory":"%s","version":1}}\n' "$t"
  exit 0
fi
h=${{FAKE_PROFILE%/profile}}
h=${{h##*/}}
printf 'cargo %s %s %s\n' "$h" "$(pwd -P)" "$*" >>'{log}'
if [ -e '{ctl}'/block-"$h" ]; then
  printf 'blocked\n' >'{events}'
  read -r _ <'{never}' || exit 1
fi
if [ -f '{ctl}'/units ]; then
  while read -r unit content; do
    [ -n "$unit" ] || continue
    p=${{unit%%/build/*}}
    mkdir -p "$t/$unit"/fingerprint "$t/$unit"/out
    : >"$t/$p"/.cargo-lock
    echo "$content" >"$t/$unit"/fingerprint/dep-lib-app
    echo "$content" >"$t/$unit"/out/libapp.rlib
  done <'{ctl}'/units
fi
if [ -f '{ctl}'/cargo-fail ]; then
  cat '{ctl}'/cargo-fail >&2
fi
printf 'ran %s\n' "$*"
printf 'done %s\n' "$h" >'{events}'
exit "$(cat '{ctl}'/exit)"
"#
            ),
        );
        // Counts the calls by their workspace lock.
        executable(
            &rbin.join("flock"),
            &format!(
                "if [ \"$1\" = 9 ]; then printf 'call\\n' >>'{log}'; fi\n\
                 PATH=${{PATH#*:}} exec flock \"$@\"\n"
            ),
        );
        executable(
            &rbin.join("sha256sum"),
            &format!(
                "printf 'sha256sum\\n' >>'{log}'\nPATH=${{PATH#*:}}\nexport PATH\nexec sha256sum \"$@\"\n"
            ),
        );
        // Refuses user namespaces, so the tests do not depend on the test
        // host; the direct method then gives Cargo the local CARGO_HOME.
        executable(&rbin.join("unshare"), "exit 1\n");
        // A disk with plenty of free space, so the free-space floor check
        // after each call deletes nothing, whatever the disk of the test
        // host holds.
        executable(
            &rbin.join("df"),
            "printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n\
             fake 1000000000 0 1000000000 0%% /\\n'\n",
        );
        // The local `cargo metadata`: a workspace without path dependencies.
        executable(
            &self.path("lcargo"),
            "printf '{\"workspace_root\":\"%s\",\"packages\":[]}\\n' \"$(pwd -P)\"\n",
        );
        executable(
            &self.path("lnix"),
            &format!(
                r#"printf 'local-nix %s\n' "$*" >>'{log}'
[ "$1" = path-info ] || exit 64
if [ -e '{ctl}'/eval-gate ]; then
  read -r drv <'{gate}' || exit 1
  echo "$drv"
else
  cat '{ctl}'/eval
fi
"#
            ),
        );
    }

    fn command(&self, dir: &Path, args: &[&str]) -> Result<CargoCommand, CargoError> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        self.command_os(dir, &args)
    }

    fn command_os(&self, dir: &Path, args: &[OsString]) -> Result<CargoCommand, CargoError> {
        self.command_on(dir, args, system())
    }

    /// A command from a local machine of system `local_system`.
    fn command_on(
        &self,
        dir: &Path,
        args: &[OsString],
        local_system: NixSystem,
    ) -> Result<CargoCommand, CargoError> {
        let repository = Repository::discover_with(dir, isolated_git).expect("discover");
        let local = LocalContext {
            home: Some(self.path("local-home")),
            cargo_home: self.cargo_home(),
            rustup_home: None,
            state_dir: self.path("state"),
            system: local_system,
            target_creation: TargetCreation::Plain,
            build_env: CargoBuildEnv::default(),
            cargo: self.path("lcargo").into_os_string(),
        };
        let request = CargoRequest::new(args.to_vec(), false);
        CargoCommand::new(
            repository,
            dir,
            &local,
            &host(),
            CLIENT,
            &request,
            ProgressWidth::WITHOUT_TERMINAL,
        )
    }

    /// The local `CARGO_HOME`. The remote user can create it, so the
    /// direct method applies.
    fn cargo_home(&self) -> PathBuf {
        self.path("local-cargo")
    }

    /// One `cargo offload <args>` in `dir`: the exit code and the output.
    fn run(&self, dir: &Path, args: &[&str]) -> (Result<u8, CargoError>, String) {
        let command = self.command(dir, args).expect("command");
        self.run_command(&command)
    }

    fn run_command(&self, command: &CargoCommand) -> (Result<u8, CargoError>, String) {
        self.run_published(command, &Publisher::disabled())
    }

    /// One call of `command` that publishes its state to `publisher`.
    /// Nobody answers the rustup prompt.
    fn run_published(
        &self,
        command: &CargoCommand,
        publisher: &Publisher,
    ) -> (Result<u8, CargoError>, String) {
        let mut prompt = RustupPrompt::new(Terminal::Absent, io::empty(), io::sink());
        self.run_asked(command, publisher, &mut prompt)
    }

    /// One call of `command` that publishes its state to `publisher`, and
    /// asks the rustup prompt with `prompt`.
    fn run_asked(
        &self,
        command: &CargoCommand,
        publisher: &Publisher,
        prompt: &mut RustupPrompt<impl BufRead, impl Write>,
    ) -> (Result<u8, CargoError>, String) {
        let nix = NixCli::with_program(self.path("lnix").into_os_string());
        let mut output = Vec::new();
        let result = command.run(
            self,
            &CallContext {
                nix: &nix,
                state: &self.state(),
                methods: &PathMethods::new(&self.path("state")),
                system: &system(),
            },
            &mut CallOutput {
                output: &mut output,
                publisher,
                streams: LocalStreams::TERMINALS,
            },
            prompt,
        );
        (result, String::from_utf8(output).expect("UTF-8 output"))
    }

    /// The local target of the user worktree.
    fn local_target(&self) -> PathBuf {
        self.user().join("target")
    }

    fn state(&self) -> NixState {
        NixState::new(self.path("state"))
    }

    fn worktree(&self) -> WorktreeKey {
        WorktreeKey::new(CLIENT, &self.user()).expect("absolute worktree")
    }

    fn confirmed(&self) -> Vec<CommitId> {
        let repository = Repository::discover_with(&self.user(), isolated_git).expect("discover");
        repository.confirmed(&host()).load().expect("load")
    }

    /// The work tree of the worktree in the remote home.
    fn remote_src(&self) -> PathBuf {
        self.path("home/.cache/cargo-offload/ws")
            .join(self.worktree().as_str())
            .join("src")
    }

    /// The call markers of the worktree in the remote home, sorted.
    fn remote_calls(&self) -> PathBuf {
        self.path("home/.cache/cargo-offload/ws")
            .join(self.worktree().as_str())
            .join("calls")
    }

    fn marker_names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.remote_calls())
            .expect("calls")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .into_string()
                    .expect("UTF-8")
            })
            .collect();
        names.sort_unstable();
        names
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn log_count(&self, prefix: &str) -> usize {
        self.log()
            .iter()
            .filter(|line| line.starts_with(prefix))
            .count()
    }

    /// The derivation hashes of the Cargo runs, in order.
    fn cargo_runs(&self) -> Vec<String> {
        self.log()
            .iter()
            .filter_map(|line| line.strip_prefix("cargo "))
            .map(|rest| rest.split(' ').next().expect("hash").to_owned())
            .collect()
    }

    /// The packs in the remote repository: object count and bytes. A
    /// thin pack is stored with its delta bases, so the bytes bound the
    /// sent bytes from above.
    fn remote_packs(&self) -> Vec<(u32, u64)> {
        let repos = self.path("home/.cache/cargo-offload/repos/v1");
        let mut packs = Vec::new();
        for repo in fs::read_dir(repos).expect("repositories") {
            let pack_dir = repo.expect("entry").path().join("repo.git/objects/pack");
            for entry in fs::read_dir(pack_dir).expect("pack folder") {
                let path = entry.expect("entry").path();
                if path
                    .extension()
                    .is_some_and(|extension| extension == "pack")
                {
                    let bytes = fs::read(&path).expect("pack");
                    assert_eq!(&bytes[..4], b"PACK");
                    let objects = u32::from_be_bytes(bytes[8..12].try_into().expect("4 bytes"));
                    packs.push((objects, bytes.len() as u64));
                }
            }
        }
        packs
    }
}

impl RemoteHost for Fixture {
    /// `sh` with the bootstrap in the remote home, the fakes first on
    /// `PATH`, then the `PATH` of the test or, when it exists, `hostbin/`,
    /// and git without the configuration of the host.
    ///
    /// With the control file `signal-exit`, which this call removes, the
    /// transport first opens the FIFO `exited` for writing and keeps it
    /// open until it exits; the reader then sees the end of file.
    fn script_command(&self) -> Command {
        let mut path = self.path("rbin").into_os_string();
        path.push(":");
        if self.path("hostbin").is_dir() {
            path.push(self.path("hostbin"));
        } else {
            path.push(env::var_os("PATH").expect("PATH names the shell tools"));
        }
        let mut command = Command::new("sh");
        if fs::remove_file(self.path("ctl/signal-exit")).is_ok() {
            command
                .arg("-c")
                .arg(r#"exec 7>"$1"; exec sh -c "$2""#)
                .arg("sh")
                .arg(self.path("exited"));
        } else {
            command.arg("-c");
        }
        command
            .arg(BOOTSTRAP_COMMAND)
            .env("PATH", path)
            .env("HOME", self.path("home"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(self.path("home"))
            .process_group(0);
        if self.path("ctl/remote-login-env").exists() {
            command
                .env("CI", "remote")
                .env("CARGO_PROFILE_REMOTE_ONLY", "remote");
        }
        command
    }

    /// Logs the copy, and makes the derivation valid unless the control
    /// file `copy-noop` exists.
    fn copy_derivation(&self, drv: &StoreDerivation) -> Result<(), NixError> {
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path("log"))
            .expect("log");
        writeln!(log, "copy {drv}").expect("log");
        if !self.path("ctl/copy-noop").exists() {
            self.in_remote_store(drv.as_str());
        }
        Ok(())
    }

    /// A local rsync from the remote home. With the control file
    /// `transfer-fail`, the source is missing, so rsync fails.
    fn target_transfer(&self, remote_dir: &str) -> TargetTransfer {
        let dir = if self.path("ctl/transfer-fail").exists() {
            "missing"
        } else {
            remote_dir
        };
        let mut source = self.path("home").join(dir).into_os_string();
        source.push("/");
        let mut rsync = Command::new("sh");
        rsync
            .arg("-c")
            .arg(format!(
                "printf 'local-rsync %s\\n' \"$*\" >>'{}'\nexec rsync \"$@\"",
                path_str(&self.path("log"))
            ))
            .arg("rsync");
        TargetTransfer { rsync, source }
    }
}

#[test]
fn local_build_settings_reach_cargo_and_its_target_metadata() {
    let (fixture, _fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    fixture.control("remote-login-env", "");
    let mut command = fixture
        .command(&fixture.user(), &["check"])
        .expect("command");
    command.build_env = CargoBuildEnv::from_env([
        ("CI", "local value"),
        ("CARGO_INCREMENTAL", "0"),
        ("CARGO_PROFILE_DEV_DEBUG", "2"),
    ])
    .expect("valid settings");

    let (result, _) = fixture.run_command(&command);
    assert_eq!(result.expect("call"), 0);

    let environments: Vec<String> = fixture
        .log()
        .into_iter()
        .filter(|line| line.starts_with("environment "))
        .collect();
    assert_eq!(
        environments,
        [
            "environment check CI=local value CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=2 \
             CARGO_PROFILE_REMOTE_ONLY=unset",
            "environment metadata CI=local value CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=2 \
             CARGO_PROFILE_REMOTE_ONLY=unset",
        ]
    );
}

#[test]
fn remote_login_build_settings_are_unset_without_local_values() {
    let (fixture, _fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    fixture.control("remote-login-env", "");

    let (result, _) = fixture.run(&fixture.user(), &["build"]);
    assert_eq!(result.expect("call"), 0);

    let environments: Vec<String> = fixture
        .log()
        .into_iter()
        .filter(|line| line.starts_with("environment "))
        .collect();
    assert_eq!(
        environments,
        [
            "environment build CI=unset CARGO_INCREMENTAL=unset CARGO_PROFILE_DEV_DEBUG=unset \
             CARGO_PROFILE_REMOTE_ONLY=unset",
            "environment metadata CI=unset CARGO_INCREMENTAL=unset CARGO_PROFILE_DEV_DEBUG=unset \
             CARGO_PROFILE_REMOTE_ONLY=unset",
        ]
    );
}

#[test]
fn clippy_warns_only_when_the_driver_paths_cannot_match() {
    let direct = PathMethod::Direct(NamespaceRefusal::UserNamespace);
    assert_eq!(clippy_warning_reason(false, false, direct), None);
    assert_eq!(
        clippy_warning_reason(true, true, PathMethod::Namespace),
        None
    );
    assert_eq!(
        clippy_warning_reason(true, true, direct),
        Some(paths::ClippyWarningReason::NoNamespace(
            NamespaceRefusal::UserNamespace
        ))
    );
    assert_eq!(
        clippy_warning_reason(true, false, PathMethod::Namespace),
        Some(paths::ClippyWarningReason::NoRustup)
    );
    assert_eq!(
        clippy_warning_reason(true, false, direct),
        Some(paths::ClippyWarningReason::NoRustup)
    );
}

#[test]
fn calls_run_in_the_relative_folder_and_pass_the_exit_code_through() {
    let (fixture, _fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);

    println!("step: first call");
    let (result, output) = fixture.run(&fixture.app(), &["test", "-p", "app"]);
    assert_eq!(result.expect("first call"), 0);
    assert_eq!(output, "ran test -p app\n");
    let work_folder = fixture.remote_src().join("crates/app");
    assert_eq!(
        fixture.log().iter().find(|line| line.starts_with("cargo ")),
        Some(&format!(
            "cargo {HASH_A} {} test -p app",
            work_folder.display()
        ))
    );
    let packs = fixture.remote_packs();
    assert_eq!(packs.len(), 1);
    let (full_objects, full_bytes) = packs[0];
    assert!(full_objects >= 15, "a full pack: {packs:?}");
    assert_eq!(
        fixture
            .state()
            .last_known(&fixture.worktree(), &system())
            .expect("state"),
        Some(drv(DRV_A))
    );
    assert_eq!(fixture.confirmed().len(), 1);
    // The fake unshare refuses the namespace; the direct method creates
    // the local CARGO_HOME, and the client records the method of the host.
    assert!(fixture.cargo_home().is_dir());
    assert_eq!(
        fs::read_to_string(fixture.path("state/path-method/test-host")).expect("path method"),
        "cargo-offload path method 1\ndirect userns\n"
    );

    println!("step: second call after a one-line edit, Cargo fails");
    write(
        &fixture.app().join("lib.rs"),
        "fn one() {}\nfn two() {}\nfn three() {}\n",
    );
    fixture.control("exit", "101");
    let (result, _) = fixture.run(&fixture.app(), &["test"]);
    assert_eq!(result.expect("second call"), 101);
    assert_eq!(
        fs::read_to_string(work_folder.join("lib.rs")).expect("synced file"),
        "fn one() {}\nfn two() {}\nfn three() {}\n"
    );
    let packs = fixture.remote_packs();
    assert_eq!(packs.len(), 2);
    let &(objects, bytes) = packs
        .iter()
        .find(|&&pack| pack != (full_objects, full_bytes))
        .expect("a second pack");
    assert!(
        objects < full_objects && bytes * 10 < full_bytes,
        "small pack {objects} objects, {bytes} bytes; full pack {full_bytes} bytes"
    );
    assert_eq!(fixture.log_count("call"), 2, "{:?}", fixture.log());

    println!("step: ssh exit code 255 is a connection error");
    fixture.control("exit", "255");
    let (result, _) = fixture.run(&fixture.user(), &["build"]);
    let error = result.expect_err("connection error");
    assert!(matches!(error, CargoError::Connection), "{error:?}");
    assert_eq!(error.exit_code(), 255);
}

#[test]
fn stale_tree_sends_one_full_pack() {
    let (fixture, _fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    println!("step: first call");
    assert_eq!(fixture.run(&fixture.user(), &["build"]).0.expect("call"), 0);
    let first = fixture.confirmed();

    println!("step: the host lost its repository; call after an edit");
    fs::remove_dir_all(fixture.path("home/.cache/cargo-offload/repos/v1")).expect("wipe");
    write(&fixture.app().join("lib.rs"), "fn edited() {}\n");
    assert_eq!(fixture.run(&fixture.user(), &["build"]).0.expect("call"), 0);

    assert_eq!(fixture.log_count("call"), 3, "{:?}", fixture.log());
    let packs = fixture.remote_packs();
    assert_eq!(packs.len(), 1, "only the full pack applied: {packs:?}");
    assert!(packs[0].0 >= 15, "a full pack: {packs:?}");
    let confirmed = fixture.confirmed();
    assert_eq!(confirmed.len(), 1);
    assert_ne!(confirmed, first);
    assert_eq!(
        fs::read_to_string(fixture.remote_src().join("crates/app/lib.rs")).expect("synced"),
        "fn edited() {}\n"
    );
}

#[test]
fn stale_env_copies_the_derivation_once() {
    let (fixture, _fifos) = Fixture::new();

    let (result, _) = fixture.run(&fixture.user(), &["build"]);
    assert_eq!(result.expect("call"), 0);
    assert_eq!(fixture.log_count(&format!("copy {DRV_A}")), 1);
    assert_eq!(fixture.log_count("copy "), 1);
    assert_eq!(fixture.log_count("call"), 2);
    assert_eq!(
        fixture.log_count(&format!("nix develop {DRV_A} --profile ")),
        1
    );
    assert_eq!(fixture.cargo_runs(), [HASH_A]);
}

#[test]
fn the_same_repair_twice_is_an_error_and_confirms_nothing() {
    let (fixture, _fifos) = Fixture::new();
    fixture.control("copy-noop", "");

    let (result, _) = fixture.run(&fixture.user(), &["build"]);
    let error = result.expect_err("repeated repair");
    assert!(
        matches!(error, CargoError::RepeatedRepair(Repair::StaleEnv)),
        "{error:?}"
    );
    assert_eq!(fixture.log_count("copy "), 1);
    assert_eq!(fixture.log_count("call"), 2);
    assert!(fixture.cargo_runs().is_empty());
    assert!(
        fixture.confirmed().is_empty(),
        "no snapshot is confirmed before `ready`"
    );
}

#[test]
fn a_changed_dev_shell_stops_the_call_and_runs_it_again() {
    let (fixture, mut fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    fixture.in_remote_store(DRV_B);
    fixture
        .state()
        .remember(&fixture.worktree(), &system(), &drv(DRV_A))
        .expect("remember");
    fixture.control(&format!("block-{HASH_A}"), "");
    fixture.control("eval-gate", "");

    let result = thread::scope(|scope| {
        let call = scope.spawn(|| fixture.run(&fixture.user(), &["build"]));
        println!("step: wait until Cargo runs in the old dev shell");
        assert_eq!(fifos.next_event(), "blocked\n");
        println!("step: the evaluation gives a new derivation");
        fifos.answer_evaluation(DRV_B);
        call.join().expect("call thread")
    });

    assert_eq!(result.0.expect("call"), 0);
    assert_eq!(fixture.cargo_runs(), [HASH_A, HASH_B]);
    assert_eq!(fifos.next_event(), format!("done {HASH_B}\n"));
    assert_eq!(
        fixture
            .state()
            .last_known(&fixture.worktree(), &system())
            .expect("state"),
        Some(drv(DRV_B))
    );
}

#[test]
fn a_result_counts_only_after_the_evaluation() {
    let (fixture, mut fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    fixture.in_remote_store(DRV_B);
    fixture
        .state()
        .remember(&fixture.worktree(), &system(), &drv(DRV_A))
        .expect("remember");
    fixture.control("eval-gate", "");
    fixture.control("signal-exit", "");

    let result = thread::scope(|scope| {
        let call = scope.spawn(|| fixture.run(&fixture.user(), &["build"]));
        println!("step: wait until the transport of the first call exited");
        let mut exited = File::open(fixture.path("exited")).expect("open FIFO");
        io::copy(&mut exited, &mut io::sink()).expect("read to the end");
        println!("step: the evaluation gives a new derivation");
        fifos.answer_evaluation(DRV_B);
        call.join().expect("call thread")
    });

    assert_eq!(result.0.expect("call"), 0);
    assert_eq!(fixture.cargo_runs(), [HASH_A, HASH_B]);
}

/// The user stages a change, unstages it, and runs `git gc --prune=now`.
/// The tool index still names the staged blob, which is now gone.
fn lose_a_blob_of_the_tool_index(fixture: &Fixture) {
    let user = fixture.user();
    let staged = user.join("data/file0.txt");
    write(&staged, "staged, then unstaged\n");
    // A file time older than the tool index keeps the entry out of the
    // racy-git check, so `git add -A` does not hash the file again and the
    // tool index keeps naming the blob of the user store.
    File::options()
        .write(true)
        .open(&staged)
        .and_then(|file| file.set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000)))
        .expect("set the file time");
    git(&user, &["add", "data/file0.txt"]);
    println!("step: call with the staged blob");
    assert_eq!(fixture.run(&user, &["build"]).0.expect("call"), 0);
    git(&user, &["reset", "-q"]);
    git(&user, &["gc", "-q", "--prune=now"]);
    let blob = isolated_git()
        .current_dir(&user)
        .args(["hash-object", "data/file0.txt"])
        .output()
        .expect("hash-object");
    let blob = String::from_utf8(blob.stdout).expect("UTF-8");
    assert!(
        !git_status(&user, &["cat-file", "-e", blob.trim()]),
        "gc removed the blob"
    );
}

#[test]
fn a_blob_lost_to_git_gc_in_write_tree_gives_a_full_snapshot() {
    let (fixture, _fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    lose_a_blob_of_the_tool_index(&fixture);

    println!("step: an edit in the same folder makes write-tree read the blob");
    write(&fixture.user().join("data/file1.txt"), "edited\n");
    assert_eq!(fixture.run(&fixture.user(), &["build"]).0.expect("call"), 0);

    let src = fixture.remote_src();
    assert_eq!(
        fs::read_to_string(src.join("data/file1.txt")).expect("synced"),
        "edited\n"
    );
    let packs = fixture.remote_packs();
    assert_eq!(packs.len(), 2);
    assert!(
        packs.iter().all(|pack| pack.0 >= 15),
        "full packs: {packs:?}"
    );
}

#[test]
fn a_blob_lost_to_git_gc_in_pack_objects_gives_a_full_snapshot() {
    let (fixture, _fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    lose_a_blob_of_the_tool_index(&fixture);

    println!("step: the host lost its repository, so the full pack reads the blob");
    fs::remove_dir_all(fixture.path("home/.cache/cargo-offload/repos/v1")).expect("wipe");
    assert_eq!(fixture.run(&fixture.user(), &["build"]).0.expect("call"), 0);

    assert_eq!(
        fs::read_to_string(fixture.remote_src().join("data/file0.txt")).expect("synced"),
        "staged, then unstaged\n"
    );
    let packs = fixture.remote_packs();
    assert_eq!(packs.len(), 1);
    assert!(packs[0].0 >= 15, "a full pack: {packs:?}");
}

#[test]
fn invalid_commands_are_refused_before_any_call() {
    let (fixture, _fifos) = Fixture::new();
    let not_utf8 = OsString::from_vec(vec![b'-', b'p', 0xff]);
    let error = fixture
        .command_os(&fixture.user(), &[OsString::from("build"), not_utf8])
        .expect_err("not UTF-8");
    assert!(
        matches!(
            &error,
            CargoError::Argument {
                source: QuoteError::NotUtf8,
                ..
            }
        ),
        "{error:?}"
    );

    let error = fixture
        .command(&fixture.user(), &["+nightly", "build"])
        .expect_err("toolchain");
    assert!(matches!(error, CargoError::Toolchain(_)), "{error:?}");

    let plain = fixture.path("plain");
    user_repo(&plain, false);
    let error = fixture
        .command(&plain, &["+nightly", "build"])
        .expect_err("toolchain in plain mode");
    assert!(matches!(error, CargoError::Toolchain(_)), "{error:?}");
    assert!(fixture.log().is_empty(), "no process ran");
}

/// A plain project, and a remote host without rustup on `PATH`:
/// `hostbin/` holds links to the programs on the `PATH` of the test
/// without rustup, and `rbin/` gets fakes of `uname` and `curl`. The
/// download delivers a stand-in `rustup-init`, which installs a stand-in
/// `rustup` whose toolchain is the fake `cargo` of `rbin/`.
fn plain_host(fixture: &Fixture) -> PathBuf {
    let plain = fixture.path("plain");
    user_repo(&plain, false);
    let hostbin = fixture.path("hostbin");
    fs::create_dir(&hostbin).expect("hostbin");
    let path = env::var_os("PATH").expect("PATH names the shell tools");
    for dir in env::split_paths(&path) {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.map(|entry| entry.expect("entry")) {
            let link = hostbin.join(entry.file_name());
            if entry.file_name() != "rustup" && link.symlink_metadata().is_err() {
                symlink(entry.path(), link).expect("link host program");
            }
        }
    }
    let [log, ctl, rbin, stand_ins] =
        ["log", "ctl", "rbin", "stand-ins"].map(|name| fixture.path(name));
    let [log, ctl, rbin, stand_ins] =
        [&log, &ctl, &rbin, &stand_ins].map(|path| path_str(path).to_owned());
    executable(
        &fixture.path("rbin/uname"),
        "case $1 in -s) echo Linux ;; -m) echo x86_64 ;; *) exit 64 ;; esac\n",
    );
    executable(
        &fixture.path("rbin/curl"),
        &format!(
            "printf 'curl %s\\n' \"$*\" >>'{log}'\n\
             while [ \"$#\" -gt 0 ]; do\n  \
             if [ \"$1\" = --output ]; then out=$2; fi\n  shift\ndone\n\
             cp '{stand_ins}/rustup-init' \"$out\"\n"
        ),
    );
    executable(
        &fixture.path("stand-ins/rustup-init"),
        &format!(
            "printf 'rustup-init %s\\n' \"$*\" >>'{log}'\n\
             mkdir -p \"$CARGO_HOME/bin\"\n\
             cp '{stand_ins}/rustup' \"$CARGO_HOME/bin/rustup\"\n"
        ),
    );
    executable(
        &fixture.path("stand-ins/rustup"),
        &format!(
            "printf 'rustup %s\\n' \"$*\" >>'{log}'\n\
             case $1 in\n  \
             which)\n    \
             [ -e '{ctl}'/toolchain ] || [ \"${{RUSTUP_AUTO_INSTALL-}}\" != 0 ] || exit 1\n    \
             echo '{rbin}/cargo' ;;\n  \
             toolchain) : >'{ctl}'/toolchain ;;\n  \
             *) exit 64 ;;\n\
             esac\n"
        ),
    );
    plain
}

#[test]
fn plain_mode_asks_once_then_installs_rustup_and_the_toolchain() {
    let (fixture, _fifos) = Fixture::new();
    let plain = plain_host(&fixture);
    let command = fixture.command(&plain, &["build"]).expect("command");

    println!("step: the host has no rustup; the user answers y");
    let mut question = Vec::new();
    let mut prompt = RustupPrompt::new(Terminal::Interactive, &b"y\n"[..], &mut question);
    let (result, output) = fixture.run_asked(&command, &Publisher::disabled(), &mut prompt);
    assert_eq!(result.expect("call"), 0);
    assert_eq!(output, "ran build\n");
    let question = String::from_utf8(question).expect("UTF-8 question");
    assert!(question.contains("test-host has no rustup"), "{question}");
    assert!(question.ends_with("[y/N] "), "{question}");
    assert_eq!(fixture.log_count("call"), 2, "{:?}", fixture.log());
    assert_eq!(fixture.log_count("curl "), 1);
    assert_eq!(
        fixture.log_count("rustup-init -y --no-modify-path --default-toolchain none"),
        1
    );
    assert_eq!(
        fixture.log_count("rustup toolchain install --no-self-update stable"),
        1
    );
    assert!(
        fixture
            .path("home/.cache/cargo-offload/rustup/cargo/bin/rustup")
            .is_file()
    );

    println!("step: the next call finds rustup and the toolchain, and asks nothing");
    let (result, output) = fixture.run(&plain, &["build"]);
    assert_eq!(result.expect("second call"), 0);
    assert_eq!(output, "ran build\n");
    assert_eq!(fixture.log_count("call"), 3);
    assert_eq!(fixture.log_count("curl "), 1);
    assert_eq!(fixture.log_count("rustup toolchain install"), 1);
}

#[test]
fn plain_mode_without_a_yes_installs_nothing() {
    let (fixture, _fifos) = Fixture::new();
    let plain = plain_host(&fixture);

    println!("step: no terminal");
    let (result, output) = fixture.run(&plain, &["build"]);
    let error = result.expect_err("no terminal");
    assert!(
        matches!(&error, CargoError::Plain(PlainError::NoTerminal(host)) if host == "test-host"),
        "{error:?}"
    );
    assert_eq!(error.exit_code(), 1);
    assert_eq!(output, "");

    println!("step: the user answers with the default");
    let command = fixture.command(&plain, &["build"]).expect("command");
    let mut prompt = RustupPrompt::new(Terminal::Interactive, &b"\n"[..], io::sink());
    let (result, _) = fixture.run_asked(&command, &Publisher::disabled(), &mut prompt);
    let error = result.expect_err("declined");
    assert!(
        matches!(error, CargoError::Plain(PlainError::Declined(_))),
        "{error:?}"
    );

    assert_eq!(fixture.log_count("call"), 2, "{:?}", fixture.log());
    assert_eq!(fixture.log_count("curl "), 0);
    assert_eq!(fixture.log_count("cargo "), 0);
    assert!(!fixture.path("home/.cache/cargo-offload/rustup").exists());
}

const TEST_UNIT: &str = "debug/build/app/aaaaaaaaaaaaaaaa";
const LIB_UNIT: &str = "debug/build/app/bbbbbbbbbbbbbbbb";

fn fingerprint(target: &Path, unit: &str) -> PathBuf {
    target.join(unit).join("fingerprint/dep-lib-app")
}

fn output_of(target: &Path, unit: &str) -> String {
    fs::read_to_string(target.join(unit).join("out/libapp.rlib")).expect("output")
}

fn mtime(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .expect("file time")
}

fn set_mtime(path: &Path, time: SystemTime) {
    File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(time))
        .expect("set the file time");
}

#[test]
fn a_lightweight_test_tracks_units_for_a_later_full_sync() {
    let (fixture, _fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    fixture.control("units", &format!("{TEST_UNIT} test-v1"));
    let dashboard = fixture.path("lightweight-dashboard");
    let process = CallProcess {
        pid: 10,
        start: ProcessStart::new(90),
    };
    let publisher = Publisher::in_dir(
        &dashboard,
        process,
        CallInfo {
            project: path_str(&fixture.user()).to_owned(),
            host: "test-host".to_owned(),
            command: vec!["test".to_owned()],
        },
    );
    let command = fixture
        .command(&fixture.user(), &["test"])
        .expect("command");

    println!("step: a default test builds remotely without a local target sync");
    let before = SystemTime::now();
    let (result, output) = fixture.run_published(&command, &publisher);
    let after = SystemTime::now();
    let code = result.expect("lightweight call");
    assert_eq!((code, output.as_str()), (0, "ran test\n"));
    publisher.finish(code);

    assert!(
        fixture.remote_src().join("target").join(TEST_UNIT).is_dir(),
        "Cargo built the test unit remotely"
    );
    assert!(!fixture.local_target().exists(), "no local target");
    assert_eq!(fixture.log_count("local-rsync"), 0, "no probe or copy");
    assert_eq!(fixture.log_count("sha256sum"), 0, "no file manifest");
    for record in ["target-sync", "target-folder", "target-index"] {
        assert!(
            !fixture.path("state").join(record).exists(),
            "no local {record} write"
        );
    }
    let text = fs::read_to_string(dashboard.join(process.file_name())).expect("state file");
    let call = CallState::parse(&text).expect("parse");
    assert_eq!(call.phase, Phase::Build, "no target-sync phase");

    let markers = fixture.marker_names();
    assert_eq!(markers.len(), 1, "the lightweight call leaves its marker");
    let lightweight_name = markers[0].clone();
    let lightweight_nanos = lightweight_name.parse::<u64>().expect("call time");
    let lightweight_call = UNIX_EPOCH + Duration::from_nanos(lightweight_nanos);
    assert!(
        before <= lightweight_call && lightweight_call <= after,
        "the marker has the lightweight call's local time"
    );

    println!("step: a warm build downloads the unit with its original call time");
    fixture.control("units", "");
    let warm_before = SystemTime::now();
    assert_eq!(fixture.run(&fixture.user(), &["build"]).0.expect("call"), 0);
    let warm_after = SystemTime::now();
    let synced = mtime(&fingerprint(&fixture.local_target(), TEST_UNIT));
    assert_eq!(output_of(&fixture.local_target(), TEST_UNIT), "test-v1\n");
    assert_eq!(synced, lightweight_call);
    assert!(before <= synced && synced <= after);
    assert!(fixture.log_count("local-rsync") >= 2, "probe and copy");
    assert!(fixture.log_count("sha256sum") > 0, "the warm call hashes");

    let markers = fixture.marker_names();
    assert_eq!(markers.len(), 2, "the lightweight and warm markers remain");
    assert!(markers.contains(&lightweight_name));
    let warm_name = markers
        .iter()
        .find(|name| name.as_str() != lightweight_name.as_str())
        .expect("warm marker");
    let warm_nanos = warm_name.parse::<u64>().expect("warm call time");
    let warm_call = UNIX_EPOCH + Duration::from_nanos(warm_nanos);
    assert!(warm_before <= warm_call && warm_call <= warm_after);
    assert_ne!(synced, warm_call, "not the warm call's time");
}

#[test]
fn a_lightweight_metadata_failure_stays_actionable() {
    let (fixture, _fifos) = Fixture::building_the_library();
    fixture.control("metadata-fail", "");

    let (result, _) = fixture.run(&fixture.user(), &["test"]);

    let error = result.expect_err("metadata failure");
    assert!(
        matches!(
            &error,
            CargoError::TargetSync(TargetSyncError::Metadata(text))
                if text == "error: could not find `Cargo.toml`\n"
        ),
        "{error:?}"
    );
    assert_eq!(error.exit_code(), TargetSyncError::EXIT_CODE);
    assert_eq!(fixture.log_count("local-rsync"), 0);
    assert!(!fixture.local_target().exists());
}

/// The timestamp rule of D-039 end to end. The check that stands in for
/// Cargo: a unit is fresh when its fingerprint is newer than its source.
#[test]
fn a_unit_outside_the_command_keeps_its_local_state() {
    let (fixture, _fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    let source = fixture.app().join("lib.rs");
    let target = fixture.local_target();

    println!("step: `test` builds the test unit and the library");
    fixture.control("units", &format!("{TEST_UNIT} test-v1\n{LIB_UNIT} lib-v1"));
    let before = SystemTime::now();
    assert_eq!(
        fixture
            .run(&fixture.app(), &["test", "--sync-target"])
            .0
            .expect("call"),
        0
    );
    let after = SystemTime::now();
    let t1 = mtime(&fingerprint(&target, TEST_UNIT));
    assert!(
        before <= t1 && t1 <= after,
        "a unit written in this call gets T"
    );
    assert_eq!(mtime(&fingerprint(&target, LIB_UNIT)), t1);
    assert_eq!(output_of(&target, LIB_UNIT), "lib-v1\n");

    println!("step: an edit after the call, and a local rebuild of the test unit");
    write(&source, "fn edited() {}\n");
    set_mtime(&source, t1 + Duration::from_nanos(1));
    write(
        &target.join(TEST_UNIT).join("out/libapp.rlib"),
        "local build\n",
    );

    println!("step: `build` writes only the library");
    fixture.control("units", &format!("{LIB_UNIT} lib-v2"));
    assert_eq!(fixture.run(&fixture.app(), &["build"]).0.expect("call"), 0);
    let edit = mtime(&source);
    assert_eq!(mtime(&fingerprint(&target, TEST_UNIT)), t1);
    assert!(
        mtime(&fingerprint(&target, TEST_UNIT)) < edit,
        "the test unit is dirty locally, so a local `cargo test` builds it again"
    );
    assert_eq!(output_of(&target, TEST_UNIT), "local build\n");
    assert!(
        mtime(&fingerprint(&target, LIB_UNIT)) > edit,
        "the library is fresh locally"
    );
    assert_eq!(output_of(&target, LIB_UNIT), "lib-v2\n");

    println!("step: `cargo clean`, then a call that builds nothing");
    fs::remove_dir_all(&target).expect("clean");
    set_mtime(&source, UNIX_EPOCH + Duration::from_secs(631_152_000));
    fixture.control("units", "");
    assert_eq!(fixture.run(&fixture.app(), &["build"]).0.expect("call"), 0);
    let remote_target = fixture.remote_src().join("target");
    for unit in [TEST_UNIT, LIB_UNIT] {
        let local = mtime(&fingerprint(&target, unit));
        assert_eq!(local, mtime(&fingerprint(&remote_target, unit)), "{unit}");
        assert!(local > mtime(&source), "{unit} is fresh locally");
    }
}

/// An earlier call left `target` of the remote work tree as a link into
/// the managed targets of mbx, which the collection of mbx may have
/// removed. The call removes the link before Cargo starts, so Cargo builds
/// into a plain folder of the tool workspace, and the content behind the
/// link stays (D-045).
#[test]
fn a_managed_target_link_of_the_remote_work_tree_becomes_a_plain_folder() {
    for dangling in [false, true] {
        println!("step: dangling link {dangling}");
        let (fixture, _fifos) = Fixture::building_the_library();
        let managed = fixture.path("home/.cache/mbx/targets/v1/view");
        if !dangling {
            write(&managed.join("debug/kept"), "mbx\n");
        }
        let link = fixture.remote_src().join("target");
        fs::create_dir_all(fixture.remote_src()).expect("remote work tree");
        symlink(&managed, &link).expect("link");

        assert_eq!(fixture.run(&fixture.app(), &["build"]).0.expect("call"), 0);

        let metadata = fs::symlink_metadata(&link).expect("target folder");
        assert!(metadata.is_dir(), "a plain folder, not a link");
        assert_eq!(output_of(&link, LIB_UNIT), "lib-v1\n");
        assert_eq!(output_of(&fixture.local_target(), LIB_UNIT), "lib-v1\n");
        if dangling {
            assert!(!managed.exists(), "nothing follows the link");
        } else {
            assert_eq!(
                fs::read_to_string(managed.join("debug/kept")).expect("managed content"),
                "mbx\n"
            );
            assert!(!managed.join(LIB_UNIT).exists(), "Cargo wrote beside it");
        }
    }
}

#[test]
fn another_remote_system_keeps_the_target_remote() {
    let (fixture, _fifos) = Fixture::building_the_library();
    let darwin = NixSystem::parse("aarch64-darwin").expect("system");
    let command = fixture
        .command_on(&fixture.user(), &[OsString::from("build")], darwin)
        .expect("command");

    let (result, output) = fixture.run_command(&command);

    assert_eq!(result.expect("call"), 0);
    assert_eq!(output, "ran build\n");
    assert!(
        fixture.remote_src().join("target").join(LIB_UNIT).is_dir(),
        "Cargo built remotely"
    );
    assert!(!fixture.local_target().exists(), "the target stays remote");
}

#[test]
fn a_failed_sync_has_its_own_exit_code_and_a_lost_connection_skips_the_sync() {
    let (fixture, _fifos) = Fixture::building_the_library();

    println!("step: Cargo fails, then the copy fails");
    fixture.control("exit", "101");
    fixture.control("transfer-fail", "");
    let (result, output) = fixture.run(&fixture.user(), &["build"]);
    let error = result.expect_err("the sync fails");
    assert!(
        matches!(error, CargoError::TargetSync(TargetSyncError::Rsync(_))),
        "{error:?}"
    );
    assert_eq!(error.exit_code(), TargetSyncError::EXIT_CODE);
    assert_eq!(output, "ran build\n", "the report stays out of the output");

    println!("step: the connection breaks");
    fs::remove_file(fixture.path("ctl/transfer-fail")).expect("remove control");
    fixture.control("exit", "255");
    let (result, _) = fixture.run(&fixture.user(), &["build"]);
    assert!(matches!(result, Err(CargoError::Connection)), "{result:?}");
    assert!(
        !fixture.local_target().join(LIB_UNIT).exists(),
        "no sync after a lost connection"
    );
}

/// A call whose connection breaks after Cargo leaves its marker; the next
/// call syncs the unit of that call with its T. Markers go only after a
/// finished sync.
#[test]
fn a_unit_of_an_interrupted_call_gets_the_time_of_that_call() {
    let (fixture, _fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    let target = fixture.local_target();

    println!("step: a synced call builds the library");
    fixture.control("units", &format!("{LIB_UNIT} lib-v1"));
    assert_eq!(fixture.run(&fixture.user(), &["build"]).0.expect("call"), 0);
    let first = fixture.marker_names();
    assert_eq!(first.len(), 1);

    println!("step: the connection breaks after Cargo rebuilt the library");
    fixture.control("units", &format!("{LIB_UNIT} lib-v2"));
    fixture.control("exit", "255");
    let (result, _) = fixture.run(&fixture.user(), &["build"]);
    assert!(matches!(result, Err(CargoError::Connection)), "{result:?}");
    assert_eq!(output_of(&target, LIB_UNIT), "lib-v1\n");
    let interrupted = fixture.marker_names();
    assert_eq!(
        interrupted.len(),
        1,
        "the finished sync of the first call pruned it"
    );
    assert_ne!(interrupted, first);

    println!("step: a call that builds nothing");
    fixture.control("units", "");
    fixture.control("exit", "0");
    assert_eq!(fixture.run(&fixture.user(), &["build"]).0.expect("call"), 0);
    assert_eq!(output_of(&target, LIB_UNIT), "lib-v2\n");
    let call = interrupted[0].parse::<u64>().expect("a call time");
    assert_eq!(
        mtime(&fingerprint(&target, LIB_UNIT)),
        UNIX_EPOCH + Duration::from_nanos(call),
        "the unit has the T of the interrupted call"
    );
    let markers = fixture.marker_names();
    assert_eq!(markers.len(), 2, "the interrupted call keeps its marker");
    assert_eq!(markers[0], interrupted[0]);

    println!("step: the next call prunes the markers of the finished sync");
    assert_eq!(fixture.run(&fixture.user(), &["build"]).0.expect("call"), 0);
    let after = fixture.marker_names();
    assert_eq!(after.len(), 1);
    assert!(!markers.contains(&after[0]));
}

/// The files of the snapshot that the host confirmed for the worktree, read
/// from the remote repository.
fn confirmed_files(fixture: &Fixture) -> String {
    let confirmed = fixture.confirmed();
    let commit = confirmed.last().expect("a confirmed snapshot");
    let repos = fixture.path("home/.cache/cargo-offload/repos/v1");
    let repo = fs::read_dir(repos)
        .expect("repositories")
        .next()
        .expect("one repository")
        .expect("entry")
        .path()
        .join("repo.git");
    let output = isolated_git()
        .arg("--git-dir")
        .arg(repo)
        .args(["ls-tree", "-r", "--name-only", commit.as_str()])
        .output()
        .expect("run git");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).expect("UTF-8 names")
}

/// A Cargo workspace in a subfolder: Cargo names `crates/app/target`, which
/// syncs into the same folder of the worktree (D-040). The snapshot of the
/// next call leaves it out, although `/target` in `.gitignore` does not
/// cover it and Cargo wrote no `CACHEDIR.TAG`.
#[test]
fn the_target_folder_of_a_subfolder_workspace_syncs_and_stays_out_of_the_snapshot() {
    let (fixture, _fifos) = Fixture::new();
    fixture.in_remote_store(DRV_A);
    fixture.control("target-dir", "target");
    fixture.control("units", &format!("{LIB_UNIT} lib-v1"));

    assert_eq!(fixture.run(&fixture.app(), &["build"]).0.expect("call"), 0);
    let local = fixture.app().join("target");
    assert_eq!(output_of(&local, LIB_UNIT), "lib-v1\n");
    assert!(!fixture.local_target().exists());

    println!("step: the next call leaves the synced folder out of its snapshot");
    write(&fixture.app().join("lib.rs"), "fn edited() {}\n");
    assert_eq!(fixture.run(&fixture.app(), &["build"]).0.expect("call"), 0);
    let files = confirmed_files(&fixture);
    assert!(files.contains("crates/app/lib.rs\n"), "{files}");
    assert!(!files.contains("crates/app/target"), "{files}");
}

/// `cargo metadata` names the target folder (D-040): a `CARGO_TARGET_DIR`
/// in the worktree syncs, one outside it stays on the host and the command
/// keeps the exit code of Cargo, and a failed `cargo metadata` fails the
/// sync with its error.
#[test]
fn the_target_folder_comes_from_cargo_metadata() {
    let (fixture, _fifos) = Fixture::building_the_library();

    println!("step: CARGO_TARGET_DIR in the worktree");
    fixture.control("target-dir", "build/out");
    assert_eq!(fixture.run(&fixture.user(), &["build"]).0.expect("call"), 0);
    assert_eq!(
        output_of(&fixture.user().join("build/out"), LIB_UNIT),
        "lib-v1\n"
    );

    println!("step: CARGO_TARGET_DIR outside the worktree");
    let outside = fixture.path("elsewhere");
    fixture.control("target-dir", path_str(&outside));
    fixture.control("exit", "101");
    let (result, output) = fixture.run(&fixture.user(), &["build"]);
    assert_eq!(result.expect("call"), 101);
    assert_eq!(output, "ran build\n");
    assert!(outside.join(LIB_UNIT).is_dir(), "Cargo built there");
    assert!(!fixture.local_target().exists(), "nothing synced");

    println!("step: Cargo and `cargo metadata` fail with the same error");
    fixture.control("metadata-fail", "");
    fixture.control("cargo-fail", "error: could not find `Cargo.toml`");
    let (result, _) = fixture.run(&fixture.user(), &["build"]);
    let error = result.expect_err("the sync fails");
    assert!(
        matches!(
            &error,
            CargoError::TargetSync(TargetSyncError::RepeatedMetadata)
        ),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "the target did not sync: `cargo metadata` failed on the remote host with the same error \
         as Cargo"
    );
    assert_eq!(error.exit_code(), TargetSyncError::EXIT_CODE);

    fixture.control("cargo-fail", "error: another Cargo failure");
    for (step, cargo_code) in [
        (
            "different metadata output stays visible after a Cargo failure",
            "101",
        ),
        ("metadata output stays visible when Cargo succeeds", "0"),
    ] {
        println!("step: {step}");
        fixture.control("exit", cargo_code);
        let (result, _) = fixture.run(&fixture.user(), &["build"]);
        let error = result.expect_err("the sync fails");
        assert!(
            matches!(
                &error,
                CargoError::TargetSync(TargetSyncError::Metadata(text))
                    if text == "error: could not find `Cargo.toml`\n"
            ),
            "{error:?}"
        );
        assert_eq!(error.exit_code(), TargetSyncError::EXIT_CODE);
    }
}

/// The client applies `--target-dir` itself, and `cargo metadata` gets the
/// arguments that move the target folder or the workspace (D-040).
#[test]
fn the_target_folder_follows_the_arguments_of_the_command() {
    let (fixture, _fifos) = Fixture::building_the_library();

    println!("step: --target-dir from a subfolder, without `cargo metadata`");
    // The fake build writes where the control file says, as Cargo does
    // with `--target-dir`; a call of `cargo metadata` would fail.
    fixture.control("target-dir", "../out");
    fixture.control("metadata-fail", "");
    let (result, _) = fixture.run(&fixture.app(), &["build", "--target-dir", "../out"]);
    assert_eq!(result.expect("call"), 0);
    let local = fixture.user().join("crates/out");
    assert_eq!(output_of(&local, LIB_UNIT), "lib-v1\n");
    assert_eq!(fixture.log_count("metadata"), 0);

    println!("step: the arguments of `cargo metadata`");
    fs::remove_file(fixture.path("ctl/target-dir")).expect("remove control");
    fs::remove_file(fixture.path("ctl/metadata-fail")).expect("remove control");
    let args = [
        "build",
        "--config",
        "a=1",
        "-Zx",
        "--manifest-path=Cargo.toml",
        "--",
        "--config=b",
    ];
    assert_eq!(fixture.run(&fixture.user(), &args).0.expect("call"), 0);
    let metadata: Vec<String> = fixture
        .log()
        .into_iter()
        .filter(|line| line.starts_with("metadata"))
        .collect();
    assert_eq!(
        metadata,
        ["metadata --no-deps --format-version 1 --config a=1 -Zx --manifest-path=Cargo.toml"]
    );
}

/// The dashboard state of a call through the real runner: the last phase
/// with the bytes that rsync copied, the output of Cargo, and the end.
#[test]
fn a_call_publishes_its_state_and_finishes_its_file() {
    let (fixture, _fifos) = Fixture::building_the_library();
    let dashboard = fixture.path("dashboard");
    let process = CallProcess {
        pid: 9,
        start: ProcessStart::new(90),
    };
    let info = CallInfo {
        project: path_str(&fixture.user()).to_owned(),
        host: "test-host".to_owned(),
        command: vec!["build".to_owned()],
    };
    let publisher = Publisher::in_dir(&dashboard, process, info);
    let command = fixture
        .command(&fixture.user(), &["build"])
        .expect("command");

    let (result, output) = fixture.run_published(&command, &publisher);
    let code = result.expect("call");
    assert_eq!((code, output.as_str()), (0, "ran build\n"));
    publisher.finish(code);

    let text = fs::read_to_string(dashboard.join(process.file_name())).expect("state file");
    let call = CallState::parse(&text).expect("parse");
    assert_eq!(call.finished.map(|finished| finished.exit_code), Some(0));
    let Phase::TargetSync(transfer) = call.phase else {
        panic!("the target sync is the last phase: {:?}", call.phase);
    };
    assert!(transfer.done > 0, "rsync reported its bytes: {transfer:?}");
    assert!(
        call.output.iter().any(|line| line == "ran build"),
        "{:?}",
        call.output
    );
}
