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
        first_line: 0,
        compiled: 0,
        checked: 0,
        progress: None,
        from_siblings: 0,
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
fn a_recorded_session_keeps_the_selection_and_holds_a_paused_view() {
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
    // All 5 lines fit into a page: the view keeps following.
    app.apply(ViewEvent::Action(Action::Older { page: 20 }));
    assert_eq!(app.view(), OutputView::Follow);

    app.apply(ViewEvent::Action(Action::Previous));
    assert_eq!(app.view(), OutputView::Follow, "a new selection follows");
    app.apply(ViewEvent::Action(Action::Older { page: 20 }));
    assert_eq!(app.view(), OutputView::Paused { top: 10 });
    app.apply(ViewEvent::Action(Action::Older { page: 20 }));
    app.apply(ViewEvent::Action(Action::Older { page: 20 }));
    assert_eq!(
        app.view(),
        OutputView::Paused { top: 0 },
        "stops at the top"
    );

    // A new call starts in front; the selection stays on its call, and the
    // view holds its line.
    app.apply(refresh(vec![
        call(3, Phase::Snapshot, 0),
        call(1, Phase::Build, 60),
        call(2, Phase::Build, 5),
    ]));
    assert_eq!(selected_pid(&app), Some(1));
    assert_eq!(app.view(), OutputView::Paused { top: 0 });
    app.apply(ViewEvent::Action(Action::Newer { page: 20 }));
    assert_eq!(app.view(), OutputView::Paused { top: 20 });
    app.apply(ViewEvent::Action(Action::Newer { page: 20 }));
    assert_eq!(app.view(), OutputView::Follow, "the latest page follows");
    app.apply(ViewEvent::Action(Action::Older { page: 20 }));
    app.apply(ViewEvent::Action(Action::Latest));
    assert_eq!(app.view(), OutputView::Follow);

    // The selected call goes away: the first call is selected and follows.
    app.apply(ViewEvent::Action(Action::Older { page: 5 }));
    app.apply(refresh(vec![call(3, Phase::Build, 0)]));
    assert_eq!(
        (selected_pid(&app), app.view()),
        (Some(3), OutputView::Follow)
    );
    assert_eq!(app.apply(ViewEvent::Action(Action::Quit)), Flow::Quit);
}

#[test]
fn a_read_lists_running_calls_first_and_samples_their_open_transfers() {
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
        finished,
        call(1, upload(300, 10), 0),
        call(2, upload(20, 10), 0),
        call(3, upload(999, 100), 0),
        call(5, sync, 0),
        call(6, Phase::Build, 0),
    ]));
    assert_eq!(app.speeds(), (320, 70));
    let history = app.history();
    assert_eq!(
        (history.peak(Direction::Up), history.peak(Direction::Down)),
        (320, 70),
        "each read adds a sample"
    );
    // The running calls come first, the finished one last.
    let pids: Vec<u32> = app.calls().iter().map(|call| call.process.pid).collect();
    assert_eq!(pids, [1, 2, 3, 5, 6, 4]);
    assert_eq!(selected_pid(&app), Some(1));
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
    assert_eq!(
        Action::of_key(key(KeyCode::Home), page),
        Some(Action::Newest)
    );
    let release = KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Release);
    assert_eq!(Action::of_key(release, page), None);
    assert_eq!(Action::of_key(key(KeyCode::Char('x')), page), None);
}

/// A running call of process `pid` that started at `started`.
fn started_at(pid: u32, started: u64) -> CallState {
    let mut call = call(pid, Phase::Build, 30);
    call.started = UnixMillis::new(started);
    call
}

#[test]
fn the_selection_follows_the_newest_call_until_the_user_pins_one() {
    let mut app = App::new(UnixMillis::new(0));
    app.apply(refresh(vec![started_at(1, 10), started_at(2, 20)]));
    assert_eq!((selected_pid(&app), app.is_pinned()), (Some(2), false));

    // A new call takes the selection in auto mode, and its view follows.
    app.apply(ViewEvent::Action(Action::Older { page: 5 }));
    app.apply(refresh(vec![
        started_at(1, 10),
        started_at(2, 20),
        started_at(3, 30),
    ]));
    assert_eq!(
        (selected_pid(&app), app.view()),
        (Some(3), OutputView::Follow)
    );

    // ↓ pins the chosen call: a newer call does not move the selection.
    app.apply(ViewEvent::Action(Action::Next));
    let pinned = selected_pid(&app);
    assert!(app.is_pinned());
    app.apply(refresh(vec![
        started_at(1, 10),
        started_at(2, 20),
        started_at(3, 30),
        started_at(4, 40),
    ]));
    assert_eq!(selected_pid(&app), pinned);
    assert!(app.is_pinned());

    // Home returns to auto and selects the newest call at once.
    app.apply(ViewEvent::Action(Action::Newest));
    assert_eq!((selected_pid(&app), app.is_pinned()), (Some(4), false));
}

#[test]
fn a_pinned_call_that_leaves_the_list_returns_the_selection_to_auto() {
    let mut app = App::new(UnixMillis::new(0));
    app.apply(refresh(vec![started_at(1, 10), started_at(2, 20)]));
    app.apply(ViewEvent::Action(Action::Previous));
    assert_eq!((selected_pid(&app), app.is_pinned()), (Some(1), true));
    app.apply(refresh(vec![started_at(2, 20), started_at(3, 30)]));
    assert_eq!((selected_pid(&app), app.is_pinned()), (Some(3), false));
    // In auto mode again, the next new call takes the selection.
    app.apply(refresh(vec![started_at(3, 30), started_at(5, 50)]));
    assert_eq!(selected_pid(&app), Some(5));
}
