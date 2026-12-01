//! Runs one remote script and passes its output through.
//!
//! The runner drives three pipes of one child at once. A feeder thread
//! writes the script, the pack, and later the heartbeat on standard input.
//! The calling thread reads the status line, then copies standard output.
//! A third thread copies standard error to the local standard error at
//! once, chunk by chunk. Without the feeder thread, a pack larger than the
//! pipe buffer would block while the script waits for the workspace lock.
//!
//! Remote Cargo always writes colors and its progress bar (D-052). A local
//! stream that is a terminal gets the bytes unchanged; a local stream that
//! is no terminal gets the plain output of [`PlainOutput`].
//!
//! The runner publishes the phases upload and build, the phases that the
//! phase lines of the plain mode steps announce on standard error, the
//! pack bytes written, and both output streams, unchanged, to the
//! dashboard (D-042).
//!
//! A [`CallStop`] stops a running call from another thread.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    io::{self, BufRead, BufReader, ErrorKind, IsTerminal, Read, Write},
    mem,
    num::NonZeroU16,
    os::unix::net::UnixStream,
    panic,
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, Once, PoisonError,
        atomic::{AtomicI32, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
};

use offload_core::{
    PathMethod, PhaseLines, PlainOutput, ProgressWidth, RemoteScript, Repair, ReportMarker, Status,
    StatusError,
    dashboard::{OutputStream, Phase, Transfer},
    limits::HEARTBEAT_INTERVAL,
};
use rustix::process::{Pid, Signal, kill_process};
use signal_hook::{
    consts::SIGINT,
    low_level::{emulate_default_handler, pipe},
};

use crate::dashboard::Publisher;

/// The pack goes to the transport in writes of this size, so the dashboard
/// sees its bytes while they flow. 64 KiB is the default pipe capacity of
/// Linux; the size changes only how often the count grows.
const PACK_WRITE: usize = 64 * 1024;

/// The end of a call.
#[derive(Debug)]
pub enum RunOutcome {
    /// The script printed `ready` and ran the command. `exit` is the exit
    /// status of the transport: for `ssh`, the exit code of Cargo. `paths`
    /// is the path method that `ready` reported, if the script mirrors the
    /// local paths. `report` holds the bytes after the
    /// [report marker](RemoteScript::report_marker), when the script has
    /// one and the marker came; they did not reach the output.
    Finished {
        exit: ExitStatus,
        paths: Option<PathMethod>,
        report: Option<Vec<u8>>,
    },
    /// The script needs a repair before the command can run.
    Repair(Repair),
    /// A [`CallStop`] stopped the call. The output up to the stop has been
    /// passed through.
    Stopped,
}

/// Stops calls from another thread.
///
/// A stop closes standard input of the running call and kills the local
/// transport. For `ssh`, the remote standard input then reaches end of
/// file, and the watcher of the remote script stops the remote command
/// (`docs/transport.md`, section "Terminal"). A stop also applies to every
/// later call that [`run`] starts with the same `CallStop`.
#[derive(Clone, Debug, Default)]
pub struct CallStop {
    state: Arc<Mutex<StopState>>,
}

#[derive(Debug, Default)]
enum StopState {
    /// No call runs, and no stop came.
    #[default]
    Idle,
    /// A call runs. The runner reaps the transport only after it leaves
    /// this state, so `pid` cannot name a reused process ID.
    Running { pid: Pid, feed: Sender<Feed> },
    /// A stop came.
    Stopped,
}

impl CallStop {
    /// Stops the running call, if any, and every later call.
    pub fn stop(&self) {
        let mut state = self.lock();
        if let StopState::Running { pid, feed } = &*state {
            end_call(*pid, feed);
        }
        *state = StopState::Stopped;
    }

    /// Registers the call of the transport `pid`. The guard must end
    /// before the runner reaps the transport.
    fn attach(&self, pid: Pid, feed: Sender<Feed>) -> AttachedCall<'_> {
        let mut state = self.lock();
        if matches!(*state, StopState::Stopped) {
            end_call(pid, &feed);
        } else {
            debug_assert!(
                matches!(*state, StopState::Idle),
                "run attaches one call at a time and detaches it before it returns"
            );
            *state = StopState::Running { pid, feed };
        }
        AttachedCall { stop: self }
    }

    /// Leaves the running state, and tells whether a stop came. Calling it
    /// again changes nothing.
    fn release(&self) -> bool {
        let mut state = self.lock();
        if matches!(*state, StopState::Running { .. }) {
            *state = StopState::Idle;
        }
        matches!(*state, StopState::Stopped)
    }

    /// Every write leaves a valid state, so a panic of another holder does
    /// not make the state invalid.
    fn lock(&self) -> MutexGuard<'_, StopState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Tells the feeder to close standard input, and kills the transport. The
