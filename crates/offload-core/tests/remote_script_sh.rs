//! Boundary tests: the generated script runs in a local `sh` through the
//! same bootstrap command that SSH gives the login shell.
//!
//! Each call starts in its own process group, as sshd starts a session
//! without a TTY in its own session, so that `kill -TERM 0` of the script
//! stays inside the call. No test waits on time: the watchdog ticks come
//! from a FIFO that the test writes, and every wait is for an event.

use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
};

use offload_core::{
    BOOTSTRAP_COMMAND, RemoteScript, Repair, ScriptBuilder, ScriptCleanup, ScriptCommand,
    ScriptStep, ShellWord,
};
use tempfile::TempDir;

mod support;
use support::ProcessGroup;

const SIGTERM: i32 = 15;

fn word(value: &str) -> ShellWord {
    ShellWord::quote(value).expect("test values have no NUL byte")
}

fn path_word(path: &Path) -> ShellWord {
    ShellWord::quote_os(path.as_os_str()).expect("temp paths are UTF-8")
}

/// `sh -c <body> sh <args>...`: a test command written as shell text.
fn sh(body: &str, args: &[&Path]) -> ScriptCommand {
    ScriptCommand::new(word("sh"))
        .arg(word("-c"))
        .arg(word(body))
        .arg(word("sh"))
        .args(args.iter().map(|arg| path_word(arg)))
}

fn mkfifo(path: &Path) {
    let status = Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("mkfifo runs");
    assert!(status.success(), "mkfifo {}", path.display());
}

/// Writes one line into a FIFO. The open blocks until a reader opens it.
fn write_fifo(path: &Path, line: &str) {
    let mut fifo = OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open FIFO");
    writeln!(fifo, "{line}").expect("write FIFO");
}

/// The test side of the watchdog ticks. Each tick command first writes
/// `tick` into the `reach` FIFO, then waits for one line on the `pass`
/// FIFO, then exits with `exit_code`. The test therefore knows when the
/// watchdog has reached a tick, which is after it checked the tick before,
/// and decides when the tick ends. Each FIFO carries one line per tick: the
/// test writes `pass` only after it read the `reach` line of the same tick,
/// and the next tick starts only after this one ended.
struct Ticks {
    reach: PathBuf,
    pass: PathBuf,
    exit_code: u8,
}

impl Ticks {
    fn command(&self) -> ScriptCommand {
        sh(
            r#"echo tick >"$1"; read -r _ <"$2" || exit 1; exit "$3""#,
            &[self.reach.as_path(), self.pass.as_path()],
        )
        .arg(word(&self.exit_code.to_string()))
    }

    /// Waits until the watchdog runs tick `tick`.
    fn reach(&self, tick: u32) {
        println!("step: wait for tick {tick}");
        let mut line = String::new();
        File::open(&self.reach)
            .and_then(|mut fifo| fifo.read_to_string(&mut line))
            .expect("read tick FIFO");
        assert_eq!(line, "tick\n");
    }

    /// Ends the tick that the watchdog runs.
    fn pass(&self) {
        write_fifo(&self.pass, "pass");
    }
}

/// Folders and FIFOs of one test. The workspace path holds a space and a
/// single quote, so each run also proves the quoting of caller values.
struct Fixture {
    _root: TempDir,
    workspace: PathBuf,
    work_dir: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().expect("temp dir");
        let workspace = root.path().join("work space's");
        let work_dir = root.path().join("src");
        fs::create_dir(&work_dir).expect("work dir");
        Self {
            root: root.path().to_path_buf(),
            _root: root,
            workspace,
            work_dir,
        }
    }

    fn fifo(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        mkfifo(&path);
        path
    }

    fn ticks(&self, name: &str) -> Ticks {
        self.ticks_with_exit(name, 0)
    }

    fn ticks_with_exit(&self, name: &str, exit_code: u8) -> Ticks {
        Ticks {
            reach: self.fifo(name),
            pass: self.fifo(&format!("{name}-pass")),
            exit_code,
        }
    }

    fn builder(&self, command: ScriptCommand) -> ScriptBuilder {
        RemoteScript::builder(
            path_word(&self.workspace),
            path_word(&self.work_dir),
            command,
        )
    }

    /// A script for `command` whose watchdog ticks come from `ticks`.
    fn script(&self, command: ScriptCommand, ticks: &Ticks) -> RemoteScript {
        self.builder(command).watchdog_tick(ticks.command()).build()
    }

    fn heartbeat_count(&self) -> usize {
        let path = self.workspace.join(RemoteScript::HEARTBEAT_FILE);
        let bytes = fs::read(path).expect("the script created the heartbeat file before ready");
        bytes.iter().filter(|&&byte| byte == b'\n').count()
    }
}

