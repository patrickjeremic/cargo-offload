//! The state files of the calls of this machine, and the processes that
//! own them.

use std::{
    fs,
    io::{self, ErrorKind},
    path::Path,
    process,
    time::{SystemTime, UNIX_EPOCH},
};

use offload_core::dashboard::{CallProcess, CallState, ProcessStart, Retention, UnixMillis};

/// Tells the start of a running process.
pub trait ProcessTable {
    /// The start of process `pid`, or `None` when no such process runs.
    fn start_of(&self, pid: u32) -> Option<ProcessStart>;
}

/// The processes of this machine, from `/proc`.
pub struct ProcFs;

impl ProcessTable for ProcFs {
    fn start_of(&self, pid: u32) -> Option<ProcessStart> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat_start(&stat)
    }
}

/// The start time from the text of `/proc/<pid>/stat`: field 22, in clock
/// ticks since boot. Field 2, the name in parentheses, can hold spaces and
/// `)`, so the fields count from the last `)`, which ends field 2.
pub(crate) fn stat_start(stat: &str) -> Option<ProcessStart> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    let start = after_name.split_ascii_whitespace().nth(19)?;
    start.parse().ok().map(ProcessStart::new)
}

/// The process of this call.
pub fn own_process() -> io::Result<CallProcess> {
    let stat = fs::read_to_string("/proc/self/stat")?;
    let start = stat_start(&stat).ok_or_else(|| {
        io::Error::new(ErrorKind::InvalidData, "/proc/self/stat has no start time")
    })?;
    Ok(CallProcess {
        pid: process::id(),
        start,
    })
}

/// The wall clock of this machine.
pub fn now_millis() -> UnixMillis {
    unix_millis(SystemTime::now())
}

/// `time` as milliseconds since the Unix epoch; the epoch for an earlier
/// time.
fn unix_millis(time: SystemTime) -> UnixMillis {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    UnixMillis::new(u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

/// Reads the state of every call in `dir`, removes each file whose call
/// [`CallState::retention`] rejects at `now`, and returns the other calls,
/// the latest start first.
///
/// A file that another process removes in between is skipped. A file that
/// does not parse, for example of another format version, is
/// skipped, and removed when [`CallProcess::unreadable_file_is_stale`]
/// says so for the process of its name and its modification time. A file
/// that cannot be removed stays for the next read.
pub fn read_calls(
    dir: &Path,
    now: UnixMillis,
    processes: &impl ProcessTable,
) -> io::Result<Vec<CallState>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut calls = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(process) = entry
            .file_name()
            .to_str()
            .and_then(CallProcess::from_file_name)
        else {
            continue;
        };
        let path = entry.path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let call = str::from_utf8(&bytes)
            .ok()
            .and_then(|text| CallState::parse(text).ok());
        let Some(call) = call else {
            if unreadable_is_stale(&path, process, now, processes) {
                let _ = fs::remove_file(&path);
            }
            continue;
        };
        match call.retention(now, processes.start_of(call.process.pid)) {
            Retention::Show => calls.push(call),
            Retention::Expired | Retention::Dead => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    calls.sort_by(|a, b| {
        b.started
            .cmp(&a.started)
            .then(b.process.pid.cmp(&a.process.pid))
    });
    Ok(calls)
}

/// Tells whether the unreadable state file at `path` of `process` is
/// stale at `now`. Without a modification time, its age is unknown, so it
/// stays.
fn unreadable_is_stale(
    path: &Path,
    process: CallProcess,
    now: UnixMillis,
    processes: &impl ProcessTable,
) -> bool {
    let Ok(modified) = fs::metadata(path).and_then(|metadata| metadata.modified()) else {
        return false;
    };
    process.unreadable_file_is_stale(unix_millis(modified), now, processes.start_of(process.pid))
}

#[cfg(test)]
#[path = "calls_tests.rs"]
mod tests;