/// feeder can be gone already, and the transport can have exited; it is
/// not reaped yet, so the kill reaches no other process.
fn end_call(pid: Pid, feed: &Sender<Feed>) {
    let _ = feed.send(Feed::Stop);
    let _ = kill_process(pid, Signal::KILL);
}

/// The registration of one running call with its [`CallStop`].
struct AttachedCall<'a> {
    stop: &'a CallStop,
}

impl AttachedCall<'_> {
    /// Ends the registration, which drops the feed sender of the stop, and
    /// tells whether a stop came.
    fn detach(self) -> bool {
        self.stop.release()
    }
}

impl Drop for AttachedCall<'_> {
    /// Also on a panic: the feeder waits until every feed sender is gone.
    fn drop(&mut self) {
        self.stop.release();
    }
}

/// A message to the feeder.
#[derive(Debug)]
enum Feed {
    /// The status line `ready` arrived: start the heartbeat.
    Ready,
    /// Close standard input.
    Stop,
}

/// The width of Cargo's progress bar, for
/// [`ScriptBuilder::progress_width`](offload_core::ScriptBuilder::progress_width):
/// the width of the local standard error when it is a terminal that
/// reports one, else [`ProgressWidth::WITHOUT_TERMINAL`].
pub fn local_progress_width() -> ProgressWidth {
    let stderr = io::stderr();
    if !stderr.is_terminal() {
        return ProgressWidth::WITHOUT_TERMINAL;
    }
    rustix::termios::tcgetwinsize(&stderr)
        .ok()
        .and_then(|size| NonZeroU16::new(size.ws_col))
        .map_or(ProgressWidth::WITHOUT_TERMINAL, ProgressWidth::new)
}

/// What a local output stream is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalStream {
    /// A terminal: it gets Cargo's colors and progress bar unchanged.
    Terminal,
    /// No terminal, as for an agent or a script: it gets the plain output.
    Plain,
}

impl LocalStream {
    fn of(stream: &impl IsTerminal) -> Self {
        if stream.is_terminal() {
            Self::Terminal
        } else {
            Self::Plain
        }
    }
}

/// What the local standard output and standard error are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalStreams {
    pub stdout: LocalStream,
    pub stderr: LocalStream,
}

impl LocalStreams {
    /// Both streams are terminals.
    #[cfg(test)]
    pub const TERMINALS: Self = Self {
        stdout: LocalStream::Terminal,
        stderr: LocalStream::Terminal,
    };

    /// The streams of this process.
    pub fn detect() -> Self {
        Self {
            stdout: LocalStream::of(&io::stdout()),
            stderr: LocalStream::of(&io::stderr()),
        }
    }
}

/// The copy of one output stream of the call to its local stream.
enum LocalCopy {
    /// The bytes pass unchanged.
    Terminal,
    /// The plain bytes of each chunk go out; `plain` is the buffer for
    /// them.
    Plain { filter: PlainOutput, plain: Vec<u8> },
}

impl LocalCopy {
    fn new(stream: LocalStream) -> Self {
        match stream {
            LocalStream::Terminal => Self::Terminal,
            LocalStream::Plain => Self::Plain {
                filter: PlainOutput::default(),
                plain: Vec::new(),
            },
        }
    }

    fn write(&mut self, chunk: &[u8], local: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Terminal => local.write_all(chunk),
            Self::Plain { filter, plain } => {
                plain.clear();
                filter.push(chunk, plain);
                local.write_all(plain)
            }
        }
    }

    /// Writes what waited for the end of the stream.
    fn finish(&mut self, local: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Terminal => Ok(()),
            Self::Plain { filter, plain } => {
                plain.clear();
                filter.finish(plain);
                local.write_all(plain)
            }
        }
    }
}