/// One running call: `sh -c <bootstrap>` with the script on standard input.
struct Call {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    group: Option<ProcessGroup>,
}

impl Call {
    fn start(script: &RemoteScript) -> Self {
        Self::start_in(script, None)
    }

    /// Starts the call in `start_dir`, or in the folder of the test runner.
    fn start_in(script: &RemoteScript, start_dir: Option<&Path>) -> Self {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(BOOTSTRAP_COMMAND)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(dir) = start_dir {
            command.current_dir(dir);
        }
        let mut child = command.spawn().expect("sh runs");
        let mut stdin = child.stdin.take().expect("piped");
        stdin
            .write_all(&script.stdin_prefix())
            .expect("write script");
        let stdout = BufReader::new(child.stdout.take().expect("piped"));
        let group = ProcessGroup::new(&child);
        Self {
            child,
            stdin: Some(stdin),
            stdout,
            group: Some(group),
        }
    }

    fn stdin(&mut self) -> &mut ChildStdin {
        self.stdin.as_mut().expect("stdin is open")
    }

    fn read_line(&mut self) -> String {
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read stdout");
        line
    }

    /// Waits until every holder of standard output has exited, so the long
    /// child is gone too, then returns the exit status of the script. The
    /// group guard disarms only after that, so it cannot hide a child that
    /// outlived the script from the assertions after it.
    fn finish(&mut self) -> (String, ExitStatus) {
        let mut rest = String::new();
        self.stdout.read_to_string(&mut rest).expect("read stdout");
        let status = self.child.wait().expect("wait");
        self.group.take().expect("call is unfinished").disarm();
        (rest, status)
    }
}

/// Starts `script`, whose command prints `first_line` and then runs until
/// it is stopped, and proves that closing standard input stops the call.
fn assert_closing_stdin_stops(script: &RemoteScript, first_line: &str) {
    let mut call = Call::start(script);
    assert_eq!(call.read_line(), "cargo-offload ready\n");
    assert_eq!(call.read_line(), first_line);

    println!("step: close stdin");
    drop(call.stdin.take());
    assert_stopped_by_sigterm(call);
}

#[test]
fn closing_stdin_stops_a_long_child() {
    let fixture = Fixture::new();
    let ticks = fixture.ticks("ticks");
    let script = fixture.script(sh("echo started; exec sleep 1000", &[]), &ticks);
    assert_closing_stdin_stops(&script, "started\n");
}

/// A call whose command echoes each line of the `ping` FIFO back, so the
/// test can prove that the command still runs. The command opens the FIFO
/// once, read and write (Linux): a reopen for each line could see the end
/// of file of the last writer before that writer closed.
struct EchoCall {
    fixture: Fixture,
    call: Call,
    ticks: Ticks,
    ping: PathBuf,
}

/// How the script names its workspace and work folder.
#[derive(Clone, Copy)]
enum Paths {
    /// Absolute paths.
    Absolute,
    /// Paths relative to the start folder of the call, the test root, as a
    /// relative path on the remote host is relative to the home folder.
    Relative,
}

impl EchoCall {
    /// Starts the call; each watchdog tick exits with `tick_exit`.
    fn start(tick_exit: u8) -> Self {
        Self::start_in(tick_exit, Paths::Absolute)
    }

