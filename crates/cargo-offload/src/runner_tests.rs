//! The runner against a local `sh` that runs the same bootstrap as the
//! remote login shell. Each call starts in its own process group, as sshd
//! starts a session without a TTY, so `kill -TERM 0` stays inside the call.

use std::{
    fs::{self, OpenOptions},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
};

use offload_core::{BOOTSTRAP_COMMAND, ScriptBuilder, ScriptCommand, ShellWord};
use tempfile::TempDir;

use super::*;

fn word(value: &str) -> ShellWord {
    ShellWord::quote(value).expect("test values have no NUL byte")
}

fn path_word(path: &Path) -> ShellWord {
    ShellWord::quote_os(path.as_os_str()).expect("temp paths are UTF-8")
}

/// `sh -c <body> sh <args>...`
fn sh(body: &str, args: &[&str]) -> ScriptCommand {
    ScriptCommand::new(word("sh"))
        .arg(word("-c"))
        .arg(word(body))
        .arg(word("sh"))
        .args(args.iter().map(|arg| word(arg)))
}

fn local_bootstrap() -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(BOOTSTRAP_COMMAND).process_group(0);
    command
}

struct Fixture {
    root: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().expect("temp dir");
        fs::create_dir(root.path().join("src")).expect("work dir");
        Self { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn script(&self, command: ScriptCommand) -> ScriptBuilder {
        RemoteScript::builder(
            path_word(&self.path("ws")),
            path_word(&self.path("src")),
            command,
        )
    }
}

fn finished_code(outcome: RunOutcome) -> Option<i32> {
    match outcome {
        RunOutcome::Finished { exit, paths: None } => exit.code(),
        other => panic!("unexpected outcome {other:?}"),
    }
}

/// Output sink that releases the command once the first line arrived. If
/// the runner held the output back until the end, the command would wait
/// forever for the release.
struct ReleaseOnFirstLine {
    seen: Vec<u8>,
    release: Option<PathBuf>,
}

impl Write for ReleaseOnFirstLine {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.seen.extend_from_slice(bytes);
        if self.seen.starts_with(b"first\n")
            && let Some(fifo) = self.release.take()
        {
            println!("step: release the command after its first line");
            let mut fifo = OpenOptions::new().write(true).open(fifo)?;
            fifo.write_all(b"go\n")?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn streams_output_in_order_while_the_command_runs() {
    let fixture = Fixture::new();
    let release = fixture.path("release");
    let status = Command::new("mkfifo")
        .arg(&release)
        .status()
        .expect("mkfifo");
    assert!(status.success());
    let release_arg = release.to_str().expect("UTF-8");
    let script = fixture
        .script(sh(
            r#"echo first; read -r _ <"$1"; echo second; echo third"#,
            &[release_arg],
        ))
        .build();
    let mut output = ReleaseOnFirstLine {
        seen: Vec::new(),
        release: Some(release.clone()),
    };

    let outcome = run(
        local_bootstrap(),
        &script,
        None,
        &mut output,
        &CallStop::default(),
    )
    .expect("run");
    assert_eq!(finished_code(outcome), Some(0));
    assert_eq!(output.seen, b"first\nsecond\nthird\n");
}

#[test]
fn exit_code_of_the_command_passes_through() {
    let fixture = Fixture::new();
    let script = fixture.script(sh("echo failing; exit 101", &[])).build();
    let mut output = Vec::new();

    let outcome = run(
        local_bootstrap(),
        &script,
        None,
        &mut output,
        &CallStop::default(),
    )
    .expect("run");
    assert_eq!(finished_code(outcome), Some(101));
    assert_eq!(output, b"failing\n");
}

#[test]
fn pack_reaches_the_script_byte_exact() {
    let fixture = Fixture::new();
    // Larger than a pipe buffer, with every byte value, newlines, and NUL.
    let pack: Vec<u8> = (0..200_000_u32)
        .map(|index| (index.wrapping_mul(7) ^ (index >> 8)) as u8)
        .collect();
    let received = fixture.path("received");
    let len = pack.len().to_string();
    let reader = sh(
        r#"head -c "$1" >"$2""#,
        &[&len, received.to_str().expect("UTF-8")],
    );
    let script = fixture
        .script(sh("echo ran", &[]))
        .pack_reader(reader)
        .build();
    let mut output = Vec::new();

    let outcome = run(
        local_bootstrap(),
        &script,
        Some(&pack),
        &mut output,
        &CallStop::default(),
    )
    .expect("run");
    assert_eq!(finished_code(outcome), Some(0));
    assert_eq!(output, b"ran\n");
    assert!(
        fs::read(&received).expect("read") == pack,
        "pack bytes differ"
    );
}

/// A transport that answers with a fixed first line and ignores its input.
fn answering(first_line: &str) -> Command {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(r#"printf '%s\n' "$1""#)
        .arg("sh")
        .arg(first_line);
    command
}

#[test]
fn repair_status_returns_to_the_caller() {
    let fixture = Fixture::new();
    let script = fixture.script(sh("true", &[])).build();
    let mut output = Vec::new();

    let outcome = run(
        answering("cargo-offload stale tree"),
        &script,
        None,
        &mut output,
        &CallStop::default(),
    )
    .expect("run");
    assert!(matches!(outcome, RunOutcome::Repair(Repair::StaleTree)));
    assert!(output.is_empty());
}

#[test]
fn unknown_first_line_is_an_error() {
    let fixture = Fixture::new();
    let script = fixture.script(sh("true", &[])).build();
    let mut output = Vec::new();

    let error = run(
        answering("Welcome!"),
        &script,
        None,
        &mut output,
        &CallStop::default(),
    )
    .expect_err("no status");
    assert!(matches!(
        error,
        RunError::Status {
            source: StatusError::Unknown(_),
            ..
        }
    ));
    assert!(output.is_empty());
}

/// A command that prints `started`, then blocks in the open of a FIFO
/// that no process writes. Only a signal ends it.
fn blocking_command(fixture: &Fixture) -> ScriptCommand {
    let never = fixture.path("never");
    let status = Command::new("mkfifo").arg(&never).status().expect("mkfifo");
    assert!(status.success());
    sh(
        r#"echo started; read -r _ <"$1""#,
        &[never.to_str().expect("UTF-8")],
    )
}

/// Output sink that stops the call once the command printed `started`.
struct StopWhenStarted<'a> {
    seen: Vec<u8>,
    stop: &'a CallStop,
}

impl Write for StopWhenStarted<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.seen.extend_from_slice(bytes);
        if self.seen == b"started\n" {
            println!("step: stop the call while the command blocks");
            self.stop.stop();
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn stop_ends_the_running_command() {
    let fixture = Fixture::new();
    let script = fixture.script(blocking_command(&fixture)).build();
    let stop = CallStop::default();
    let mut output = StopWhenStarted {
        seen: Vec::new(),
        stop: &stop,
    };

    // The runner returns only at the end of standard output, which the
    // blocked command holds until the watcher stops it.
    let outcome = run(local_bootstrap(), &script, None, &mut output, &stop).expect("run");
    assert!(matches!(outcome, RunOutcome::Stopped), "{outcome:?}");
    assert_eq!(output.seen, b"started\n");
}

#[test]
fn stop_before_the_call_stops_the_call_at_once() {
    let fixture = Fixture::new();
    let script = fixture.script(blocking_command(&fixture)).build();
    let stop = CallStop::default();
    stop.stop();
    let mut output = Vec::new();

    let outcome = run(local_bootstrap(), &script, None, &mut output, &stop).expect("run");
    assert!(matches!(outcome, RunOutcome::Stopped), "{outcome:?}");
}
