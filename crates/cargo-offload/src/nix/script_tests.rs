//! The Nix mode steps of the remote script against a local `sh`, with fake
//! `nix`, `nix-store`, and `flock` scripts first on `PATH`. Each call
//! starts in its own process group, as sshd starts a session without a TTY.
//!
//! The fakes report events on a FIFO that the test holds open for reading
//! and writing, so a write never blocks and the test waits for each event
//! without a sleep. The fake build waits on a second FIFO, the gate, for
//! its answer: `go` builds the profile, `fail` fails with exit code 3.

use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

use offload_core::{
    BOOTSTRAP_COMMAND, ClientId, NixSteps, RemoteScript, Repair, ScriptBuilder, ScriptCommand,
    ScriptStep, ShellWord, StoreDerivation, WorktreeKey,
};
use tempfile::TempDir;

use crate::{
    dashboard::Publisher,
    runner::ProcessGroup,
    runner::{CallOutput, CallStop, LocalStreams, RunError, RunOutcome, run},
};

const DRV: &str = "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell.drv";
const HASH: &str = "0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc";
const BUILD_LINE: &str = "cargo-offload: building the dev shell on the remote host while the \
                          sources upload (first use of this dev shell there)";

fn word(value: &str) -> ShellWord {
    ShellWord::quote(value).expect("test values have no NUL byte")
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("temp paths are UTF-8")
}

/// git without the system and global configuration of the host, with a
/// fixed identity for the commit of the fixture.
fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .stdin(Stdio::null())
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?} failed");
    output.stdout
}

/// The state of the remote host in a temporary folder: `bin/` with the
/// fakes, the remote root `root/`, the invocation log, the standard error
/// of the calls, and the FIFOs.
struct Remote {
    dir: TempDir,
}

/// The test ends of the FIFOs, held open for reading and writing.
struct Fifos {
    events: BufReader<File>,
    gate: File,
}

impl Fifos {
    /// The next event other than `arrive` at the dev shell lock.
    fn next_event(&mut self) -> String {
        loop {
            let mut line = String::new();
            self.events.read_line(&mut line).expect("event");
            if line != "arrive\n" {
                return line;
            }
        }
    }
}

impl Remote {
    /// `drv_valid` decides the answer of the fake `nix-store`.
    fn new(drv_valid: bool) -> (Self, Fifos) {
        let dir = TempDir::new().expect("temp dir");
        let path = |name| dir.path().join(name);
        fs::create_dir(path("bin")).expect("bin");
        for fifo in [path("events"), path("gate")] {
            let status = Command::new("mkfifo").arg(&fifo).status().expect("mkfifo");
            assert!(status.success());
        }
        let log = path("log");
        let (log, events, gate) = (path_str(&log), path("events"), path("gate"));
        let (events_str, gate_str) = (path_str(&events), path_str(&gate));
        let bin = path("bin");
        fake(
            &bin,
            "nix-store",
            &format!(
                "printf 'nix-store %s\\n' \"$*\" >>'{log}'\nexit {}\n",
                if drv_valid { 0 } else { 1 }
            ),
        );
        // `nix develop <drv> --profile <profile> -c true` builds after the
        // answer of the gate, and writes one line of build log on standard
        // error; `nix develop <profile> -c <command>` checks that the
        // profile path resolves from the work folder and runs the command.
        fake(
            &bin,
            "nix",
            &format!(
                r#"printf 'nix %s\n' "$*" >>'{log}'
[ "$1" = develop ] || exit 64
if [ "$3" = --profile ]; then
  printf 'develop\n' >'{events_str}'
  read -r answer <'{gate_str}' || exit 1
  printf 'built\n' >'{events_str}'
  echo 'fake nix: build done' >&2
  [ "$answer" = go ] || exit 3
  mkdir -- "$4"
  exit 0
fi
[ "$3" = -c ] || exit 64
[ -e "$2" ] || {{ echo "fake nix: no profile at $2 from $PWD" >&2; exit 65; }}
shift 3
exec "$@"
"#
            ),
        );
        // Reports a call that reached the dev shell lock, then takes it
        // with the real `flock` from the rest of `PATH`. With the control
        // file `gc-envs`, which it removes, it first deletes the profile
        // folder with its lock file, as `cargo offload gc` does between the
        // open of the lock file and the lock.
        let (gc_envs, env_dir) = (path("gc-envs"), path(Self::ROOT).join("envs/v1").join(HASH));
        let (gc_envs, env_dir) = (path_str(&gc_envs), path_str(&env_dir));
        fake(
            &bin,
            "flock",
            &format!(
                "if [ \"$1\" = 8 ]; then printf 'arrive\\n' >'{events_str}'; fi\n\
                 if [ \"$1\" = 8 ] && [ -e '{gc_envs}' ]; then rm -f -- '{gc_envs}'; \
                 rm -rf -- '{env_dir}'; fi\n\
                 PATH=${{PATH#*:}} exec flock \"$@\"\n"
            ),
        );
        let open = |fifo: &Path| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(fifo)
                .expect("open FIFO")
        };
        let fifos = Fifos {
            events: BufReader::new(open(&events)),
            gate: open(&gate),
        };
        (Self { dir }, fifos)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The remote root as the script names it: relative to `$HOME`, which
    /// the transport sets to the temporary folder.
    const ROOT: &str = "root";

