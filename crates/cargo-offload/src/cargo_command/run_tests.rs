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
    io::{BufRead, BufReader, Write},
    os::unix::{ffi::OsStringExt, fs::PermissionsExt, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, UNIX_EPOCH},
};

use offload_core::{BOOTSTRAP_COMMAND, CommitId, QuoteError, Repair};
use tempfile::TempDir;

use super::*;
use crate::nix::NixError;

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
        // Logs the derivation hash of its dev shell, its folder, and its
        // arguments. With `block-<hash>`, it blocks until a signal ends it.
        executable(
            &rbin.join("cargo"),
            &format!(
                r#"h=${{FAKE_PROFILE%/profile}}
h=${{h##*/}}
printf 'cargo %s %s %s\n' "$h" "$(pwd -P)" "$*" >>'{log}'
if [ -e '{ctl}'/block-"$h" ]; then
  printf 'blocked\n' >'{events}'
  read -r _ <'{never}'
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
        // Refuses user namespaces, so the tests do not depend on the test
        // host; the direct method then gives Cargo the local CARGO_HOME.
        executable(&rbin.join("unshare"), "exit 1\n");
        executable(
            &self.path("lnix"),
            &format!(
                r#"printf 'local-nix %s\n' "$*" >>'{log}'
[ "$1" = path-info ] || exit 64
if [ -e '{ctl}'/eval-gate ]; then
  read -r drv <'{gate}'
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
        let repository = Repository::discover_with(dir, isolated_git).expect("discover");
        CargoCommand::new(
            repository,
            dir,
            &self.cargo_home(),
            &host(),
            CLIENT,
            args,
            TerminalStyle::Plain,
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
        let nix = NixCli::with_program(self.path("lnix").into_os_string());
        let mut output = Vec::new();
        let result = command.run(
            self,
            &nix,
            &self.state(),
            &PathMethods::new(&self.path("state")),
            &system(),
            &mut output,
        );
        (result, String::from_utf8(output).expect("UTF-8 output"))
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
        let repos = self.path("home/.cache/cargo-offload/repos");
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
    /// `PATH`, and git without the configuration of the host.
    ///
    /// With the control file `signal-exit`, which this call removes, the
    /// transport first opens the FIFO `exited` for writing and keeps it
    /// open until it exits; the reader then sees the end of file.
    fn script_command(&self) -> Command {
        let mut path = self.path("rbin").into_os_string();
        path.push(":");
        path.push(env::var_os("PATH").expect("PATH names the shell tools"));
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
        "direct userns\n"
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
    fs::remove_dir_all(fixture.path("home/.cache/cargo-offload/repos")).expect("wipe");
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
    fs::remove_dir_all(fixture.path("home/.cache/cargo-offload/repos")).expect("wipe");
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

    for run in ["run", "r"] {
        let error = fixture
            .command(&fixture.user(), &[run, "--release"])
            .expect_err("run");
        assert!(matches!(error, CargoError::RunNotYet), "{run}: {error:?}");
    }

    let plain = fixture.path("plain");
    user_repo(&plain, false);
    let error = fixture.command(&plain, &["build"]).expect_err("plain");
    assert!(matches!(error, CargoError::PlainMode), "{error:?}");
    assert!(fixture.log().is_empty(), "no process ran");
}