    fn start_in(tick_exit: u8, paths: Paths) -> Self {
        let fixture = Fixture::new();
        let ticks = fixture.ticks_with_exit("ticks", tick_exit);
        let ping = fixture.fifo("ping");
        let command = sh(
            r#"echo started; exec 4<>"$1"; while IFS= read -r line <&4; do echo "$line"; done"#,
            &[ping.as_path()],
        );
        let mut call = match paths {
            Paths::Absolute => Call::start(&fixture.script(command, &ticks)),
            Paths::Relative => {
                let script = RemoteScript::builder(word("work space's"), word("src"), command)
                    .watchdog_tick(ticks.command())
                    .build();
                Call::start_in(&script, Some(&fixture.root))
            }
        };
        assert_eq!(call.read_line(), "cargo-offload ready\n");
        assert_eq!(call.read_line(), "started\n");
        Self {
            fixture,
            call,
            ticks,
            ping,
        }
    }

    /// Waits for tick `tick`, which proves that the watchdog checked the
    /// tick before it, and proves that the command still runs.
    fn reach_tick_while_alive(&mut self, tick: u32) {
        self.ticks.reach(tick);
        let line = format!("alive at tick {tick}");
        write_fifo(&self.ping, &line);
        assert_eq!(self.call.read_line(), format!("{line}\n"));
    }
}

fn assert_stopped_by_sigterm(mut call: Call) {
    println!("step: wait for the end of stdout");
    let (rest, status) = call.finish();
    assert_eq!(rest, "");
    assert_eq!(status.signal(), Some(SIGTERM), "{status}");
}

#[test]
fn watchdog_stops_the_call_after_the_fourth_tick_without_a_heartbeat() {
    let mut echo = EchoCall::start(0);
    for tick in 1..=4 {
        echo.reach_tick_while_alive(tick);
        echo.ticks.pass();
    }
    assert_stopped_by_sigterm(echo.call);
}

/// A tick command that fails counts as a quiet tick and does not end the
/// watchdog under `set -e`.
#[test]
fn failed_ticks_count_as_quiet_ticks() {
    let mut echo = EchoCall::start(3);
    for tick in 1..=4 {
        echo.reach_tick_while_alive(tick);
        echo.ticks.pass();
    }
    assert_stopped_by_sigterm(echo.call);
}

/// Without a heartbeat file the count fails. Each such tick is quiet, so the
/// watchdog still stops the call and does not end under `set -e`.
#[test]
fn watchdog_stops_the_call_when_the_heartbeat_file_is_gone() {
    let mut echo = EchoCall::start(0);
    let heartbeats = echo.fixture.workspace.join(RemoteScript::HEARTBEAT_FILE);
    fs::remove_file(heartbeats).expect("the script created the heartbeat file before ready");
    for tick in 1..=4 {
        echo.reach_tick_while_alive(tick);
        echo.ticks.pass();
    }
    assert_stopped_by_sigterm(echo.call);
}

#[test]
fn heartbeats_keep_the_watchdog_quiet() {
    let mut echo = EchoCall::start(0);
    for beat in 1..=6 {
        echo.call.stdin().write_all(b"\n").expect("heartbeat");
        println!("step: wait until the watcher counted heartbeat {beat}");
        while echo.fixture.heartbeat_count() < usize::try_from(beat).expect("small") {
            thread::yield_now();
        }
        echo.reach_tick_while_alive(beat);
        echo.ticks.pass();
    }
    echo.reach_tick_while_alive(7);
    drop(echo.call.stdin.take());
    assert_stopped_by_sigterm(echo.call);
}

/// A workspace and a work folder relative to the start folder stay valid
/// after the script changes to the work folder: the call reaches `ready`,
/// the watcher counts heartbeats in the workspace, and the watchdog reads
/// that count, so one heartbeat buys one more tick.
#[test]
fn relative_workspace_keeps_the_heartbeat_after_the_cd() {
    let mut echo = EchoCall::start_in(0, Paths::Relative);
    echo.call.stdin().write_all(b"\n").expect("heartbeat");
    println!("step: wait until the watcher counted the heartbeat");
    while echo.fixture.heartbeat_count() < 1 {
        thread::yield_now();
    }
    for tick in 1..=4 {
        echo.reach_tick_while_alive(tick);
        echo.ticks.pass();
    }
    echo.reach_tick_while_alive(5);
    drop(echo.call.stdin.take());
    assert_stopped_by_sigterm(echo.call);
}

