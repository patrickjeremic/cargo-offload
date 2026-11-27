//! Runs one remote script and passes its output through.
//!
//! The runner drives three pipes of one child at once. A feeder thread
//! writes the script, the pack, and later the heartbeat on standard input.
//! The calling thread reads the status line, then copies standard output.
//! Standard error is inherited, so it reaches the user unchanged and at
//! once. Without the feeder thread, a pack larger than the pipe buffer would
//! block while the script waits for the workspace lock.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    io::{self, BufRead, BufReader, ErrorKind, IsTerminal, Read, Write},
    num::NonZeroU16,
    panic,
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
};

use offload_core::{
    RemoteScript, Repair, Status, StatusError, TerminalStyle, limits::HEARTBEAT_INTERVAL,
};

/// The end of a call.
#[derive(Debug)]
pub enum RunOutcome {
    /// The script printed `ready` and ran the command. The status is the
    /// exit status of the transport: for `ssh`, the exit code of Cargo.
    Finished(ExitStatus),
    /// The script needs a repair before the command can run.
    Repair(Repair),
}

/// The terminal style of the local standard error, for
/// [`ScriptBuilder::terminal`](offload_core::ScriptBuilder::terminal).
pub fn local_terminal_style() -> TerminalStyle {
    let stderr = io::stderr();
    if !stderr.is_terminal() {
        return TerminalStyle::Plain;
    }
    let width = rustix::termios::tcgetwinsize(&stderr)
        .ok()
        .and_then(|size| NonZeroU16::new(size.ws_col));
    match width {
        Some(width) => TerminalStyle::ColorAndProgress { width },
        None => TerminalStyle::Color,
    }
}

/// Runs `script` through `transport` and copies the command's standard
/// output to `output`.
///
/// `transport` runs [`BOOTSTRAP_COMMAND`](offload_core::BOOTSTRAP_COMMAND):
/// `ssh ... -- host <bootstrap>` in production, `sh -c <bootstrap>` in
/// tests. `pack` follows the script on standard input. After `ready`, one
/// heartbeat line goes to standard input every
/// [`HEARTBEAT_INTERVAL`](offload_core::limits::HEARTBEAT_INTERVAL) until
/// the transport exits (D-027).
///
/// No signal handler is installed. On Ctrl-C, the local `ssh` and this
/// process stop; standard input of the remote script then closes, and its
/// watcher stops the remote command.
pub fn run(
    mut transport: Command,
    script: &RemoteScript,
    pack: Option<&[u8]>,
    output: &mut impl Write,
) -> Result<RunOutcome, RunError> {
    debug_assert_eq!(
        pack.is_some(),
        script.reads_pack(),
        "the client sends a pack exactly when the script reads one"
    );
    let mut child = transport
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(RunError::Spawn)?;
    let stdin = child.stdin.take().expect("stdin is piped above");
    let stdout = child.stdout.take().expect("stdout is piped above");
    let prefix = script.stdin_prefix();

    thread::scope(|scope| {
        let (ready_tx, ready_rx) = mpsc::channel();
        let feeder = scope.spawn(|| feed(stdin, &prefix, pack, ready_rx));
        // `drive` owns the sender. It drops it when it returns, which stops
        // the heartbeat, also on an error.
        let outcome = drive(&mut child, stdout, output, ready_tx);
        let fed = feeder
            .join()
            .unwrap_or_else(|payload| panic::resume_unwind(payload));
        match (outcome, fed) {
            (Err(error), _) => Err(error),
            // The transport exits without reading all input when the script
            // fails or answers with a repair.
            (Ok(outcome), Err(error)) if error.kind() == ErrorKind::BrokenPipe => Ok(outcome),
            (Ok(_), Err(error)) => Err(RunError::WriteInput(error)),
            (Ok(outcome), Ok(())) => Ok(outcome),
        }
    })
}

/// Writes the script and the pack, waits for `ready`, then writes one
/// heartbeat line each interval until the runner drops the sender. Standard
/// input stays open until then, because its end of file stops the remote
/// command.
fn feed(
    mut stdin: ChildStdin,
    prefix: &[u8],
    pack: Option<&[u8]>,
    ready: Receiver<()>,
) -> io::Result<()> {
    stdin.write_all(prefix)?;
    if let Some(pack) = pack {
        stdin.write_all(pack)?;
    }
    stdin.flush()?;
    if ready.recv().is_err() {
        return Ok(());
    }
    loop {
        match ready.recv_timeout(HEARTBEAT_INTERVAL) {
            Err(RecvTimeoutError::Timeout) => {
                stdin.write_all(b"\n")?;
                stdin.flush()?;
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(()) => {
                debug_assert!(false, "drive sends ready once");
                unreachable!("drive sends ready once");
            }
        }
    }
}

/// Reads the status line, then copies standard output until its end, and
/// waits for the transport.
fn drive(
    child: &mut Child,
    stdout: ChildStdout,
    output: &mut impl Write,
    ready: Sender<()>,
) -> Result<RunOutcome, RunError> {
    let mut stdout = BufReader::new(stdout);
    let mut first_line = Vec::with_capacity(Status::MAX_LINE_LEN);
    let limit = u64::try_from(Status::MAX_LINE_LEN).expect("a status line is short");
    (&mut stdout)
        .take(limit)
        .read_until(b'\n', &mut first_line)
        .map_err(RunError::ReadOutput)?;
    match Status::parse(&first_line) {
        Ok(Status::Ready) => {}
        Ok(Status::Repair(repair)) => {
            drop((stdout, ready));
            child.wait().map_err(RunError::Wait)?;
            return Ok(RunOutcome::Repair(repair));
        }
        Err(error) => {
            if matches!(error, StatusError::Unknown(_)) {
                // A script that broke the protocol must not run on.
                // Killing the local transport closes the session.
                let _ = child.kill();
            }
            drop((stdout, ready));
            let exit = child.wait().map_err(RunError::Wait)?;
            return Err(RunError::Status {
                source: error,
                exit,
            });
        }
    }
    // The feeder is gone only after a write error, which `run` reports.
    let _ = ready.send(());

    loop {
        let chunk = stdout.fill_buf().map_err(RunError::ReadOutput)?;
        if chunk.is_empty() {
            break;
        }
        // Flush each chunk: progress lines end with `\r`, not `\n`.
        output
            .write_all(chunk)
            .and_then(|()| output.flush())
            .map_err(RunError::WriteOutput)?;
        let len = chunk.len();
        stdout.consume(len);
    }
    let status = child.wait().map_err(RunError::Wait)?;
    Ok(RunOutcome::Finished(status))
}

/// A call that failed outside the remote command.
#[derive(Debug)]
pub enum RunError {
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
            Self::Spawn(error)
            | Self::WriteInput(error)
            | Self::ReadOutput(error)
            | Self::WriteOutput(error)
            | Self::Wait(error) => Some(error),
            Self::Status { source, .. } => Some(source),
        }
    }
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