    fn root(&self) -> PathBuf {
        self.path(Self::ROOT)
    }

    /// The script of one call from the worktree at `local_path`: the Nix
    /// steps around a command that reports the event `command` and prints
    /// `ran`. All remote paths are home paths, as in production.
    fn script(&self, local_path: &str) -> RemoteScript {
        self.builder(local_path, |builder| builder).build()
    }

    /// The builder of [`script`](Self::script); `before_realise` adds the
    /// steps that run before the realisation step.
    fn builder(
        &self,
        local_path: &str,
        before_realise: impl FnOnce(ScriptBuilder) -> ScriptBuilder,
    ) -> ScriptBuilder {
        let worktree =
            WorktreeKey::new(ClientId::from_bytes([7; 16]), Path::new(local_path)).expect("key");
        let workspace = format!("{}/ws/{}", Self::ROOT, worktree.as_str());
        fs::create_dir_all(self.path(&workspace).join("src")).expect("work folder");
        let drv = StoreDerivation::parse(DRV).expect("valid");
        let nix = NixSteps::new(Self::ROOT, &worktree, &drv).expect("relative root");
        let command = ScriptCommand::new(word("sh"))
            .arg(word("-c"))
            .arg(word(&format!(
                "printf 'command\\n' >'{}'; echo ran",
                path_str(&self.path("events"))
            )));
        let home_path = |path: &str| ShellWord::home_path(path).expect("relative path");
        let builder = RemoteScript::builder(
            home_path(&workspace),
            home_path(&format!("{workspace}/src")),
            command,
        )
        .guard(nix.guard());
        before_realise(builder)
            .after_pack(nix.realise())
            .command_prefix(nix.command_prefix())
    }

    /// The builder of a call with a real pack: the pack of a small
    /// repository, which `git index-pack` reads into the bare repository
    /// `remote.git`. A step after the pack read reports the event `packed`.
    fn pack_builder(&self) -> (ScriptBuilder, Vec<u8>) {
        let user = self.path("user");
        fs::create_dir(&user).expect("user repository");
        for index in 0..3 {
            fs::write(
                user.join(format!("file{index}.txt")),
                format!("line of file {index}\n").repeat(200),
            )
            .expect("write file");
        }
        git(&user, &["init", "-q"]);
        git(&user, &["add", "-A"]);
        git(&user, &["commit", "-q", "-m", "initial"]);
        let pack = git(&user, &["pack-objects", "--stdout", "--all", "-q"]);
        let remote_git = self.path("remote.git");
        git(
            self.dir.path(),
            &["init", "-q", "--bare", path_str(&remote_git)],
        );

        let reader = ScriptCommand::new(word("git"))
            .arg(word(&format!("--git-dir={}", path_str(&remote_git))))
            .arg(word("index-pack"))
            .arg(word("--stdin"));
        let packed = ScriptCommand::new(word("sh"))
            .arg(word("-c"))
            .arg(word(&format!(
                "printf 'packed\\n' >'{}'",
                path_str(&self.path("events"))
            )));
        let builder = self.builder("/w/main", |builder| {
            builder
                .pack_reader(reader)
                .after_pack(ScriptStep::command(packed))
        });
        (builder, pack)
    }

