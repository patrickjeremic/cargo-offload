//! The state of one Cargo call, as the call publishes it in its state
//! file, and the rule that decides how long the dashboard keeps the file.
//!
//! See `docs/architecture.md`, section "Dashboard". The file holds one JSON
//! object:
//!
//! ```json
//! {
//!   "version": 4,
//!   "pid": 4242,
//!   "process_start": 987654,
//!   "project": "/home/user/project",
//!   "host": "builder",
//!   "command": ["build", "--release"],
//!   "started": 1764500000000,
//!   "phase": "upload",
//!   "transfer": { "done": 65536, "total": 200000, "speed": 1048576 },
//!   "output": ["   Compiling app v0.1.0"],
//!   "first_line": 0,
//!   "compiled": 58,
//!   "checked": 0,
//!   "progress": { "done": 61, "total": 140 },
//!   "from_siblings": 0,
//!   "finished": { "exit_code": 0, "ended": 1764500042000 }
//! }
//! ```
//!
//! `transfer`, `progress`, and `finished` are `null` when absent. Times are
//! milliseconds since the Unix epoch, `speed` is bytes per second.
//! `first_line` is the number of output lines before the first line of
//! `output`, since the start of the call. `compiled` and `checked` count
//! all `Compiling` and `Checking` lines of Cargo so far, also those that
//! left `output`. `progress` is the `n/total` of Cargo's latest progress
//! line. `from_siblings` counts the bytes that the target sync copied
//! from sibling worktrees (D-019).

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    time::Duration,
};

use serde_json::{Map, Value, json};

use crate::limits::FINISHED_VISIBLE;

/// Version of the state file format. A reader skips a file of another
/// version. Version 2 added `first_line`, `compiled`, and `checked`;
/// version 3 added `progress`; version 4 added `from_siblings` and the
/// phase `local copy`.
pub const STATE_VERSION: u64 = 4;

const FILE_PREFIX: &str = "call-";
const FILE_SUFFIX: &str = ".json";

/// Milliseconds since the Unix epoch, from the wall clock of this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnixMillis(u64);

impl UnixMillis {
    #[inline]
    pub const fn new(millis: u64) -> Self {
        Self(millis)
    }

    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The time from `earlier` to `self`; zero when the wall clock went
    /// back in between.
    #[inline]
    pub fn since(self, earlier: Self) -> Duration {
        Duration::from_millis(self.0.saturating_sub(earlier.0))
    }
}

/// The start time of a process as the kernel reports it, for example the
/// start in clock ticks since boot from `/proc/<pid>/stat` on Linux. With
/// the process ID, it names one process: a reused process ID has another
/// start time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessStart(u64);

impl ProcessStart {
    #[inline]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

/// The local process of a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallProcess {
    pub pid: u32,
    pub start: ProcessStart,
}

impl CallProcess {
    /// The name of the state file of this call: `call-<pid>-<start>.json`.
    /// One process runs one call, so the name is unique for each call.
    pub fn file_name(&self) -> String {
        format!("{FILE_PREFIX}{}-{}{FILE_SUFFIX}", self.pid, self.start.0)
    }

    /// The process that `name` names, when `name` has the form of
    /// [`Self::file_name`]. Temporary files and the SSH control sockets in
    /// the same folder do not.
    pub fn from_file_name(name: &str) -> Option<Self> {
        let middle = name.strip_prefix(FILE_PREFIX)?.strip_suffix(FILE_SUFFIX)?;
        let (pid, start) = middle.split_once('-')?;
        let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if !digits(pid) || !digits(start) {
            return None;
        }
        Some(Self {
            pid: pid.parse().ok()?,
            start: ProcessStart(start.parse().ok()?),
        })
    }

    /// Tells whether the dashboard removes a state file of this process
    /// that it cannot read, for example of another format version, when
    /// the process has the start `running`, or is gone (`None`), and the
    /// file last changed at `modified`.
    ///
    /// The file goes when its process is gone or its process ID names
    /// another process, and it is older than [`FINISHED_VISIBLE`], so
    /// that the dashboard of its own version can show it as long as a
    /// readable file would stay.
    pub fn unreadable_file_is_stale(
        &self,
        modified: UnixMillis,
        now: UnixMillis,
        running: Option<ProcessStart>,
    ) -> bool {
        running != Some(self.start) && now.since(modified) > FINISHED_VISIBLE
    }
}

