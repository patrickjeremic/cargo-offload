//! Publishes the state of this call in its state file for
//! `cargo offload tui` (D-042).
//!
//! A writer thread owns the file writes, so the call never waits for the
//! file. The parts of the call report their changes to the [`Publisher`];
//! the writer writes a routine change at most every
//! [`PUBLISH_INTERVAL`](offload_core::limits::PUBLISH_INTERVAL), and a
//! phase change and the end at once (D-050). Each write replaces the file
//! atomically. A failed write never fails the call: the publisher prints
//! one warning and stops.

use std::{
    error::Error,
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
    time::Instant,
};

use offload_core::dashboard::{
    CallProcess, CallState, Finished, OutputStream, OutputTail, Phase, PublishAt, Throttle, Urgency,
};

use super::calls::{ProcFs, now_millis, own_process, read_calls};
use crate::local_state::{runtime_dir, write_state_file};

/// What a call is, before it starts.
#[derive(Clone, Debug)]
pub struct CallInfo {
    /// The worktree path.
    pub project: String,
    pub host: String,
    /// The Cargo command words, without `cargo`.
    pub command: Vec<String>,
}

/// The state of this call and its writer thread.
#[derive(Debug)]
pub struct Publisher {
    /// `None` when the call publishes nothing.
    active: Option<Active>,
}

#[derive(Debug)]
struct Active {
    shared: Arc<Shared>,
    writer: Option<JoinHandle<()>>,
}

#[derive(Debug)]
struct Shared {
    live: Mutex<Live>,
    wake: Condvar,
}

/// The state that the writer publishes next.
#[derive(Debug)]
struct Live {
    call: CallState,
    tail: OutputTail,
    /// The start of the current phase, for the speed of its transfer.
    phase_started: Instant,
    /// A change waits for the writer.
    pending: Option<Urgency>,
    /// Whether changes continue or the writer ends after the pending one.
    lifecycle: Lifecycle,
}

#[derive(Debug)]
enum Lifecycle {
    Open,
    Closing,
}

impl Publisher {
    /// Publishes the call `info` in the runtime folder, the folder of the
    /// SSH control sockets. First it removes the files of dead calls and of
    /// calls that finished more than 10 minutes ago, so the folder does not
    /// grow when no dashboard runs. When the folder or the process start
    /// cannot be read, it prints one warning and publishes nothing.
    pub fn start(info: CallInfo) -> Self {
        let started = runtime_dir()
            .map_err(|error| Box::new(error) as Box<dyn Error>)
            .and_then(|(dir, _)| Ok((dir, own_process()?)));
        match started {
            Ok((dir, process)) => {
                let _ = read_calls(&dir, now_millis(), &ProcFs);
                Self::in_dir(&dir, process, info)
            }
            Err(error) => {
                warn(&*error);
                Self::disabled()
            }
        }
    }

    /// A publisher that publishes nothing.
    pub fn disabled() -> Self {
        Self { active: None }
    }

    /// Publishes the call of `process` in `dir`, starting in the phase
    /// [`Phase::Snapshot`].
    pub fn in_dir(dir: &Path, process: CallProcess, info: CallInfo) -> Self {
        let path = dir.join(process.file_name());
        let call = CallState {
            process,
            project: info.project,
            host: info.host,
            command: info.command,
            started: now_millis(),
            phase: Phase::Snapshot,
            output: Vec::new(),
            first_line: 0,
            compiled: 0,
            checked: 0,
            progress: None,
            from_siblings: 0,
            finished: None,
        };
        let shared = Arc::new(Shared {
            live: Mutex::new(Live {
                call,
                tail: OutputTail::default(),
                phase_started: Instant::now(),
                pending: Some(Urgency::Immediate),
                lifecycle: Lifecycle::Open,
            }),
            wake: Condvar::new(),
        });
        let writer = {
            let shared = Arc::clone(&shared);
            thread::spawn(move || write_loop(&shared, &path))
        };
        Self {
            active: Some(Active {
                shared,
                writer: Some(writer),
            }),
        }
    }

    /// Enters `phase`, and publishes it at once.
    pub fn phase(&self, phase: Phase) {
        self.change(Urgency::Immediate, |live| {
            live.call.phase = phase;
            live.phase_started = Instant::now();
        });
    }

    /// Enters `phase` that a phase line of the remote script announced:
    /// the rustup or the toolchain installation of plain mode. The script
    /// prints these lines before the status line `ready`, while the call
    /// is in the upload or in such a phase. Once the call has reached
    /// `build`, a later line changes nothing: it is output of Cargo, or a
    /// line that the copy of standard error read after `ready`.
    pub fn script_phase(&self, phase: Phase) {
        self.change(Urgency::Immediate, |live| {
            if matches!(
                live.call.phase,
                Phase::Upload(_) | Phase::Rustup | Phase::Toolchain
            ) {
                live.call.phase = phase;
                live.phase_started = Instant::now();
            }
        });
    }