    /// `sh` with the bootstrap, `$HOME` in the temporary folder, and the
    /// fakes first on `PATH`. An outer `sh` appends the standard error of
    /// the call to the file `stderr`, as the login shell starts the
    /// bootstrap in production. It starts in `bin/`, so no path can depend
    /// on the start folder.
    fn transport(&self) -> Command {
        let mut path = self.path("bin").into_os_string();
        path.push(":");
        path.push(env::var_os("PATH").expect("PATH names the shell tools"));
        let stderr = word(path_str(&self.path("stderr")));
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!("exec 2>>{stderr}; {BOOTSTRAP_COMMAND}"))
            .env("PATH", path)
            .env("HOME", self.dir.path())
            .current_dir(self.path("bin"))
            .process_group(0);
        command
    }

    fn run(&self, script: &RemoteScript) -> (RunOutcome, Vec<u8>) {
        let (outcome, output) = self.try_run(script, None);
        (outcome.expect("run"), output)
    }

    fn try_run(
        &self,
        script: &RemoteScript,
        pack: Option<&[u8]>,
    ) -> (Result<RunOutcome, RunError>, Vec<u8>) {
        let mut output = Vec::new();
        let outcome = run(
            self.transport(),
            script,
            pack,
            &mut CallOutput {
                output: &mut output,
                publisher: &Publisher::disabled(),
                streams: LocalStreams::TERMINALS,
            },
            &CallStop::default(),
        );
        (outcome, output)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    /// The standard error of all calls so far.
    fn stderr(&self) -> String {
        fs::read_to_string(self.path("stderr")).unwrap_or_default()
    }

    fn profile(&self) -> PathBuf {
        self.root().join("envs/v1").join(HASH).join("profile")
    }
}

fn fake(bin: &Path, name: &str, body: &str) {
    let path = bin.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}")).expect("write fake");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn finished_code(outcome: RunOutcome) -> Option<i32> {
    match outcome {
        RunOutcome::Finished {
            exit,
            paths: None,
            report: None,
        } => exit.code(),
        other => panic!("unexpected outcome {other:?}"),
    }
}

/// Checks the standard error of one call that built the dev shell: the
/// start line, the build log of the fake `nix`, then the end line
/// `<end><seconds>s`, which follows the end of the build.
fn assert_build_lines(stderr: &str, end: &str) {
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(lines.len(), 3, "{stderr}");
    assert_eq!(lines[..2], [BUILD_LINE, "fake nix: build done"]);
    let seconds = lines[2]
        .strip_prefix(end)
        .and_then(|rest| rest.strip_suffix('s'));
    assert!(
        seconds.is_some_and(|seconds| seconds.parse::<u64>().is_ok()),
        "{stderr}"
    );
}

#[test]
fn missing_derivation_answers_stale_env() {
    let (remote, mut fifos) = Remote::new(false);
    // An open gate makes a wrong realisation fail the test at once.
    fifos.gate.write_all(b"go\n").expect("gate");
    let (outcome, output) = remote.run(&remote.script("/w/main"));

    assert!(
        matches!(outcome, RunOutcome::Repair(Repair::StaleEnv)),
        "{outcome:?}"
    );
    assert!(output.is_empty());
    assert_eq!(remote.log(), format!("nix-store --check-validity {DRV}\n"));
}