// One process-wide monitor stops every live call. The handler only writes to
// its self-pipe; the monitor takes locks and the ordinary copy paths flush.
static SIGINT_ONCE: Once = Once::new();
static SIGINT_INIT_ERROR: AtomicI32 = AtomicI32::new(0);
static NEXT_CALL: AtomicUsize = AtomicUsize::new(1);
static CALLS: Mutex<CallRegistry> = Mutex::new(CallRegistry::new());

struct CallRegistry {
    by_id: Vec<(usize, CallStop)>,
    interrupted: bool,
}

impl CallRegistry {
    const fn new() -> Self {
        Self {
            by_id: Vec::new(),
            interrupted: false,
        }
    }
}

fn calls() -> MutexGuard<'static, CallRegistry> {
    CALLS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Restores the default disposition and re-raises SIGINT when no call has
/// output left to flush.
fn reinterrupt() {
    emulate_default_handler(SIGINT).expect("SIGINT has a default handler");
}

fn install_signal_handler() -> io::Result<()> {
    SIGINT_ONCE.call_once(|| {
        let setup = (|| {
            let (read, write) = UnixStream::pair()?;
            pipe::register(SIGINT, write)?;
            Ok::<_, io::Error>(read)
        })();
        match setup {
            Ok(read) => {
                thread::spawn(|| stop_on_sigint(read));
            }
            Err(error) => {
                SIGINT_INIT_ERROR.store(error.raw_os_error().unwrap_or_default(), Ordering::SeqCst);
            }
        }
    });
    let error = SIGINT_INIT_ERROR.load(Ordering::SeqCst);
    if error == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(error))
    }
}

/// Registers one live call. Its drop removes the registration after both of
/// the call's output streams have finished.
struct SigintGuard {
    id: usize,
}

impl SigintGuard {
    fn install(stop: &CallStop) -> io::Result<Self> {
        install_signal_handler()?;
        let id = NEXT_CALL.fetch_add(1, Ordering::Relaxed);
        let interrupted = {
            let mut calls = calls();
            calls.by_id.push((id, stop.clone()));
            calls.interrupted
        };
        if interrupted {
            stop.stop();
        }
        Ok(Self { id })
    }
}

impl Drop for SigintGuard {
    fn drop(&mut self) {
        let mut calls = calls();
        calls.by_id.retain(|(id, _)| *id != self.id);
        if calls.interrupted && calls.by_id.is_empty() {
            // Keep the registry locked so no new call can register between
            // the empty check and the signal that ends the process.
            reinterrupt();
        }
    }
}

