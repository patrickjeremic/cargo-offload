use std::{collections::HashMap, fs::File, time::Duration};

use offload_core::{
    dashboard::{Finished, Phase},
    limits::FINISHED_VISIBLE,
};
use tempfile::TempDir;

use super::*;

/// A process table of fixed processes.
struct FakeProcesses(HashMap<u32, ProcessStart>);

impl ProcessTable for FakeProcesses {
    fn start_of(&self, pid: u32) -> Option<ProcessStart> {
        self.0.get(&pid).copied()
    }
}

const NOW: u64 = 10_000_000;

fn call(pid: u32, start: u64, started: u64, ended: Option<u64>) -> CallState {
    CallState {
        process: CallProcess {
            pid,
            start: ProcessStart::new(start),
        },
        project: format!("/p/{pid}"),
        host: "builder".to_owned(),
        command: vec!["build".to_owned()],
        started: UnixMillis::new(started),
        phase: Phase::Build,
        output: Vec::new(),
        first_line: 0,
        compiled: 0,
        checked: 0,
        progress: None,
        from_siblings: 0,
        finished: ended.map(|ended| Finished {
            exit_code: 0,
            ended: UnixMillis::new(ended),
        }),
    }
}

fn publish(dir: &Path, call: &CallState) {
    fs::write(dir.join(call.process.file_name()), call.to_json()).expect("write state");
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("list")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    names.sort_unstable();
    names
}

#[test]
fn dead_and_expired_calls_go_and_the_others_stay() {
    let dir = TempDir::new().expect("temp dir");
    let limit = u64::try_from(FINISHED_VISIBLE.as_millis()).expect("ten minutes");
    let running = call(10, 100, 1_000, None);
    let gone = call(11, 100, 2_000, None);
    let reused = call(12, 100, 3_000, None);
    let recent = call(13, 100, 4_000, Some(NOW - limit));
    let expired = call(14, 100, 5_000, Some(NOW - limit - 1));
    for state in [&running, &gone, &reused, &recent, &expired] {
        publish(dir.path(), state);
    }
    // Written just now by a call of another version.
    fs::write(dir.path().join("call-15-100.json"), "{\"version\":2}").expect("other version");
    fs::write(dir.path().join("0123abcd"), "").expect("control socket stand-in");
    let processes = FakeProcesses(HashMap::from([
        (10, ProcessStart::new(100)),
        (12, ProcessStart::new(101)),
    ]));

    let calls = read_calls(dir.path(), UnixMillis::new(NOW), &processes).expect("read");

    // The latest start first.
    assert_eq!(calls, [recent.clone(), running.clone()]);
    assert_eq!(
        names(dir.path()),
        [
            "0123abcd",
            "call-10-100.json",
            "call-13-100.json",
            "call-15-100.json"
        ]
    );
}

/// Writes `content` to the state file `name` in `dir`, last changed at
/// `modified` milliseconds since the Unix epoch.
fn write_at(dir: &Path, name: &str, content: &[u8], modified: u64) {
    let path = dir.join(name);
    fs::write(&path, content).expect("write");
    File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_modified(UNIX_EPOCH + Duration::from_millis(modified)))
        .expect("set the modification time");
}

#[test]
fn an_unreadable_file_goes_when_its_process_is_gone_and_it_is_old() {
    let dir = TempDir::new().expect("temp dir");
    let limit = u64::try_from(FINISHED_VISIBLE.as_millis()).expect("ten minutes");
    let old = NOW - limit - 1;
    let other_version = b"{\"version\":2}".as_slice();
    write_at(dir.path(), "call-20-100.json", other_version, old);
    write_at(dir.path(), "call-21-100.json", b"not json", old);
    write_at(dir.path(), "call-22-100.json", b"\xff\xfe", old);
    // The process ID now names another process.
    write_at(dir.path(), "call-23-100.json", other_version, old);
    // The process still runs, for example a call of another version.
    write_at(dir.path(), "call-24-100.json", other_version, old);
    // Recent enough to stay.
    write_at(dir.path(), "call-25-100.json", other_version, NOW - limit);
    let processes = FakeProcesses(HashMap::from([
        (23, ProcessStart::new(101)),
        (24, ProcessStart::new(100)),
    ]));

    let calls = read_calls(dir.path(), UnixMillis::new(NOW), &processes).expect("read");

    assert!(calls.is_empty());
    assert_eq!(names(dir.path()), ["call-24-100.json", "call-25-100.json"]);
}

#[test]
fn a_missing_folder_holds_no_calls() {
    let dir = TempDir::new().expect("temp dir");
    let processes = FakeProcesses(HashMap::new());
    let calls = read_calls(
        &dir.path().join("missing"),
        UnixMillis::new(NOW),
        &processes,
    );
    assert!(calls.expect("read").is_empty());
}

#[test]
fn the_start_time_comes_after_the_last_parenthesis() {
    let stat = "4242 (a) b) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654 20 21";
    assert_eq!(stat_start(stat), Some(ProcessStart::new(987_654)));
    assert_eq!(stat_start("4242 (short) S 1 2"), None);
    let own = own_process().expect("own process");
    assert_eq!(ProcFs.start_of(own.pid), Some(own.start));
}
