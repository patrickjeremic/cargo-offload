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
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    UnixMillis::new(u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

/// Reads the state of every call in `dir`, removes each file whose call
/// [`CallState::retention`] rejects at `now`, and returns the other calls,
/// the latest start first.
///
/// A file that another process removes in between is skipped. A file that
/// does not parse, for example of another format version, stays and is
/// skipped. A file that cannot be removed stays for the next read.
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
        let is_state = entry
            .file_name()
            .to_str()
            .is_some_and(CallProcess::is_state_file_name);
        if !is_state {
            continue;
        }
        let path = entry.path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let Ok(call) = CallState::parse(&text) else {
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

#[cfg(test)]
#[path = "calls_tests.rs"]
mod tests;