/// Stops every registered call through `CallStop`, which closes standard
/// input and kills the transport, then lets the copy paths finish.
fn stop_on_sigint(mut read: UnixStream) {
    let mut byte = [0];
    loop {
        match read.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                let mut calls = calls();
                calls.interrupted = true;
                for (_, stop) in &calls.by_id {
                    stop.stop();
                }
                if calls.by_id.is_empty() {
                    // As in SigintGuard::drop, registration cannot race the
                    // empty check with the final signal while this lock is held.
                    reinterrupt();
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

/// Runs `script` through `transport` and copies the command's standard
/// output to `output`, and its standard error to the local standard error,
/// each unchanged or plain as `streams` says.
///
/// `transport` runs [`BOOTSTRAP_COMMAND`](offload_core::BOOTSTRAP_COMMAND):
/// `ssh ... -- host <bootstrap>` in production, `sh -c <bootstrap>` in
/// tests. `pack` follows the script on standard input. After `ready`, one
/// heartbeat line goes to standard input every
/// [`HEARTBEAT_INTERVAL`](offload_core::limits::HEARTBEAT_INTERVAL) until
/// the transport exits (D-027). `publisher` hears of the upload of the
/// pack, of `ready`, and of both output streams.
///
/// On Ctrl-C, a handler writes to a self-pipe; its monitor calls `stop`,
/// which closes standard input and kills the local transport. Both copy
/// paths then finish normally, including held plain lines, before the
/// restored SIGINT disposition ends this process. The remote script's
/// watcher stops the remote command. `stop`
/// stops the call from another thread without raising SIGINT; the call then
/// ends with [`RunOutcome::Stopped`].
pub fn run(
    mut transport: Command,
    script: &RemoteScript,
    pack: Option<&[u8]>,
    output: &mut CallOutput<'_, impl Write>,
    stop: &CallStop,
) -> Result<RunOutcome, RunError> {
    let _sigint = SigintGuard::install(stop).map_err(RunError::SignalSetup)?;
    let publisher = output.publisher;
    let streams = output.streams;
    debug_assert_eq!(
        pack.is_some(),
        script.reads_pack(),
        "the client sends a pack exactly when the script reads one"
    );
    let pack_len = pack.map_or(0, <[u8]>::len);
    publisher.phase(Phase::Upload(Transfer::new(Some(
        u64::try_from(pack_len).unwrap_or(u64::MAX),
    ))));
    let mut child = transport
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(RunError::Spawn)?;
    let stdin = child.stdin.take().expect("stdin is piped above");
    let stdout = child.stdout.take().expect("stdout is piped above");
    let stderr = child.stderr.take().expect("stderr is piped above");
    let prefix = script.stdin_prefix();
    let (feed_tx, feed_rx) = mpsc::channel();
    let attached = stop.attach(Pid::from_child(&child), feed_tx.clone());

    // The scope also waits for the copy of standard error, which ends when
    // the transport and its children have closed it.
    thread::scope(|scope| {
        scope.spawn(|| {
            pass_stderr(
                stderr,
                io::stderr(),
                LocalCopy::new(streams.stderr),
                publisher,
            );
        });
        let feeder = scope.spawn(|| feed(stdin, &prefix, pack, feed_rx, publisher));
        // `drive` owns `feed_tx` and drops it when it returns; `detach`
        // drops the clone of the stop. The feeder then sees the end of the
        // channel, which stops the heartbeat, also on an error.
        let mut published = PublishedStdout {
            output: &mut *output.output,
            publisher,
            copy: LocalCopy::new(streams.stdout),
        };
        let driven = drive(
            &mut child,
            stdout,
            &mut published,
            script.report_marker(),
            feed_tx,
        );
        let stopped = attached.detach();
        let fed = feeder
            .join()
            .unwrap_or_else(|payload| panic::resume_unwind(payload));
        if stopped {
            // The stop killed the transport, so the wait returns at once.
            child.wait().map_err(RunError::Wait)?;
            return Ok(RunOutcome::Stopped);
        }
        let driven = driven?;
        let exit = child.wait().map_err(RunError::Wait)?;
        let outcome = match driven {
            Driven::Ran { paths, report } => RunOutcome::Finished {
                exit,
                paths,
                report,
            },
            Driven::Repair(repair) => RunOutcome::Repair(repair),
            Driven::NoStatus(source) => return Err(RunError::Status { source, exit }),
        };
        match fed {
            // The transport exits without reading all input when the script
            // fails or answers with a repair.
            Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(outcome),
            Err(error) => Err(RunError::WriteInput(error)),
            Ok(()) => Ok(outcome),
        }
    })
}

/// Copies standard error of the transport to `local`, one flushed chunk at
/// a time, and to the dashboard, with the phases of its phase lines. After
/// a failed local write, it goes on reading without writing, so the
/// transport never blocks on a full pipe.
fn pass_stderr(stderr: ChildStderr, local: impl Write, mut copy: LocalCopy, publisher: &Publisher) {
    let mut remote = BufReader::new(stderr);
    let mut local = Some(local);
    let mut phases = PhaseLines::default();
    loop {
        let chunk = match remote.fill_buf() {
            Ok([]) => break,
            Ok(chunk) => chunk,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if let Some(writer) = &mut local
            && copy
                .write(chunk, writer)
                .and_then(|()| writer.flush())
                .is_err()
        {
            local = None;
        }
        publisher.output(OutputStream::Stderr, chunk);
        phases.push(chunk, |phase| publisher.script_phase(phase));
        let len = chunk.len();
        remote.consume(len);
    }
    if let Some(writer) = &mut local {
        let _ = copy.finish(writer).and_then(|()| writer.flush());
    }
}

/// Where the output of a call goes: standard output to `output`, standard
/// error to the local standard error, each as `streams` says, and both to
/// the dashboard through `publisher`.
pub struct CallOutput<'a, W> {
    pub output: &'a mut W,
    pub publisher: &'a Publisher,
    pub streams: LocalStreams,
}

/// Standard output of one call on its way to the local standard output and
/// to the dashboard, which gets the bytes unchanged.
struct PublishedStdout<'a, W> {
    output: &'a mut W,
    publisher: &'a Publisher,
    copy: LocalCopy,
}

impl<W: Write> Write for PublishedStdout<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.copy.write(bytes, self.output)?;
        self.publisher.output(OutputStream::Stdout, bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

/// Writes the script and the pack, waits for `ready`, then writes one
/// heartbeat line each interval until a stop or until every sender is gone.
/// Standard input stays open until then, because its end of file stops the
/// remote command.
fn feed(
    mut stdin: ChildStdin,
    prefix: &[u8],
    pack: Option<&[u8]>,
    events: Receiver<Feed>,
    publisher: &Publisher,
) -> io::Result<()> {
    stdin.write_all(prefix)?;
    for part in pack.unwrap_or_default().chunks(PACK_WRITE) {
        stdin.write_all(part)?;
        publisher.transferred(u64::try_from(part.len()).unwrap_or(u64::MAX));
    }
    stdin.flush()?;
    match events.recv() {
        Ok(Feed::Ready) => {}
        Ok(Feed::Stop) | Err(_) => return Ok(()),
    }
    loop {
        match events.recv_timeout(HEARTBEAT_INTERVAL) {
            Err(RecvTimeoutError::Timeout) => {
                stdin.write_all(b"\n")?;
                stdin.flush()?;
            }
            Ok(Feed::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(Feed::Ready) => {
                debug_assert!(false, "drive sends ready once");
                unreachable!("drive sends ready once");
            }
        }
    }
}

/// How far the script came, as standard output shows it.
enum Driven {
    /// `ready` with its path method, then the command ran until its
    /// standard output ended. `report` is the target report after the
    /// marker, if it came.
    Ran {
        paths: Option<PathMethod>,
        report: Option<Vec<u8>>,
    },
    /// A repair status line.
    Repair(Repair),
    /// No status line.
    NoStatus(StatusError),
}

/// Reads the status line, then copies standard output until its end. The
/// caller waits for the transport after it detached the call from its stop.
fn drive(
    child: &mut Child,
    stdout: ChildStdout,
    output: &mut PublishedStdout<'_, impl Write>,
    marker: Option<&ReportMarker>,
    feed: Sender<Feed>,
) -> Result<Driven, RunError> {
    let mut stdout = BufReader::new(stdout);
    let mut first_line = Vec::with_capacity(Status::MAX_LINE_LEN);
    let limit = u64::try_from(Status::MAX_LINE_LEN).expect("a status line is short");
    (&mut stdout)
        .take(limit)
        .read_until(b'\n', &mut first_line)
        .map_err(RunError::ReadOutput)?;
    let paths = match Status::parse(&first_line) {
        Ok(Status::Ready(paths)) => paths,
        Ok(Status::Repair(repair)) => return Ok(Driven::Repair(repair)),
        Err(error) => {
            if matches!(error, StatusError::Unknown(_)) {
                // A script that broke the protocol must not run on.
                // Killing the local transport closes the session.
                let _ = child.kill();
            }
            return Ok(Driven::NoStatus(error));
        }
    };
    // The feeder is gone only after a write error, which `run` reports.
    let _ = feed.send(Feed::Ready);
    output.publisher.phase(Phase::Build);

    let mut split = ReportSplit::new(marker.map(ReportMarker::as_bytes));
    loop {
        let chunk = stdout.fill_buf().map_err(RunError::ReadOutput)?;
        if chunk.is_empty() {
            break;
        }
        // Flush each chunk: progress lines end with `\r`, not `\n`.
        split
            .push(chunk, output)
            .and_then(|()| output.flush())
            .map_err(RunError::WriteOutput)?;
        let len = chunk.len();
        stdout.consume(len);
    }
    let report = split
        .finish(output)
        .and_then(|report| output.copy.finish(output.output).map(|()| report))
        .and_then(|report| output.flush().map(|()| report))
        .map_err(RunError::WriteOutput)?;
    Ok(Driven::Ran { paths, report })
}

/// Passes the output of the command through and keeps the target report
/// that follows the marker out of it.
///
/// The bytes at the end of a chunk that can be the start of the marker
/// wait for the next chunk. The marker starts with an ASCII record
/// separator, which Cargo does not print, so in practice nothing waits.
struct ReportSplit<'a> {
    marker: Option<&'a [u8]>,
    state: SplitState,
}

enum SplitState {
    /// Before the marker: the bytes that can start it.
    Output { pending: Vec<u8> },
    /// After the marker: the report so far.
    Report(Vec<u8>),
}

impl<'a> ReportSplit<'a> {
    fn new(marker: Option<&'a [u8]>) -> Self {
        debug_assert!(
            marker.is_none_or(|marker| !marker.is_empty()),
            "ReportMarker starts with a fixed text"
        );
        Self {
            marker,
            state: SplitState::Output {
                pending: Vec::new(),
            },
        }
    }

    /// Writes the output part of `chunk` to `output`.
    fn push(&mut self, chunk: &[u8], output: &mut impl Write) -> io::Result<()> {
        let Some(marker) = self.marker else {
            return output.write_all(chunk);
        };
        let pending = match &mut self.state {
            SplitState::Report(report) => {
                report.extend_from_slice(chunk);
                return Ok(());
            }
            SplitState::Output { pending } => pending,
        };
        // Only bytes that can start the marker wait, so `pending` is
        // shorter than the marker and the common chunk is not copied.
        let joined;
        let bytes = if pending.is_empty() {
            chunk
        } else {
            pending.extend_from_slice(chunk);
            joined = mem::take(pending);
            &joined
        };
        for (start, _) in bytes
            .iter()
            .enumerate()
            .filter(|&(_, &byte)| byte == marker[0])
        {
            let rest = &bytes[start..];
            if rest.starts_with(marker) {
                output.write_all(&bytes[..start])?;
                self.state = SplitState::Report(rest[marker.len()..].to_vec());
                return Ok(());
            }
            if marker.starts_with(rest) {
                output.write_all(&bytes[..start])?;
                *pending = rest.to_vec();
                return Ok(());
            }
        }
        output.write_all(bytes)
    }

    /// Writes the bytes that waited, and returns the report, if the marker
    /// came.
    fn finish(self, output: &mut impl Write) -> io::Result<Option<Vec<u8>>> {
        match self.state {
            SplitState::Output { pending } => {
                output.write_all(&pending)?;
                Ok(None)
            }
            SplitState::Report(report) => Ok(Some(report)),
        }
    }
}

/// A call that failed outside the remote command.
#[derive(Debug)]
pub enum RunError {
    /// The SIGINT self-pipe could not be prepared.
    SignalSetup(io::Error),
    /// The transport did not start.
    Spawn(io::Error),
    /// Writing the script, the pack, or a heartbeat failed.
    WriteInput(io::Error),
    /// Reading the output of the transport failed.
    ReadOutput(io::Error),
    /// Copying the output to the local standard output failed.
    WriteOutput(io::Error),
    /// Waiting for the transport failed.
    Wait(io::Error),
    /// The first line was no status line. `exit` is the exit status of the
    /// transport; `ssh` exits with 255 when the connection fails.
    Status {
        source: StatusError,
        exit: ExitStatus,
    },
}

impl Display for RunError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::SignalSetup(_) => f.write_str("cannot prepare SIGINT handling"),
            Self::Spawn(_) => f.write_str("cannot start the remote call"),
            Self::WriteInput(_) => f.write_str("cannot write to the remote call"),
            Self::ReadOutput(_) => f.write_str("cannot read the output of the remote call"),
            Self::WriteOutput(_) => f.write_str("cannot write the output of the remote call"),
            Self::Wait(_) => f.write_str("cannot wait for the remote call"),
            Self::Status { exit, .. } => write!(f, "the remote call failed ({exit})"),
        }
    }
}

impl Error for RunError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::SignalSetup(error)
            | Self::Spawn(error)
            | Self::WriteInput(error)
            | Self::ReadOutput(error)
            | Self::WriteOutput(error)
            | Self::Wait(error) => Some(error),
            Self::Status { source, .. } => Some(source),
        }
    }
}

/// Kills the process group of a shell helper when its test ends.
#[cfg(test)]
pub(crate) struct ProcessGroup(u32);

#[cfg(test)]
impl ProcessGroup {
    pub(crate) fn new(child: &Child) -> Self {
        Self(child.id())
    }

    /// Keeps the guard from signalling a process group ID that the system
    /// can reuse after the helper and all its children have exited.
    pub(crate) fn disarm(mut self) {
        self.0 = 0;
    }
}

#[cfg(test)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if self.0 == 0 {
            return;
        }
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", self.0)])
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