#[test]
fn existing_profile_is_entered_and_linked_from_the_workspace() {
    let (remote, _fifos) = Remote::new(false);
    fs::create_dir_all(remote.profile()).expect("profile");
    let script = remote.script("/w/main");

    let (outcome, output) = remote.run(&script);
    assert_eq!(finished_code(outcome), Some(0));
    assert_eq!(output, b"ran\n");
    assert_eq!(
        remote.log(),
        format!(
            "nix develop {} -c env MBX_SHARE_OUT_DIR=0 MBX_TARGET_VIEWS=0 CARGO_TERM_COLOR=always \
             CARGO_TERM_PROGRESS_WHEN=always CARGO_TERM_PROGRESS_WIDTH=100 sh -c printf \
             'command\\n' >'{}'; echo ran\n",
            remote.profile().display(),
            remote.path("events").display()
        )
    );
    assert_eq!(remote.stderr(), "", "no phase line without a build");
    let env_dir = remote.root().join("envs/v1").join(HASH);
    assert!(env_dir.join("last-use").is_file());
    let ws = remote.root().join("ws");
    let link = fs::read_dir(&ws)
        .expect("workspaces")
        .map(|entry| entry.expect("entry").path().join("env"))
        .next()
        .expect("one workspace");
    assert_eq!(
        fs::read_link(link).expect("env link"),
        Path::new(&format!("../../envs/v1/{HASH}/profile"))
    );
}

#[test]
fn two_calls_together_realise_the_dev_shell_once() {
    let (remote, mut fifos) = Remote::new(true);
    let (main, linked) = (remote.script("/w/main"), remote.script("/w/linked"));

    let remote = &remote;
    let outcomes = thread::scope(|scope| {
        let calls = [&main, &linked].map(|script| scope.spawn(move || remote.run(script)));
        println!("step: wait until one call realises and both reached the dev shell lock");
        let (mut arrived, mut realising) = (0, 0);
        // Without the lock both calls realise at once; stop waiting then.
        while (arrived < 2 || realising < 1) && realising < 2 {
            let mut line = String::new();
            fifos.events.read_line(&mut line).expect("event");
            match line.as_str() {
                "arrive\n" => arrived += 1,
                "develop\n" => realising += 1,
                other => panic!("unexpected event {other:?}"),
            }
        }
        println!("step: open the gate for every waiting realisation");
        fifos.gate.write_all(b"go\ngo\n").expect("gate");
        calls.map(|call| call.join().expect("call thread"))
    });

    for (outcome, output) in outcomes {
        assert_eq!(finished_code(outcome), Some(0));
        assert_eq!(output, b"ran\n");
    }
    let log = remote.log();
    let realisations = log
        .lines()
        .filter(|line| line.starts_with(&format!("nix develop {DRV} --profile ")))
        .count();
    assert_eq!(realisations, 1, "{log}");
    assert!(remote.profile().is_dir());
}

#[test]
fn the_pack_uploads_while_the_dev_shell_builds_and_the_command_waits_for_both() {
    let (remote, mut fifos) = Remote::new(true);
    let (builder, pack) = remote.pack_builder();
    let script = builder.build();

    // The test opens the gate before any assertion, so a failed assertion
    // never leaves the call blocked in the build.
    let (remote, pack) = (&remote, &pack);
    let (mut before_gate, after_gate, (result, output)) = thread::scope(|scope| {
        let call = scope.spawn(|| remote.try_run(&script, Some(pack)));
        println!("step: wait until the pack is read and the build blocks");
        let before_gate = [fifos.next_event(), fifos.next_event()];
        println!("step: let the build finish, then wait for the command");
        fifos.gate.write_all(b"go\n").expect("gate");
        let after_gate = [fifos.next_event(), fifos.next_event()];
        (before_gate, after_gate, call.join().expect("call thread"))
    });

    before_gate.sort();
    assert_eq!(before_gate, ["develop\n", "packed\n"]);
    assert_eq!(after_gate, ["built\n", "command\n"]);
    assert_eq!(finished_code(result.expect("run")), Some(0));
    assert_eq!(output, b"ran\n");
    assert_build_lines(&remote.stderr(), "cargo-offload: dev shell ready after ");
    assert!(remote.profile().is_dir());
}

