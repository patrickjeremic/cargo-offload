//! The runner against a local `sh` that runs the same bootstrap as the
//! remote login shell. Each call starts in its own process group, as sshd
//! starts a session without a TTY, so `kill -TERM 0` stays inside the call.

use std::{
    env,
    fs::{self, OpenOptions},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::{Path, PathBuf},
};

use offload_core::{
    BOOTSTRAP_COMMAND, ScriptBuilder, ScriptCommand, ScriptStep, ShellWord,
    dashboard::{CallProcess, CallState, ProcessStart},
};
use tempfile::TempDir;

use super::*;
use crate::dashboard::CallInfo;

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
        RunOutcome::Finished {
            exit,
            paths: None,
            report: None,
        } => exit.code(),
        other => panic!("unexpected outcome {other:?}"),
    }
}

/// Where a test call writes: standard output to `output`, with both local
/// streams terminals, so the bytes pass unchanged.
fn terminals<'a, W>(output: &'a mut W, publisher: &'a Publisher) -> CallOutput<'a, W> {
    CallOutput {
        output,
        publisher,
        streams: LocalStreams::TERMINALS,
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
fn dropping_process_group_kills_its_shell_helper() {
    let temp = TempDir::new().expect("temp dir");
    let gate = temp.path().join("gate");
    assert!(
        Command::new("mkfifo")
            .arg(&gate)
            .status()
            .expect("mkfifo")
            .success()
    );
    let _test_side = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&gate)
        .expect("open gate");
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(r#"read -r _ <"$1" || exit 1"#)
        .arg("sh")
        .arg(&gate)
        .process_group(0)
        .spawn()
        .expect("sh runs");
    let group = ProcessGroup::new(&child);

    drop(group);

    assert_eq!(child.wait().expect("wait").signal(), Some(9));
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
            r#"echo first; read -r _ <"$1" || exit 1; echo second; echo third"#,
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
        &mut terminals(&mut output, &Publisher::disabled()),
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
        &mut terminals(&mut output, &Publisher::disabled()),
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
        &mut terminals(&mut output, &Publisher::disabled()),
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
        &mut terminals(&mut output, &Publisher::disabled()),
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
        &mut terminals(&mut output, &Publisher::disabled()),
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
        r#"echo started; read -r _ <"$1" || exit 1"#,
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
    let outcome = run(
        local_bootstrap(),
        &script,
        None,
        &mut terminals(&mut output, &Publisher::disabled()),
        &stop,
    )
    .expect("run");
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

    let outcome = run(
        local_bootstrap(),
        &script,
        None,
        &mut terminals(&mut output, &Publisher::disabled()),
        &stop,
    )
    .expect("run");
    assert!(matches!(outcome, RunOutcome::Stopped), "{outcome:?}");
}

/// The pack reader reads the whole pack, then an after-pack step writes on
/// standard error and fails before `ready`, so the call stays in the
/// upload phase with its counted bytes.
#[test]
fn the_dashboard_counts_the_pack_bytes_and_sees_standard_error() {
    let fixture = Fixture::new();
    let pack = vec![b'p'; 3 * PACK_WRITE + 5];
    let reader = sh(r#"head -c "$1" >/dev/null"#, &[&pack.len().to_string()]);
    let script = fixture
        .script(sh("echo never", &[]))
        .pack_reader(reader)
        .after_pack(ScriptStep::command(sh("echo applied >&2; exit 3", &[])))
        .build();
    let process = CallProcess {
        pid: 1,
        start: ProcessStart::new(2),
    };
    let info = CallInfo {
        project: "/p".to_owned(),
        host: "h".to_owned(),
        command: vec!["build".to_owned()],
    };
    let publisher = Publisher::in_dir(fixture.root.path(), process, info);
    let mut output = Vec::new();

    let error = run(
        local_bootstrap(),
        &script,
        Some(&pack),
        &mut terminals(&mut output, &publisher),
        &CallStop::default(),
    )
    .expect_err("no status line");
    assert!(matches!(error, RunError::Status { .. }), "{error:?}");
    publisher.finish(3);

    let text = fs::read_to_string(fixture.path(&process.file_name())).expect("state file");
    let call = CallState::parse(&text).expect("parse");
    let total = u64::try_from(pack.len()).expect("small pack");
    assert_eq!(
        call.phase
            .transfer()
            .map(|transfer| (transfer.done, transfer.total)),
        Some((total, Some(total))),
        "{:?}",
        call.phase
    );
    assert_eq!(call.phase.name(), "upload");
    assert_eq!(call.output, ["applied"]);
}

/// The output holds a lone record separator and a cut copy of the marker,
/// as a test of this tool can print. Every chunk size gives the same
/// output and the same report.
#[test]
fn the_report_after_the_marker_stays_out_of_the_output() {
    let marker = ReportMarker::new([7; offload_core::MARKER_NONCE_LEN]);
    let output_part = [
        b"line one\n\x1e lone separator\n".as_slice(),
        &marker.as_bytes()[..10],
        b" cut marker\nlast line without newline",
    ]
    .concat();
    let report = b"rsync yes\nend\n";
    let stream = [output_part.as_slice(), marker.as_bytes(), report].concat();
    for size in 1..=stream.len() {
        let mut split = ReportSplit::new(Some(marker.as_bytes()));
        let mut output = Vec::new();
        for chunk in stream.chunks(size) {
            split.push(chunk, &mut output).expect("write");
        }
        let got = split.finish(&mut output).expect("write");
        assert_eq!(output, output_part, "chunk size {size}");
        assert_eq!(got.as_deref(), Some(report.as_slice()), "chunk size {size}");
    }

    let mut split = ReportSplit::new(Some(marker.as_bytes()));
    let mut output = Vec::new();
    split.push(&output_part, &mut output).expect("write");
    assert_eq!(split.finish(&mut output).expect("write"), None);
    assert_eq!(output, output_part, "without the marker all output passes");
}

/// Colored output with a progress line, as remote Cargo writes it, and its
/// plain form.
const COLORED_PRINTF: &str = r"printf '\033[1m\033[92m   Compiling\033[0m a\n    Building [=> ] 1/2: a\r\033[K\033[1mdone\033[0m\n'";
const COLORED: &[u8] =
    b"\x1b[1m\x1b[92m   Compiling\x1b[0m a\n    Building [=> ] 1/2: a\r\x1b[K\x1b[1mdone\x1b[0m\n";
const PLAIN: &[u8] = b"   Compiling a\ndone\n";

#[test]
fn standard_output_is_unchanged_on_a_terminal_and_plain_elsewhere() {
    let fixture = Fixture::new();
    let script = fixture.script(sh(COLORED_PRINTF, &[])).build();
    for (stdout, expected) in [
        (LocalStream::Terminal, COLORED),
        (LocalStream::Plain, PLAIN),
    ] {
        let mut output = Vec::new();
        let outcome = run(
            local_bootstrap(),
            &script,
            None,
            &mut CallOutput {
                output: &mut output,
                publisher: &Publisher::disabled(),
                streams: LocalStreams {
                    stdout,
                    stderr: LocalStream::Terminal,
                },
            },
            &CallStop::default(),
        )
        .expect("run");
        assert_eq!(finished_code(outcome), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&output),
            String::from_utf8_lossy(expected),
            "{stdout:?}"
        );
    }
}

#[test]
fn standard_error_is_unchanged_on_a_terminal_and_plain_elsewhere() {
    for (stream, expected) in [
        (LocalStream::Terminal, COLORED),
        (LocalStream::Plain, PLAIN),
    ] {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(format!("{COLORED_PRINTF} >&2"))
            .stderr(Stdio::piped())
            .spawn()
            .expect("sh");
        let stderr = child.stderr.take().expect("stderr is piped above");
        let mut local = Vec::new();
        pass_stderr(
            stderr,
            &mut local,
            LocalCopy::new(stream),
            &Publisher::disabled(),
        );
        assert!(child.wait().expect("wait").success());
        assert_eq!(
            String::from_utf8_lossy(&local),
            String::from_utf8_lossy(expected),
            "{stream:?}"
        );
    }
}

const SIGINT_HELPER_ROOT: &str = "CARGO_OFFLOAD_RUNNER_SIGINT_HELPER_ROOT";

/// Runs alone in a child of `sigint_flushes_held_plain_output_before_exiting`,
/// so its real SIGINT cannot affect any other test.
#[test]
fn sigint_flush_helper() {
    let Some(root) = env::var_os(SIGINT_HELPER_ROOT).map(PathBuf::from) else {
        return;
    };
    let ready = root.join("ready");
    let never = root.join("never");
    let script = RemoteScript::builder(
        path_word(&root.join("ws")),
        path_word(&root.join("src")),
        sh(
            r#"printf '\033[1mheld stdout\033[0m'; printf '\033[1mheld stderr\033[0m' >&2; printf x >"$1"; read -r _ <"$2" || exit 1"#,
            &[
                ready.to_str().expect("UTF-8"),
                never.to_str().expect("UTF-8"),
            ],
        ),
    )
    .build();
    let mut output = fs::File::create(root.join("stdout")).expect("stdout file");
    let outcome = run(
        local_bootstrap(),
        &script,
        None,
        &mut CallOutput {
            output: &mut output,
            publisher: &Publisher::disabled(),
            streams: LocalStreams {
                stdout: LocalStream::Plain,
                stderr: LocalStream::Plain,
            },
        },
        &CallStop::default(),
    )
    .expect("run");
    panic!("SIGINT did not terminate the helper: {outcome:?}");
}

#[test]
fn sigint_flushes_held_plain_output_before_exiting() {
    let fixture = Fixture::new();
    for name in ["ready", "never"] {
        assert!(
            Command::new("mkfifo")
                .arg(fixture.path(name))
                .status()
                .expect("mkfifo")
                .success()
        );
    }
    // Opening both ends lets the shell publish its event without a second
    // process whose only job would be to open the other end.
    let mut ready = OpenOptions::new()
        .read(true)
        .write(true)
        .open(fixture.path("ready"))
        .expect("open ready FIFO");
    let stderr = fs::File::create(fixture.path("stderr")).expect("stderr file");
    let mut helper = Command::new(env::current_exe().expect("test executable"))
        .args([
            "--exact",
            "runner::tests::sigint_flush_helper",
            "--nocapture",
        ])
        .env(SIGINT_HELPER_ROOT, fixture.root.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr))
        .process_group(0)
        .spawn()
        .expect("helper test process");
    let group = ProcessGroup::new(&helper);

    println!("step: wait until both unfinished lines reach the client");
    let mut event = [0];
    ready.read_exact(&mut event).expect("ready event");
    assert_eq!(event, [b'x']);
    println!("step: interrupt only the helper test process");
    kill_process(Pid::from_child(&helper), Signal::INT).expect("SIGINT helper");
    println!("step: wait for the helper to flush and die by SIGINT");
    let status = helper.wait().expect("wait for helper");
    group.disarm();

    assert_eq!(status.signal(), Some(Signal::INT.as_raw()), "{status}");
    assert_eq!(
        fs::read(fixture.path("stdout")).expect("stdout"),
        b"held stdout"
    );
    assert_eq!(
        fs::read(fixture.path("stderr")).expect("stderr"),
        b"held stderr"
    );
}