/// Whether a process has `marker` in its command line. The tick FIFO path
/// is unique to its test, so it marks the tick processes of that test.
fn process_with_marker_runs(marker: &Path) -> bool {
    let marker = marker.as_os_str().as_bytes();
    let entries = fs::read_dir("/proc").expect("Linux has /proc");
    entries.filter_map(Result::ok).any(|entry| {
        let is_process = entry.file_name().as_bytes().iter().all(u8::is_ascii_digit);
        // A process can exit during the scan; its command line is then gone.
        is_process
            && fs::read(entry.path().join("cmdline"))
                .is_ok_and(|cmdline| cmdline.windows(marker.len()).any(|part| part == marker))
    })
}

#[test]
fn no_tick_outlives_the_call() {
    let fixture = Fixture::new();
    let (ticks, release) = (fixture.ticks("ticks"), fixture.fifo("release"));
    let command = sh(
        r#"echo started; read -r _ <"$1" || exit 1"#,
        &[release.as_path()],
    );
    let mut call = Call::start(&fixture.script(command, &ticks));
    assert_eq!(call.read_line(), "cargo-offload ready\n");
    assert_eq!(call.read_line(), "started\n");

    // The tick now waits for its pass line, which never comes.
    ticks.reach(1);
    assert!(process_with_marker_runs(&ticks.reach), "the tick runs");
    write_fifo(&release, "go");
    let (rest, status) = call.finish();
    assert_eq!((rest.as_str(), status.code()), ("", Some(0)));
    assert!(
        !process_with_marker_runs(&ticks.reach),
        "the tick still runs after the call ended"
    );
}

/// Whether `/proc/locks` shows a process that waits for a lock on the file
/// with inode `inode`. A blocked `flock(2)` call shows as `->`.
fn lock_has_waiter(inode: u64) -> bool {
    let locks = fs::read_to_string("/proc/locks").expect("Linux has /proc/locks");
    let inode = format!(":{inode} ");
    locks
        .lines()
        .any(|line| line.contains("->") && line.contains(&inode))
}

#[test]
fn two_calls_on_one_workspace_serialize() {
    let fixture = Fixture::new();
    let release = fixture.fifo("release");
    let first_script = fixture.script(
        sh(
            r#"echo started; read -r _ <"$1" || exit 1; echo done"#,
            &[release.as_path()],
        ),
        &fixture.ticks("ticks-1"),
    );
    let second_script = fixture.script(sh("echo started", &[]), &fixture.ticks("ticks-2"));

    let mut first = Call::start(&first_script);
    assert_eq!(first.read_line(), "cargo-offload ready\n");
    assert_eq!(first.read_line(), "started\n");

    let mut second = Call::start(&second_script);
    let (line_tx, line_rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        line_tx.send(second.read_line()).expect("receiver waits");
        second
    });

    let lock = fixture.workspace.join(RemoteScript::LOCK_FILE);
    let inode = fs::metadata(&lock)
        .expect("first call created the lock")
        .ino();
    println!("step: wait until the second call waits for the lock");
    while !lock_has_waiter(inode) {
        if let Ok(line) = line_rx.try_recv() {
            panic!("second call passed the lock while the first held it: {line:?}");
        }
        thread::yield_now();
    }

    write_fifo(&release, "go");
    assert_eq!(first.read_line(), "done\n");
    let (rest, status) = first.finish();
    assert_eq!((rest.as_str(), status.code()), ("", Some(0)));

    println!("step: wait for the second call to take the lock");
    assert_eq!(
        line_rx.recv().expect("reader sends"),
        "cargo-offload ready\n"
    );
    let mut second = reader.join().expect("reader thread");
    let (rest, status) = second.finish();
    assert_eq!((rest.as_str(), status.code()), ("started\n", Some(0)));
}