/// The `n/total` of Cargo's progress line: `done` of `total` units built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildProgress {
    pub done: u64,
    pub total: u64,
}

/// The bytes of one transfer: the source upload or the target sync.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Transfer {
    /// Bytes done so far.
    pub done: u64,
    /// All bytes of the transfer, when the call knows them.
    pub total: Option<u64>,
    /// Mean bytes per second since the start of the transfer.
    pub speed: u64,
}

impl Transfer {
    /// A transfer that has not started, of `total` bytes when known.
    #[inline]
    pub const fn new(total: Option<u64>) -> Self {
        Self {
            done: 0,
            total,
            speed: 0,
        }
    }

    /// Tells whether bytes can still flow: the total is unknown or not
    /// reached.
    #[inline]
    pub fn is_open(&self) -> bool {
        self.total.is_none_or(|total| self.done < total)
    }

    /// Records `done` bytes after `elapsed` since the start of the
    /// transfer, with the mean speed over that time. The mean needs no
    /// window, so a speed reading needs no limit of its own.
    pub fn progress(&mut self, done: u64, elapsed: Duration) {
        self.done = done;
        // No time passed yet: no speed.
        self.speed = (u128::from(done) * 1000)
            .checked_div(elapsed.as_millis())
            .map_or(0, |speed| u64::try_from(speed).unwrap_or(u64::MAX));
    }

    /// The done part of the total, from 0 to 1, when the total is known.
    pub fn ratio(&self) -> Option<f64> {
        let total = self.total?;
        if total == 0 {
            return Some(1.0);
        }
        // Precision loss above 2^53 bytes does not matter for a bar.
        #[allow(clippy::cast_precision_loss)]
        Some((self.done as f64 / total as f64).clamp(0.0, 1.0))
    }
}

/// Which way the bytes of a phase flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

/// What a call is doing. The list is open: a reader shows the name of a
/// phase it does not know.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The snapshot of the work tree and its pack, while the dev shell is
    /// evaluated.
    Snapshot,
    /// The dev shell recipe goes to the remote host.
    DevShell,
    /// The script and the pack go to the remote host, which then applies
    /// the pack and prepares the call.
    Upload(Transfer),
    /// Plain mode: the remote host installs rustup, after a yes of the
    /// user (D-012); also while the client asks.
    Rustup,
    /// Plain mode: the remote host installs the toolchain of the project.
    Toolchain,
    /// Cargo runs on the remote host.
    Build,
    /// Before the target sync: files whose content a sibling worktree of
    /// the same repository holds are copied from there (D-019). The bytes
    /// stay on this machine, so they move in no direction.
    LocalCopy(Transfer),
    /// The remote target folder syncs into the local one.
    TargetSync(Transfer),
    /// A phase of a newer version of the tool.
    Other {
        name: String,
        transfer: Option<Transfer>,
    },
}

impl Phase {
    /// The name in the state file and on the screen.
    pub fn name(&self) -> &str {
        match self {
            Self::Snapshot => "snapshot",
            Self::DevShell => "dev shell",
            Self::Upload(_) => "upload",
            Self::Rustup => "rustup",
            Self::Toolchain => "toolchain",
            Self::Build => "build",
            Self::LocalCopy(_) => "local copy",
            Self::TargetSync(_) => "target sync",
            Self::Other { name, .. } => name,
        }
    }

    #[inline]
    pub fn transfer(&self) -> Option<&Transfer> {
        match self {
            Self::Upload(transfer) | Self::LocalCopy(transfer) | Self::TargetSync(transfer) => {
                Some(transfer)
            }
            Self::Other { transfer, .. } => transfer.as_ref(),
            Self::Snapshot | Self::DevShell | Self::Rustup | Self::Toolchain | Self::Build => None,
        }
    }

