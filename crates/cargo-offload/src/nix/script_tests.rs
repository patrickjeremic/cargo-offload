//! The Nix mode steps of the remote script against a local `sh`, with fake
//! `nix`, `nix-store`, and `flock` scripts first on `PATH`. Each call
//! starts in its own process group, as sshd starts a session without a TTY.
//!
//! The fakes report events on a FIFO that the test holds open for reading
//! and writing, so a write never blocks and the test waits for each event
//! without a sleep. The fake realisation waits on a second FIFO, the gate.

use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    thread,
};

use offload_core::{
    BOOTSTRAP_COMMAND, ClientId, NixSteps, RemoteScript, Repair, ScriptCommand, ShellWord,
    StoreDerivation, WorktreeKey,
};
use tempfile::TempDir;

use crate::runner::{CallStop, RunOutcome, run};

const DRV: &str = "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell.drv";
const HASH: &str = "0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc";

fn word(value: &str) -> ShellWord {
    ShellWord::quote(value).expect("test values have no NUL byte")
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("temp paths are UTF-8")
}

/// The state of the remote host in a temporary folder: `bin/` with the
/// fakes, the remote root `root/`, the invocation log, and the FIFOs.
struct Remote {
    dir: TempDir,
}

/// The test ends of the FIFOs, held open for reading and writing.
struct Fifos {
    events: BufReader<File>,
    gate: File,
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
        // `nix develop <drv> --profile <profile> -c true` realises after
        // the gate opens; `nix develop <profile> -c <command>` checks that
        // the profile path resolves from the work folder and runs the
        // command.
        fake(
            &bin,
            "nix",
            &format!(
                r#"printf 'nix %s\n' "$*" >>'{log}'
[ "$1" = develop ] || exit 64
if [ "$3" = --profile ]; then
  printf 'develop\n' >'{events_str}'
  read -r _ <'{gate_str}'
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
        // with the real `flock` from the rest of `PATH`.
        fake(
            &bin,
            "flock",
            &format!(
                "if [ \"$1\" = 8 ]; then printf 'arrive\\n' >'{events_str}'; fi\n\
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
    /// steps around `sh -c 'echo ran'`. All remote paths are home paths, as
    /// in production.
    fn script(&self, local_path: &str) -> RemoteScript {
        let worktree =
            WorktreeKey::new(ClientId::from_bytes([7; 16]), Path::new(local_path)).expect("key");
        let workspace = format!("{}/ws/{}", Self::ROOT, worktree.as_str());
        fs::create_dir_all(self.path(&workspace).join("src")).expect("work folder");
        let drv = StoreDerivation::parse(DRV).expect("valid");
        let nix = NixSteps::new(Self::ROOT, &worktree, &drv).expect("relative root");
        let command = ScriptCommand::new(word("sh"))
            .arg(word("-c"))
            .arg(word("echo ran"));
        let home_path = |path: &str| ShellWord::home_path(path).expect("relative path");
        RemoteScript::builder(
            home_path(&workspace),
            home_path(&format!("{workspace}/src")),
            command,
        )
        .guard(nix.guard())
        .after_pack(nix.realise())
        .command_prefix(nix.command_prefix())
        .build()
    }

    /// `sh` with the bootstrap, `$HOME` in the temporary folder, and the
    /// fakes first on `PATH`. It starts in `bin/`, so no path can depend on
    /// the start folder.
    fn transport(&self) -> Command {
        let mut path = self.path("bin").into_os_string();
        path.push(":");
        path.push(env::var_os("PATH").expect("PATH names the shell tools"));
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(BOOTSTRAP_COMMAND)
            .env("PATH", path)
            .env("HOME", self.dir.path())
            .current_dir(self.path("bin"))
            .process_group(0);
        command
    }

    fn run(&self, script: &RemoteScript) -> (RunOutcome, Vec<u8>) {
        let mut output = Vec::new();
        let outcome = run(
            self.transport(),
            script,
            None,
            &mut output,
            &CallStop::default(),
        )
        .expect("run");
        (outcome, output)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    fn profile(&self) -> PathBuf {
        self.root().join("envs").join(HASH).join("profile")
    }
}

fn fake(bin: &Path, name: &str, body: &str) {
    let path = bin.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}")).expect("write fake");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn finished_code(outcome: RunOutcome) -> Option<i32> {
    match outcome {
        RunOutcome::Finished(status) => status.code(),
        other => panic!("unexpected outcome {other:?}"),
    }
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
            "nix develop {} -c sh -c echo ran\n",
            remote.profile().display()
        )
    );
    let env_dir = remote.root().join("envs").join(HASH);
    assert!(env_dir.join("last-use").is_file());
    let ws = remote.root().join("ws");
    let link = fs::read_dir(&ws)
        .expect("workspaces")
        .map(|entry| entry.expect("entry").path().join("env"))
        .next()
        .expect("one workspace");
    assert_eq!(
        fs::read_link(link).expect("env link"),
        Path::new(&format!("../../envs/{HASH}/profile"))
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