/// A step command that fails unless descriptor 9 is closed, then appends
/// `entry` to `log`.
fn log_entry(log: &Path, entry: &str) -> ScriptCommand {
    sh(r#"test ! -e /dev/fd/9 || exit 9; echo "$2" >>"$1""#, &[log]).arg(word(entry))
}

#[test]
fn steps_run_in_order_around_the_pack_read() {
    let fixture = Fixture::new();
    let ticks = fixture.ticks("ticks");
    let log = fixture.root.join("log");
    let script = fixture
        .builder(sh(r#"echo ran; echo command >>"$1""#, &[log.as_path()]))
        .guard(ScriptStep::command(log_entry(&log, "guard 1")))
        .guard(ScriptStep::command(log_entry(&log, "guard 2")))
        .pack_reader(log_entry(&log, "pack"))
        .after_pack(ScriptStep::command(log_entry(&log, "after 1")))
        .after_pack(ScriptStep::command(sh("echo after-pack output", &[])))
        .after_pack(ScriptStep::command(log_entry(&log, "after 2")))
        .watchdog_tick(ticks.command())
        .build();

    let (output, status) = Call::start(&script).finish();
    assert_eq!(
        (output.as_str(), status.code()),
        ("cargo-offload ready\nran\n", Some(0))
    );
    let log = fs::read_to_string(&log).expect("read log");
    assert_eq!(log, "guard 1\nguard 2\npack\nafter 1\nafter 2\ncommand\n");
}

#[test]
fn a_guard_repair_ends_the_script_before_the_command() {
    let fixture = Fixture::new();
    let log = fixture.root.join("log");
    let script = fixture
        .builder(sh(r#"echo command >>"$1""#, &[log.as_path()]))
        .guard(ScriptStep::command(log_entry(&log, "guard 1")))
        .guard(ScriptStep::repair(Repair::StaleTree))
        .guard(ScriptStep::command(log_entry(&log, "guard 3")))
        .pack_reader(log_entry(&log, "pack"))
        .build();

    let (output, status) = Call::start(&script).finish();
    assert_eq!(
        (output.as_str(), status.code()),
        ("cargo-offload stale tree\n", Some(0))
    );
    assert_eq!(fs::read_to_string(&log).expect("read log"), "guard 1\n");
}

#[test]
fn closing_stdin_stops_a_prefixed_command() {
    let fixture = Fixture::new();
    let ticks = fixture.ticks("ticks");
    let script = fixture
        .builder(sh(r#"echo "$FOO"; exec sleep 1000"#, &[]))
        .command_prefix(ScriptCommand::new(word("env")).arg(word("FOO=from prefix")))
        .watchdog_tick(ticks.command())
        .build();
    assert_closing_stdin_stops(&script, "from prefix\n");
}

/// The command runs without mbx's `OUT_DIR` sharing and without managed
/// targets (D-044, D-045), and with Cargo's colors and progress bar
/// (D-052), also when the prefix, the dev shell, sets all of them
/// otherwise.
#[test]
fn the_command_settings_win_over_the_dev_shell() {
    let fixture = Fixture::new();
    let ticks = fixture.ticks("ticks");
    let script = fixture
        .builder(sh(
            r#"echo "${MBX_SHARE_OUT_DIR-unset} ${MBX_TARGET_VIEWS-unset}"
echo "${CARGO_TERM_COLOR-unset} ${CARGO_TERM_PROGRESS_WHEN-unset} ${CARGO_TERM_PROGRESS_WIDTH-unset}""#,
            &[],
        ))
        .command_prefix(
            ScriptCommand::new(word("env"))
                .arg(word("MBX_SHARE_OUT_DIR=1"))
                .arg(word("MBX_TARGET_VIEWS=1"))
                .arg(word("CARGO_TERM_COLOR=never"))
                .arg(word("CARGO_TERM_PROGRESS_WHEN=never"))
                .arg(word("CARGO_TERM_PROGRESS_WIDTH=7")),
        )
        .watchdog_tick(ticks.command())
        .build();

    let (output, status) = Call::start(&script).finish();

    assert_eq!(
        (output.as_str(), status.code()),
        ("cargo-offload ready\n0 0\nalways always 100\n", Some(0))
    );
}

/// How a script with three cleanups ends.
enum End {
    /// The command runs and exits with 7.
    Command,
    /// The second guard answers a repair before the pack read.
    Repair,
    /// The after-pack step fails with exit code 5.
    FailedStep,
}

/// The single `EXIT` trap runs every cleanup once, the last one first, at
/// every end of the script, also after a cleanup that fails, and the script
/// keeps its exit code. The watcher and the watchdog subshells do not run
/// the cleanups.
#[test]
fn the_exit_trap_runs_every_cleanup_once_in_reverse_order() {
    for end in [End::Command, End::Repair, End::FailedStep] {
        let fixture = Fixture::new();
        let ticks = fixture.ticks("ticks");
        let log = fixture.root.join("log");
        let cleanup = |entry: &str| ScriptCleanup::command(log_entry(&log, entry));
        let second_guard = match end {
            End::Repair => ScriptStep::repair(Repair::StaleTree),
            End::Command | End::FailedStep => ScriptStep::command(log_entry(&log, "guard 2")),
        };
        let after_pack = match end {
            End::FailedStep => ScriptStep::command(sh("exit 5", &[])),
            End::Command | End::Repair => ScriptStep::command(log_entry(&log, "after")),
        };
        let script = fixture
            .builder(sh(r#"echo command >>"$1"; exit 7"#, &[log.as_path()]))
            .guard(ScriptStep::command(log_entry(&log, "guard 1")).with_cleanup(cleanup("clean 1")))
            .guard(second_guard.with_cleanup(ScriptCleanup::command(sh("exit 3", &[]))))
            .after_pack(after_pack.with_cleanup(cleanup("clean 3")))
            .watchdog_tick(ticks.command())
            .build();

        let (output, status) = Call::start(&script).finish();
        let log = fs::read_to_string(&log).expect("read log");
        let (expected_output, expected_log, code) = match end {
            End::Command => (
                "cargo-offload ready\n",
                "guard 1\nguard 2\nafter\ncommand\nclean 3\nclean 1\n",
                7,
            ),
            End::Repair => (
                "cargo-offload stale tree\n",
                "guard 1\nclean 3\nclean 1\n",
                0,
            ),
            End::FailedStep => ("", "guard 1\nguard 2\nclean 3\nclean 1\n", 5),
        };
        assert_eq!(
            (output.as_str(), log.as_str(), status.code()),
            (expected_output, expected_log, Some(code))
        );
    }
}

/// The shells that run the script: `sh` of the host, and dash and busybox
/// sh when the host has them. dash and busybox sh end on a signal without
/// the `EXIT` trap unless the script traps the signal itself.
fn script_shells() -> Vec<Vec<&'static str>> {
    [vec!["sh"], vec!["dash"], vec!["busybox", "sh"]]
        .into_iter()
        .filter(|shell| {
            Command::new(shell[0])
                .args(&shell[1..])
                .args(["-c", "exit 0"])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
        .collect()
}

#[test]
fn dropping_process_group_kills_its_shell_helper() {
    let fixture = Fixture::new();
    let gate = fixture.fifo("gate");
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

/// A `SIGHUP`, `SIGINT`, or `SIGTERM` to the script shell runs every
/// cleanup once, also in a shell such as dash that skips the `EXIT` trap
/// on a signal, and the script then ends by that signal, as without the
/// trap (D-038).
#[test]
fn a_signal_to_the_script_runs_every_cleanup_once_and_ends_it_by_the_signal() {
    let bootstrap = BOOTSTRAP_COMMAND
        .strip_prefix("sh -c '")
        .and_then(|body| body.strip_suffix('\''))
        .expect("the bootstrap runs one single-quoted body with sh -c");
    for shell in script_shells() {
        for (signal, number) in [("HUP", 1), ("INT", 2), ("TERM", SIGTERM)] {
            println!("step: {shell:?} with SIG{signal}");
            let fixture = Fixture::new();
            let ticks = fixture.ticks("ticks");
            let (log, never) = (fixture.root.join("log"), fixture.fifo("never"));
            let cleanup = |entry: &str| ScriptCleanup::command(log_entry(&log, entry));
            let script = fixture
                .builder(sh(
                    r#"echo started; read -r _ <"$1" || exit 1"#,
                    &[never.as_path()],
                ))
                .guard(
                    ScriptStep::command(log_entry(&log, "guard")).with_cleanup(cleanup("clean 1")),
                )
                .after_pack(
                    ScriptStep::command(log_entry(&log, "after")).with_cleanup(cleanup("clean 2")),
                )
                .watchdog_tick(ticks.command())
                .build();
            let mut child = Command::new(shell[0])
                .args(&shell[1..])
                .args(["-c", bootstrap])
                .process_group(0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("shell runs");
            let group = ProcessGroup::new(&child);
            let mut stdin = child.stdin.take().expect("piped");
            stdin
                .write_all(&script.stdin_prefix())
                .expect("write script");
            let mut stdout = BufReader::new(child.stdout.take().expect("piped"));
            let mut lines = String::new();
            for _ in 0..2 {
                stdout.read_line(&mut lines).expect("read stdout");
            }
            assert_eq!(lines, "cargo-offload ready\nstarted\n");

            let status = Command::new("kill")
                .args(["-s", signal, &child.id().to_string()])
                .status()
                .expect("kill runs");
            assert!(status.success());
            let status = child.wait().expect("wait");
            group.disarm();
            assert_eq!(status.signal(), Some(number), "{shell:?}: {status}");
            assert_eq!(
                fs::read_to_string(&log).expect("read log"),
                "guard\nafter\nclean 2\nclean 1\n",
                "{shell:?} with SIG{signal}"
            );
            drop(stdin);
        }
    }
}

/// A fake `flock` first on `PATH`: for the workspace lock it logs `lock`,
/// and with the control file `$FAKE_GC`, which it removes, it first
/// deletes the workspace `$FAKE_WS` with its lock file, as `cargo offload
/// gc` does between the open of the lock file and the lock.
const GC_FLOCK: &str = r#"#!/bin/sh
if [ "$1" = 9 ]; then
  echo lock >>"$FAKE_LOG"
  if [ -e "$FAKE_GC" ]; then rm -f -- "$FAKE_GC"; rm -rf -- "$FAKE_WS"; fi
fi
PATH=${PATH#*:} exec flock "$@"
"#;

/// When gc deletes the workspace between the open of its lock file and the
/// lock, the script creates the folder again and locks the new file, so a
/// later call of the worktree waits for this call.
#[test]
fn a_call_locks_again_when_gc_deleted_its_workspace_before_the_lock() {
    let fixture = Fixture::new();
    let ticks = fixture.ticks("ticks");
    let bin = fixture.root.join("bin");
    fs::create_dir(&bin).expect("bin");
    let flock = bin.join("flock");
    fs::write(&flock, GC_FLOCK).expect("fake flock");
    fs::set_permissions(&flock, fs::Permissions::from_mode(0o755)).expect("chmod");
    let (gc, log) = (fixture.root.join("gc"), fixture.root.join("log"));
    fs::write(&gc, b"").expect("control file");
    let lock = fixture.workspace.join(RemoteScript::LOCK_FILE);
    let script = fixture
        .builder(sh(
            r#"if flock -n "$1" true; then echo free; else echo held; fi"#,
            &[lock.as_path()],
        ))
        .watchdog_tick(ticks.command())
        .build();

    let mut search = bin.into_os_string();
    search.push(":");
    search.push(std::env::var_os("PATH").expect("PATH names the shell tools"));
    let mut child = Command::new("sh")
        .args(["-c", BOOTSTRAP_COMMAND])
        .env("PATH", search)
        .env("FAKE_GC", &gc)
        .env("FAKE_WS", &fixture.workspace)
        .env("FAKE_LOG", &log)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("sh runs");
    let group = ProcessGroup::new(&child);
    let mut stdin = child.stdin.take().expect("piped");
    stdin
        .write_all(&script.stdin_prefix())
        .expect("write script");
    let mut output = String::new();
    child
        .stdout
        .take()
        .expect("piped")
        .read_to_string(&mut output)
        .expect("read stdout");
    let status = child.wait().expect("wait");
    group.disarm();
    drop(stdin);

    assert_eq!(
        (output.as_str(), status.code()),
        ("cargo-offload ready\nheld\n", Some(0))
    );
    assert!(!gc.exists(), "the deletion ran");
    assert_eq!(
        fs::read_to_string(&log).expect("log"),
        "lock\nlock\n",
        "the script locked a second time"
    );
}