    /// Adds `bytes` to the transfer of the current phase.
    pub fn transferred(&self, bytes: u64) {
        self.change(Urgency::Routine, |live| {
            let elapsed = live.phase_started.elapsed();
            if let Some(transfer) = live.call.phase.transfer_mut() {
                transfer.progress(transfer.done.saturating_add(bytes), elapsed);
            }
        });
    }

    /// Sets the bytes done of the transfer of the current phase.
    pub fn transfer_done(&self, done: u64) {
        self.change(Urgency::Routine, |live| {
            let elapsed = live.phase_started.elapsed();
            if let Some(transfer) = live.call.phase.transfer_mut() {
                transfer.progress(done, elapsed);
            }
        });
    }

    /// Records that the target sync copied `bytes` from sibling worktrees
    /// (D-019).
    pub fn copied_from_siblings(&self, bytes: u64) {
        self.change(Urgency::Routine, |live| live.call.from_siblings = bytes);
    }

    /// Adds a chunk of the output of Cargo on `stream`.
    pub fn output(&self, stream: OutputStream, chunk: &[u8]) {
        self.change(Urgency::Routine, |live| live.tail.push(stream, chunk));
    }

    /// Marks the call as finished with `exit_code`, publishes it at once,
    /// and waits for the write.
    pub fn finish(mut self, exit_code: u8) {
        self.change(Urgency::Immediate, |live| {
            live.call.finished = Some(Finished {
                exit_code,
                ended: now_millis(),
            });
            live.lifecycle = Lifecycle::Closing;
        });
        self.close();
    }

    fn change(&self, urgency: Urgency, apply: impl FnOnce(&mut Live)) {
        let Some(active) = &self.active else {
            return;
        };
        let mut live = active.shared.lock();
        apply(&mut live);
        live.pending = Some(match (live.pending, urgency) {
            (Some(Urgency::Immediate), _) | (_, Urgency::Immediate) => Urgency::Immediate,
            (Some(Urgency::Routine) | None, Urgency::Routine) => Urgency::Routine,
        });
        drop(live);
        active.shared.wake.notify_one();
    }

    /// Ends the writer after its pending write.
    fn close(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        active.shared.lock().lifecycle = Lifecycle::Closing;
        active.shared.wake.notify_one();
        if let Some(writer) = active.writer.take() {
            // The writer catches no panic; a panic there printed its
            // message, and the call goes on without the dashboard.
            let _ = writer.join();
        }
    }
}

impl Drop for Publisher {
    /// Also on an error path without [`Publisher::finish`]: the file then
    /// stays as running, and the dashboard removes it once the process is
    /// gone.
    fn drop(&mut self) {
        self.close();
    }
}

impl Shared {
    /// Every change leaves a valid state, so a panic of another holder
    /// does not make the state invalid.
    fn lock(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Writes each pending change when the throttle allows it, until the
/// publisher closes or a write fails.
fn write_loop(shared: &Shared, path: &Path) {
    let clock = Instant::now();
    let mut throttle = Throttle::default();
    let mut live = shared.lock();
    loop {
        let Some(urgency) = live.pending else {
            if matches!(live.lifecycle, Lifecycle::Closing) {
                return;
            }
            live = shared
                .wake
                .wait(live)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        match throttle.decide(clock.elapsed(), urgency) {
            PublishAt::After(wait) => {
                live = shared
                    .wake
                    .wait_timeout(live, wait)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            PublishAt::Now => {
                live.pending = None;
                live.call.compiled = live.tail.compiled();
                live.call.checked = live.tail.checked();
                live.call.progress = live.tail.progress();
                live.call.first_line = live.tail.first_line();
                live.call.output = live.tail.lines();
                let text = live.call.to_json();
                live.call.output = Vec::new();
                drop(live);
                if let Err(error) = write_state_file(path, &text) {
                    warn(&error);
                    return;
                }
                live = shared.lock();
            }
        }
    }
}

/// Prints the one warning of a publisher, with its causes on the same line.
fn warn(error: &dyn Error) {
    let mut line = format!("cargo-offload: `cargo offload tui` cannot show this call: {error}");
    let mut source = error.source();
    while let Some(cause) = source {
        line.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    eprintln!("{line}");
}

#[cfg(test)]
#[path = "publisher_tests.rs"]
mod tests;
