use std::fs;

use offload_core::dashboard::{ProcessStart, Transfer};
use tempfile::TempDir;

use super::*;

fn info() -> CallInfo {
    CallInfo {
        project: "/p".to_owned(),
        host: "builder".to_owned(),
        command: vec!["test".to_owned()],
    }
}

const PROCESS: CallProcess = CallProcess {
    pid: 7,
    start: ProcessStart::new(70),
};

#[test]
fn the_end_publishes_the_last_phase_its_bytes_and_the_output() {
    let dir = TempDir::new().expect("temp dir");
    let publisher = Publisher::in_dir(dir.path(), PROCESS, info());
    publisher.phase(Phase::Upload(Transfer::new(Some(10))));
    publisher.transferred(4);
    publisher.transferred(6);
    publisher.output(OutputStream::Stderr, b"   Compiling a\n    Checking b\n");
    publisher.output(OutputStream::Stdout, b"partial");
    publisher.finish(101);

    let text = fs::read_to_string(dir.path().join(PROCESS.file_name())).expect("state file");
    let call = CallState::parse(&text).expect("parse");
    assert_eq!(call.process, PROCESS);
    assert_eq!(
        (call.project.as_str(), call.host.as_str()),
        ("/p", "builder")
    );
    assert_eq!(call.command, ["test"]);
    let Phase::Upload(transfer) = call.phase else {
        panic!("upload phase: {:?}", call.phase);
    };
    assert_eq!((transfer.done, transfer.total), (10, Some(10)));
    assert_eq!(call.output, ["   Compiling a", "    Checking b", "partial"]);
    assert_eq!((call.compiled, call.checked), (1, 1));
    assert_eq!(call.finished.map(|finished| finished.exit_code), Some(101));
}

#[test]
fn a_call_that_ends_without_finish_stays_running() {
    let dir = TempDir::new().expect("temp dir");
    let publisher = Publisher::in_dir(dir.path(), PROCESS, info());
    publisher.phase(Phase::Build);
    drop(publisher);
    let text = fs::read_to_string(dir.path().join(PROCESS.file_name())).expect("state file");
    let call = CallState::parse(&text).expect("parse");
    assert_eq!((call.phase, call.finished), (Phase::Build, None));
}

/// The phase of the finished state after `steps`.
fn last_phase(steps: impl FnOnce(&Publisher)) -> Phase {
    let dir = TempDir::new().expect("temp dir");
    let publisher = Publisher::in_dir(dir.path(), PROCESS, info());
    steps(&publisher);
    publisher.finish(0);
    let text = fs::read_to_string(dir.path().join(PROCESS.file_name())).expect("state file");
    CallState::parse(&text).expect("parse").phase
}

#[test]
fn a_phase_line_of_the_script_counts_only_before_build() {
    let installing = last_phase(|publisher| {
        publisher.phase(Phase::Upload(Transfer::new(Some(10))));
        publisher.script_phase(Phase::Rustup);
        publisher.script_phase(Phase::Toolchain);
    });
    assert_eq!(installing, Phase::Toolchain);

    let building = last_phase(|publisher| {
        publisher.phase(Phase::Upload(Transfer::new(Some(10))));
        publisher.phase(Phase::Build);
        publisher.script_phase(Phase::Toolchain);
    });
    assert_eq!(building, Phase::Build);
}
