//! Boundary test: the sync guard of several worktrees runs at the same
//! time in a local `sh`, through the same bootstrap that SSH gives the login
//! shell, against a repository that does not exist yet.

use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

use offload_core::{
    BOOTSTRAP_COMMAND, ClientId, CommitId, FileTimes, ObjectFormat, RemoteScript, RepositoryKey,
    ScriptCommand, ScriptStep, ShellWord, SourceSync, SyncPlan, TimeScope, WorktreeKey,
};
use tempfile::TempDir;

mod support;
use support::ProcessGroup;

/// Parallel first calls of this many worktrees. Two parallel `git init`
/// calls on one folder already fail in most rounds; more callers make a
/// lost race in the repository creation near certain.
const WORKTREES: u8 = 8;

fn word(value: &str) -> ShellWord {
    ShellWord::quote(value).expect("test values have no NUL byte")
}

fn mkfifo(path: &Path) {
    let status = Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("mkfifo runs");
    assert!(status.success(), "mkfifo {}", path.display());
}

/// A guard before the sync guard: report on the `ready` FIFO, then wait for
/// one byte on the `gate` FIFO. The test opens both FIFOs for reading and
/// writing, so no open blocks, and releases all calls at once.
fn start_gate(ready: &Path, gate: &Path) -> ScriptStep {
    let path = |path: &Path| word(path.to_str().expect("UTF-8 temp path"));
    ScriptStep::command(
        ScriptCommand::new(word("sh"))
            .arg(word("-c"))
            .arg(word(r#"echo ready >"$1"; read -r _ <"$2" || exit 1"#))
            .arg(word("sh"))
            .arg(path(ready))
            .arg(path(gate)),
    )
}

#[test]
fn parallel_first_calls_create_one_repository() {
    let home = TempDir::new().expect("remote home");
    let root = home.path().to_str().expect("UTF-8 temp path");
    let client = ClientId::from_bytes([7; ClientId::LEN]);
    let repository = RepositoryKey::new(client, Path::new("/project/.git")).expect("absolute path");
    // A snapshot that no repository has: after the guard has created the
    // repository, the call answers `stale tree` and ends before the pack.
    let missing = CommitId::parse(&"1".repeat(40)).expect("valid ID");
    let plan = SyncPlan::new(missing.clone(), [missing]);
    let fifos = TempDir::new().expect("FIFO folder");
    let (ready_path, gate_path) = (fifos.path().join("ready"), fifos.path().join("gate"));
    mkfifo(&ready_path);
    mkfifo(&gate_path);
    let open = |path: &Path| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .expect("open FIFO")
    };
    let (ready, mut gate) = (open(&ready_path), open(&gate_path));

    let calls: Vec<_> = (0..WORKTREES)
        .map(|index| {
            let worktree = WorktreeKey::new(client, Path::new(&format!("/project/wt{index}")))
                .expect("absolute path");
            let sync = SourceSync::new(root, &repository, &worktree, ObjectFormat::Sha1)
                .expect("no NUL byte");
            let builder = RemoteScript::builder(
                sync.workspace(),
                sync.work_dir(),
                ScriptCommand::new(word("true")),
            )
            .guard(start_gate(&ready_path, &gate_path));
            let script = sync
                .apply_to(builder, &plan, &FileTimes::new(TimeScope::All), None)
                .build();
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(BOOTSTRAP_COMMAND)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .process_group(0)
                .spawn()
                .expect("start sh");
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(&script.stdin_prefix())
                .expect("write script");
            child
        })
        .collect();
    let groups: Vec<ProcessGroup> = calls.iter().map(ProcessGroup::new).collect();

    println!("step: wait until all {WORKTREES} calls reach the gate");
    let mut ready = BufReader::new(ready);
    for _ in 0..WORKTREES {
        let mut line = String::new();
        ready.read_line(&mut line).expect("read ready FIFO");
        assert_eq!(line, "ready\n");
    }
    for _ in 0..WORKTREES {
        writeln!(gate).expect("open the gate");
    }
    println!("step: wait for {WORKTREES} parallel calls");
    for (child, group) in calls.into_iter().zip(groups) {
        let output = child.wait_with_output().expect("wait for sh");
        group.disarm();
        assert!(output.status.success(), "{}", output.status);
        assert_eq!(output.stdout, b"cargo-offload stale tree\n");
    }
    let parent = home.path().join("repos/v1").join(repository.as_str());
    let mut entries: Vec<_> = fs::read_dir(&parent)
        .expect("repository folder")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    entries.sort();
    // `lock` is the repository lock that each sync takes shared.
    assert_eq!(entries, ["lock", "repo.git"], "no leftover init folder");
    let bare = Command::new("git")
        .arg("--git-dir")
        .arg(parent.join("repo.git"))
        .args(["rev-parse", "--is-bare-repository"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run git");
    assert_eq!(bare.stdout, b"true\n");
    let nested = fs::read_dir(parent.join("repo.git"))
        .expect("repo.git")
        .filter(|entry| {
            entry
                .as_ref()
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .starts_with("init.")
        })
        .count();
    assert_eq!(nested, 0, "no init folder moved into repo.git");
}