    #[inline]
    pub fn transfer_mut(&mut self) -> Option<&mut Transfer> {
        match self {
            Self::Upload(transfer) | Self::LocalCopy(transfer) | Self::TargetSync(transfer) => {
                Some(transfer)
            }
            Self::Other { transfer, .. } => transfer.as_mut(),
            Self::Snapshot | Self::DevShell | Self::Rustup | Self::Toolchain | Self::Build => None,
        }
    }

    /// The direction of the bytes of this phase, when it moves bytes
    /// between the machines.
    pub fn direction(&self) -> Option<Direction> {
        match self {
            Self::Upload(_) => Some(Direction::Up),
            Self::TargetSync(_) => Some(Direction::Down),
            Self::Snapshot
            | Self::DevShell
            | Self::Rustup
            | Self::Toolchain
            | Self::Build
            | Self::LocalCopy(_)
            | Self::Other { .. } => None,
        }
    }

    fn from_parts(name: &str, transfer: Option<Transfer>) -> Self {
        match name {
            "snapshot" => Self::Snapshot,
            "dev shell" => Self::DevShell,
            "upload" => Self::Upload(transfer.unwrap_or_default()),
            "rustup" => Self::Rustup,
            "toolchain" => Self::Toolchain,
            "build" => Self::Build,
            "local copy" => Self::LocalCopy(transfer.unwrap_or_default()),
            "target sync" => Self::TargetSync(transfer.unwrap_or_default()),
            other => Self::Other {
                name: other.to_owned(),
                transfer,
            },
        }
    }
}

/// The end of a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finished {
    /// The exit code of `cargo offload`.
    pub exit_code: u8,
    pub ended: UnixMillis,
}

/// What the dashboard does with a state file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    /// Show the call.
    Show,
    /// The call finished more than [`FINISHED_VISIBLE`] ago: remove the
    /// file.
    Expired,
    /// The process of a running call is gone, or its process ID now names
    /// another process: remove the file.
    Dead,
}

/// The published state of one call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallState {
    pub process: CallProcess,
    /// The worktree path.
    pub project: String,
    pub host: String,
    /// The Cargo command words, without `cargo`.
    pub command: Vec<String>,
    pub started: UnixMillis,
    /// The current phase; after the end, the last one.
    pub phase: Phase,
    /// The last lines of Cargo output, oldest first.
    pub output: Vec<String>,
    /// The number of output lines before `output[0]` since the start of
    /// the call, so a reader holds its place while lines leave the tail.
    pub first_line: u64,
    /// The number of `Compiling` lines of Cargo so far (D-052).
    pub compiled: u64,
    /// The number of `Checking` lines of Cargo so far (D-052).
    pub checked: u64,
    /// The `n/total` of Cargo's latest progress line, if one came (D-052).
    pub progress: Option<BuildProgress>,
    /// The bytes that the target sync copied from sibling worktrees
    /// instead of the remote host (D-019).
    pub from_siblings: u64,
    pub finished: Option<Finished>,
}

impl CallState {
    /// Decides what the dashboard does with this state at `now`, when the
    /// process of the call has the start `running`, or is gone (`None`).
    ///
    /// A finished call stays for [`FINISHED_VISIBLE`] whatever its process
    /// does, because the process ends right after it finishes.
    pub fn retention(&self, now: UnixMillis, running: Option<ProcessStart>) -> Retention {
        match self.finished {
            Some(finished) if now.since(finished.ended) > FINISHED_VISIBLE => Retention::Expired,
            Some(_) => Retention::Show,
            None if running == Some(self.process.start) => Retention::Show,
            None => Retention::Dead,
        }
    }

    /// The text of the state file.
    pub fn to_json(&self) -> String {
        let transfer = self.phase.transfer().map(|transfer| {
            json!({
                "done": transfer.done,
                "total": transfer.total,
                "speed": transfer.speed,
            })
        });
        let finished = self.finished.map(|finished| {
            json!({
                "exit_code": finished.exit_code,
                "ended": finished.ended.0,
            })
        });
        let progress = self.progress.map(|progress| {
            json!({
                "done": progress.done,
                "total": progress.total,
            })
        });
        json!({
            "version": STATE_VERSION,
            "pid": self.process.pid,
            "process_start": self.process.start.0,
            "project": self.project,
            "host": self.host,
            "command": self.command,
            "started": self.started.0,
            "phase": self.phase.name(),
            "transfer": transfer,
            "output": self.output,
            "first_line": self.first_line,
            "compiled": self.compiled,
            "checked": self.checked,
            "progress": progress,
            "from_siblings": self.from_siblings,
            "finished": finished,
        })
        .to_string()
    }

