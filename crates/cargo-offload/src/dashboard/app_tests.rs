use offload_core::dashboard::{Finished, Phase, ProcessStart, Transfer};

use super::*;

fn call(pid: u32, phase: Phase, lines: usize) -> CallState {
    CallState {
        process: CallProcess {
            pid,
            start: ProcessStart::new(1),
        },
        project: format!("/work/p{pid}"),
        host: "builder".to_owned(),
        command: vec!["build".to_owned()],
        started: UnixMillis::new(0),
        phase,
        output: (0..lines).map(|index| format!("line {index}")).collect(),
        finished: None,
    }
}

fn upload(speed: u64, done: u64) -> Phase {
    Phase::Upload(Transfer {
        done,
        total: Some(100),
        speed,
    })
}

fn refresh(calls: Vec<CallState>) -> ViewEvent {
    ViewEvent::Refresh {
        calls,
        now: UnixMillis::new(1_000),
    }
}

fn selected_pid(app: &App) -> Option<u32> {
    app.selected_call().map(|call| call.process.pid)
}

#[test]
fn a_recorded_session_keeps_the_selection_and_the_scroll() {
    let mut app = App::new(UnixMillis::new(0));
    let events = [
        refresh(vec![call(1, Phase::Build, 50), call(2, Phase::Build, 5)]),
        ViewEvent::Action(Action::Next),
        ViewEvent::Action(Action::Next),
    ];
    for event in events {
        assert_eq!(app.apply(event), Flow::Continue);
    }
    assert_eq!(
        selected_pid(&app),
        Some(2),
        "the selection stops at the end"
    );

    app.apply(ViewEvent::Action(Action::Previous));
    app.apply(ViewEvent::Action(Action::Older { page: 20 }));
    app.apply(ViewEvent::Action(Action::Older { page: 20 }));
    app.apply(ViewEvent::Action(Action::Older { page: 20 }));
    assert_eq!(app.scroll(), 30, "the scroll stops at the first page");

    // A new call starts in front; the selection stays on its call.
    app.apply(refresh(vec![
        call(3, Phase::Snapshot, 0),
        call(1, Phase::Build, 60),
        call(2, Phase::Build, 5),
    ]));
    assert_eq!((selected_pid(&app), app.scroll()), (Some(1), 30));
    app.apply(ViewEvent::Action(Action::Newer { page: 20 }));
    assert_eq!(app.scroll(), 10);
    app.apply(ViewEvent::Action(Action::Latest));
    assert_eq!(app.scroll(), 0);

    // The selected call goes away: the first call is selected.
    app.apply(ViewEvent::Action(Action::Older { page: 5 }));
    app.apply(refresh(vec![call(3, Phase::Build, 0)]));
    assert_eq!((selected_pid(&app), app.scroll()), (Some(3), 0));
    assert_eq!(app.apply(ViewEvent::Action(Action::Quit)), Flow::Quit);
}

#[test]
fn the_speeds_add_up_the_open_transfers_of_running_calls() {
    let mut app = App::new(UnixMillis::new(0));
    let mut finished = call(4, upload(1_000, 10), 0);
    finished.finished = Some(Finished {
        exit_code: 0,
        ended: UnixMillis::new(5),
    });
    let sync = Phase::TargetSync(Transfer {
        done: 5,
        total: None,
        speed: 70,
    });
    app.apply(refresh(vec![
        call(1, upload(300, 10), 0),
        call(2, upload(20, 10), 0),
        call(3, upload(999, 100), 0),
        call(5, sync, 0),
        call(6, Phase::Build, 0),
        finished,
    ]));
    assert_eq!(app.speeds(), (320, 70));
}

#[test]
fn keys_map_as_in_mbx_tui() {
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let page = 7;
    assert_eq!(
        Action::of_key(key(KeyCode::Char('q')), page),
        Some(Action::Quit)
    );
    assert_eq!(Action::of_key(key(KeyCode::Esc), page), Some(Action::Quit));
    let control_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(Action::of_key(control_c, page), Some(Action::Quit));
    assert_eq!(
        Action::of_key(key(KeyCode::Char('j')), page),
        Some(Action::Next)
    );
    assert_eq!(
        Action::of_key(key(KeyCode::Up), page),
        Some(Action::Previous)
    );
    assert_eq!(
        Action::of_key(key(KeyCode::PageUp), page),
        Some(Action::Older { page })
    );
    assert_eq!(
        Action::of_key(key(KeyCode::End), page),
        Some(Action::Latest)
    );
    let release = KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Release);
    assert_eq!(Action::of_key(release, page), None);
    assert_eq!(Action::of_key(key(KeyCode::Char('x')), page), None);
}
