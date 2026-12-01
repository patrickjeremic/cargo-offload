use super::*;

const START: ProcessStart = ProcessStart::new(5_000);

fn state(phase: Phase, finished: Option<Finished>) -> CallState {
    CallState {
        process: CallProcess {
            pid: 4242,
            start: START,
        },
        project: "/home/user/project".to_owned(),
        host: "builder".to_owned(),
        command: vec!["build".to_owned(), "--release".to_owned()],
        started: UnixMillis::new(1_000_000),
        phase,
        output: vec![
            "   Compiling app v0.1.0".to_owned(),
            "\u{1b}[1;32mdone\u{1b}[0m \"quoted\"".to_owned(),
        ],
        first_line: 7,
        compiled: 58,
        checked: 3,
        progress: Some(BuildProgress {
            done: 61,
            total: 140,
        }),
        from_siblings: 4096,
        finished,
    }
}

fn ended_at(millis: u64) -> Option<Finished> {
    Some(Finished {
        exit_code: 101,
        ended: UnixMillis::new(millis),
    })
}

#[test]
fn a_state_file_reads_back_as_written() {
    let upload = Phase::Upload(Transfer {
        done: 65_536,
        total: Some(200_000),
        speed: 1_048_576,
    });
    let sync = Phase::TargetSync(Transfer {
        done: 7,
        total: None,
        speed: 3,
    });
    let mut without_progress = state(Phase::Build, None);
    without_progress.progress = None;
    for written in [
        state(upload, None),
        state(Phase::Rustup, None),
        state(Phase::Toolchain, None),
        state(Phase::Build, None),
        without_progress,
        state(sync, ended_at(2_000_000)),
    ] {
        let read = CallState::parse(&written.to_json()).expect("parse");
        assert_eq!(read, written);
    }
}

#[test]
fn an_unknown_phase_keeps_its_name_and_another_version_is_refused() {
    let mut written = state(Phase::Build, None).to_json();
    written = written.replace("\"phase\":\"build\"", "\"phase\":\"fetch\"");
    let read = CallState::parse(&written).expect("parse");
    assert_eq!(read.phase.name(), "fetch");
    assert_eq!(read.phase.direction(), None);

    let current = format!("\"version\":{STATE_VERSION}");
    for other in [STATE_VERSION - 1, STATE_VERSION + 1] {
        let text = written.replace(&current, &format!("\"version\":{other}"));
        assert!(matches!(
            CallState::parse(&text),
            Err(StateFileError::Version(version)) if version == other
        ));
    }
    assert!(matches!(
        CallState::parse(&format!("{{{current}}}")),
        Err(StateFileError::Field(_))
    ));
    assert!(matches!(
        CallState::parse("not json"),
        Err(StateFileError::Json(_))
    ));
}

#[test]
fn state_file_names_name_their_process() {
    let process = state(Phase::Build, None).process;
    assert_eq!(process.file_name(), "call-4242-5000.json");
    assert_eq!(
        CallProcess::from_file_name(&process.file_name()),
        Some(process)
    );
    let largest = CallProcess {
        pid: u32::MAX,
        start: ProcessStart::new(u64::MAX),
    };
    assert_eq!(
        CallProcess::from_file_name(&largest.file_name()),
        Some(largest)
    );
    for other in [
        ".call-4242-5000.json.4242.tmp",
        "call-4242.json",
        "call-4242-5000-1.json",
        "call--5000.json",
        "call-4242-.json",
        "call-42a-5000.json",
        "call-+42-5000.json",
        "call-4294967296-5000.json",
        "call-4242-18446744073709551616.json",
        "0123456789abcdef0123456789abcdef01234567",
    ] {
        assert_eq!(CallProcess::from_file_name(other), None, "{other}");
    }
}

#[test]
fn an_unreadable_file_goes_only_when_its_process_is_gone_and_it_is_old() {
    let process = state(Phase::Build, None).process;
    let modified = 2_000_000;
    let limit = u64::try_from(FINISHED_VISIBLE.as_millis()).expect("ten minutes");
    let stale = |now, running| {
        process.unreadable_file_is_stale(UnixMillis::new(modified), UnixMillis::new(now), running)
    };
    let old = modified + limit + 1;
    for gone in [None, Some(ProcessStart::new(5_001))] {
        assert!(stale(old, gone));
        assert!(!stale(modified + limit, gone));
        // A wall clock that went back keeps the file.
        assert!(!stale(modified - 1, gone));
    }
    assert!(!stale(old, Some(START)));
}

#[test]
fn a_running_call_stays_while_its_process_runs() {
    let running = state(Phase::Build, None);
    let now = UnixMillis::new(u64::MAX);
    assert_eq!(running.retention(now, Some(START)), Retention::Show);
    assert_eq!(running.retention(now, None), Retention::Dead);
    // The process ID now names another process.
    assert_eq!(
        running.retention(now, Some(ProcessStart::new(5_001))),
        Retention::Dead
    );
}

#[test]
fn a_finished_call_stays_for_ten_minutes_whatever_its_process_does() {
    let end = 2_000_000;
    let finished = state(Phase::Build, ended_at(end));
    let limit = u64::try_from(FINISHED_VISIBLE.as_millis()).expect("ten minutes");
    for process in [None, Some(START)] {
        let at = |millis| finished.retention(UnixMillis::new(millis), process);
        assert_eq!(at(end), Retention::Show);
        assert_eq!(at(end + limit), Retention::Show);
        assert_eq!(at(end + limit + 1), Retention::Expired);
        // A wall clock that went back keeps the call.
        assert_eq!(at(end - 1), Retention::Show);
    }
}

#[test]
fn a_transfer_is_open_until_its_total() {
    let mut transfer = Transfer::new(Some(10));
    assert!(transfer.is_open());
    assert_eq!(transfer.ratio(), Some(0.0));
    transfer.done = 10;
    assert!(!transfer.is_open());
    assert_eq!(transfer.ratio(), Some(1.0));
    assert!(Transfer::new(None).is_open());
    assert_eq!(Transfer::new(None).ratio(), None);
    assert_eq!(Transfer::new(Some(0)).ratio(), Some(1.0));
}

#[test]
fn the_speed_is_the_mean_since_the_start_of_the_transfer() {
    let mut transfer = Transfer::new(None);
    transfer.progress(3_000, Duration::from_millis(1_500));
    assert_eq!((transfer.done, transfer.speed), (3_000, 2_000));
    transfer.progress(4_000, Duration::ZERO);
    assert_eq!((transfer.done, transfer.speed), (4_000, 0));
}