#[test]
fn a_failed_build_ends_the_call_with_its_exit_code_before_ready() {
    let (remote, mut fifos) = Remote::new(true);
    // A second answer keeps a wrong second build from blocking the test.
    fifos.gate.write_all(b"fail\nfail\n").expect("gate");
    let (result, output) = remote.try_run(&remote.script("/w/main"), None);

    match result {
        Err(RunError::Status { exit, .. }) => assert_eq!(exit.code(), Some(3)),
        other => panic!("unexpected result {other:?}"),
    }
    assert!(output.is_empty());
    assert!(!remote.profile().exists());
    let log = remote.log();
    assert_eq!(
        log.lines().filter(|line| line.starts_with("nix ")).count(),
        1,
        "one build and no command: {log}"
    );
    assert_build_lines(
        &remote.stderr(),
        "cargo-offload: the dev shell build failed after ",
    );
}

#[test]
fn an_end_of_input_during_the_pack_read_stops_the_build() {
    let (remote, mut fifos) = Remote::new(true);
    let (builder, pack) = remote.pack_builder();
    let script = builder.build();
    let mut call = remote
        .transport()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .expect("start the call");
    let group = ProcessGroup::new(&call);
    let mut stdin = call.stdin.take().expect("piped");
    stdin.write_all(&script.stdin_prefix()).expect("script");
    stdin
        .write_all(&pack[..pack.len() / 2])
        .expect("half the pack");

    println!("step: wait until the build blocks");
    assert_eq!(fifos.next_event(), "develop\n");
    drop(stdin);
    println!("step: wait for the end of the call");
    let status = call.wait().expect("wait");
    group.disarm();
    assert!(!status.success(), "{status}");

    // The path of the fake `nix` is unique to this test, and the script
    // waits for the build job before it exits.
    let fake_nix = remote.path("bin/nix");
    let pgrep = Command::new("pgrep")
        .arg("-f")
        .arg(&fake_nix)
        .output()
        .expect("run pgrep");
    assert_eq!(
        pgrep.status.code(),
        Some(1),
        "a fake nix outlived the call: {}",
        String::from_utf8_lossy(&pgrep.stdout)
    );
    assert!(!remote.log().contains(" -c env "), "{}", remote.log());
    assert!(!remote.profile().exists());
}

/// `cargo offload gc` deletes the profile folder with its lock file after
/// the build job opened the lock file and before it locks it: the job then
/// creates the folder again, locks the new file, and builds the profile.
#[test]
fn a_build_locks_again_when_gc_deleted_the_profile_folder_before_the_lock() {
    let (remote, mut fifos) = Remote::new(true);
    fs::write(remote.path("gc-envs"), b"").expect("control file");
    // A second answer keeps a wrong second build from blocking the test.
    fifos.gate.write_all(b"go\ngo\n").expect("gate");

    let (outcome, output) = remote.run(&remote.script("/w/main"));

    assert_eq!(finished_code(outcome), Some(0));
    assert_eq!(output, b"ran\n");
    assert!(!remote.path("gc-envs").exists(), "the deletion ran");
    let events: Vec<String> = (0..5)
        .map(|_| {
            let mut line = String::new();
            fifos.events.read_line(&mut line).expect("event");
            line
        })
        .collect();
    assert_eq!(
        events,
        ["arrive\n", "arrive\n", "develop\n", "built\n", "command\n"]
    );
    assert!(remote.profile().is_dir());
}