    /// Reads the text of a state file.
    pub fn parse(text: &str) -> Result<Self, StateFileError> {
        let value: Value = serde_json::from_str(text).map_err(StateFileError::Json)?;
        let object = value
            .as_object()
            .ok_or(StateFileError::Field("the object"))?;
        let version = number(object, "version")?;
        if version != STATE_VERSION {
            return Err(StateFileError::Version(version));
        }
        let transfer = match object.get("transfer") {
            None | Some(Value::Null) => None,
            Some(Value::Object(transfer)) => Some(Transfer {
                done: number(transfer, "done")?,
                total: optional_number(transfer, "total")?,
                speed: number(transfer, "speed")?,
            }),
            Some(_) => return Err(StateFileError::Field("transfer")),
        };
        let finished = match object.get("finished") {
            None | Some(Value::Null) => None,
            Some(Value::Object(finished)) => Some(Finished {
                exit_code: u8::try_from(number(finished, "exit_code")?)
                    .map_err(|_| StateFileError::Field("exit_code"))?,
                ended: UnixMillis(number(finished, "ended")?),
            }),
            Some(_) => return Err(StateFileError::Field("finished")),
        };
        let progress = match object.get("progress") {
            None | Some(Value::Null) => None,
            Some(Value::Object(progress)) => Some(BuildProgress {
                done: number(progress, "done")?,
                total: number(progress, "total")?,
            }),
            Some(_) => return Err(StateFileError::Field("progress")),
        };
        Ok(Self {
            process: CallProcess {
                pid: u32::try_from(number(object, "pid")?)
                    .map_err(|_| StateFileError::Field("pid"))?,
                start: ProcessStart(number(object, "process_start")?),
            },
            project: text_field(object, "project")?.to_owned(),
            host: text_field(object, "host")?.to_owned(),
            command: strings(object, "command")?,
            started: UnixMillis(number(object, "started")?),
            phase: Phase::from_parts(text_field(object, "phase")?, transfer),
            output: strings(object, "output")?,
            first_line: number(object, "first_line")?,
            compiled: number(object, "compiled")?,
            checked: number(object, "checked")?,
            progress,
            from_siblings: number(object, "from_siblings")?,
            finished,
        })
    }
}

fn number(object: &Map<String, Value>, key: &'static str) -> Result<u64, StateFileError> {
    object
        .get(key)
        .and_then(Value::as_u64)
        .ok_or(StateFileError::Field(key))
}

fn optional_number(
    object: &Map<String, Value>,
    key: &'static str,
) -> Result<Option<u64>, StateFileError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or(StateFileError::Field(key)),
    }
}

fn text_field<'a>(
    object: &'a Map<String, Value>,
    key: &'static str,
) -> Result<&'a str, StateFileError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or(StateFileError::Field(key))
}

fn strings(object: &Map<String, Value>, key: &'static str) -> Result<Vec<String>, StateFileError> {
    object
        .get(key)
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .ok_or(StateFileError::Field(key))
}

/// A state file that the reader cannot use.
#[derive(Debug)]
pub enum StateFileError {
    /// The text is not JSON.
    Json(serde_json::Error),
    /// The file has another format version.
    Version(u64),
    /// A field is missing or has the wrong type.
    Field(&'static str),
}

impl Display for StateFileError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(_) => f.write_str("the call state is not JSON"),
            Self::Version(version) => write!(
                f,
                "the call state has format version {version}, this tool reads {STATE_VERSION}"
            ),
            Self::Field(field) => write!(f, "the call state has no valid {field}"),
        }
    }
}

impl Error for StateFileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::Version(_) | Self::Field(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "call_state_tests.rs"]
mod tests;
