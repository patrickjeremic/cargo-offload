use offload_core::dashboard::{
    BuildProgress, CallProcess, Finished, Phase, ProcessStart, Transfer, UnixMillis,
};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Color};

use super::*;
use crate::dashboard::app::{Action, ViewEvent};

const NOW: u64 = 600_000;
const MIB: u64 = 1024 * 1024;

fn call(pid: u32, project: &str, phase: Phase, output: &[&str]) -> CallState {
    CallState {
        process: CallProcess {
            pid,
            start: ProcessStart::new(1),
        },
        project: format!("/work/{project}"),
        host: "hetzner".to_owned(),
        command: vec!["build".to_owned(), "--release".to_owned()],
        started: UnixMillis::new(NOW - 65_000),
        phase,
        output: output.iter().map(|line| (*line).to_owned()).collect(),
        first_line: 0,
        compiled: 0,
        checked: 0,
        progress: None,
        from_siblings: 0,
        finished: None,
    }
}

fn finished(mut call: CallState, exit_code: u8) -> CallState {
    call.finished = Some(Finished {
        exit_code,
        ended: UnixMillis::new(NOW - 5_000),
    });
    call
}

fn app_with(calls: Vec<CallState>) -> App {
    let mut app = App::new(UnixMillis::new(0));
    app.apply(ViewEvent::Refresh {
        calls,
        now: UnixMillis::new(NOW),
    });
    app
}

fn render(app: &App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    terminal.draw(|frame| draw(frame, app)).expect("draw");
    terminal.backend().buffer().clone()
}

fn text(buffer: &Buffer) -> String {
    let area = buffer.area;
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The style of the first cell of the first occurrence of `needle`.
fn style_of(buffer: &Buffer, needle: &str) -> Style {
    let screen = text(buffer);
    let (y, line) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(needle))
        .expect("needle on screen");
    let x = line[..line.find(needle).expect("needle")].chars().count();
    buffer[(u16::try_from(x).expect("x"), u16::try_from(y).expect("y"))].style()
}

fn assert_on_screen(screen: &str, expected: &[&str]) {
    for expected in expected {
        assert!(screen.contains(expected), "{expected:?} in\n{screen}");
    }
}

#[test]
fn running_calls_show_as_blocks_and_finished_calls_as_lines() {
    let upload = Phase::Upload(Transfer {
        done: 3 * MIB,
        total: Some(4 * MIB),
        speed: MIB,
    });
    let mut beta = call(
        2,
        "beta",
        Phase::Build,
        &[
            "\u{1b}[1m\u{1b}[32m   Compiling\u{1b}[0m beta v0.1.0",
            "    Building [==> ] 3/9",
        ],
    );
    beta.compiled = 12;
    let app = app_with(vec![
        call(
            1,
            "alpha",
            upload,
            &["\u{1b}[1m\u{1b}[32m   Compiling\u{1b}[0m a"],
        ),
        finished(
            call(3, "gamma", Phase::TargetSync(Transfer::new(None)), &[]),
            0,
        ),
        beta,
        finished(call(4, "delta", Phase::Build, &["error[E0308]"]), 101),
    ]);
    let buffer = render(&app, 120, 30);
    let screen = text(&buffer);

    assert_on_screen(
        &screen,
        &[
            " cargo offload ",
            "↑ 1.0 MiB/s",
            "↓ 0 B/s",
            "last 5 min",
            "2 running · 2 done",
            " alpha  build --release · hetzner",
            "1m05s",
            "● snapshot ── ● dev shell ── ◉ upload ── ○ build ── ○ target sync",
            "upload ━━━━━━━━━━━━━━━━━━━━━━━━  75%  3.0 MiB / 4.0 MiB · 1.0 MiB/s · ~1s left",
            "● snapshot ── ● dev shell ── ● upload ── ◉ build ── ○ target sync",
            "Building [==> ] 3/9",
            "12 crates compiled",
            " ✓ gamma  build --release · 1m00s · exit 0",
            " ✗ delta  build --release · 1m00s · exit 101",
            "─ output · alpha  build --release ",
            "1–1 of 1",
            "PgUp/PgDn scroll",
            "Home newest",
            "call 1/4 · auto",
        ],
    );
    for frame in ['╭', '╮', '│', '┌'] {
        assert!(!screen.contains(frame), "no boxes: {frame:?} in\n{screen}");
    }
    assert!(!screen.contains("error[E0308]"), "only the selected output");
    assert_eq!(style_of(&buffer, "◉ build").fg, Some(theme::ACCENT));
    assert_eq!(style_of(&buffer, "● upload").fg, Some(theme::OK));
    assert_eq!(style_of(&buffer, "✓ gamma").fg, Some(theme::OK));
    assert_eq!(style_of(&buffer, "✗ delta").fg, Some(theme::FAIL));
    assert_eq!(style_of(&buffer, " alpha ").bg, Some(theme::SELECTION));
    assert_eq!(style_of(&buffer, " beta ").bg, Some(theme::BASE));
    assert_eq!(style_of(&buffer, " cargo offload").bg, Some(theme::SURFACE));
    assert_eq!(style_of(&buffer, "PgUp/PgDn").bg, Some(theme::SURFACE));
    assert_eq!(style_of(&buffer, "Compiling a").fg, Some(Color::Green));
}

#[test]
fn a_check_call_counts_checked_crates_and_both_kinds_show_together() {
    let mut check = call(1, "alpha", Phase::Build, &["    Checking alpha v0.1.0"]);
    check.command = vec!["check".to_owned()];
    check.checked = 9;
    let mut clippy = call(2, "beta", Phase::Build, &["    Checking beta v0.1.0"]);
    clippy.compiled = 4;
    clippy.checked = 58;
    let screen = text(&render(&app_with(vec![check, clippy]), 120, 30));
    assert_on_screen(
        &screen,
        &["9 crates checked", "4 crates compiled · 58 checked"],
    );
    assert!(!screen.contains("9 crates compiled"), "{screen}");
}

/// The card shows Cargo's live progress line with its colors, without the
/// erase sequence, and the `n/total` of the bar as the count.
#[test]
fn a_build_shows_its_live_progress_line_and_the_unit_count() {
    let mut build = call(
        1,
        "alpha",
        Phase::Build,
        &[
            "\u{1b}[1m\u{1b}[92m   Compiling\u{1b}[0m dep_a v0.1.0",
            "\u{1b}[1m\u{1b}[96m    Building\u{1b}[0m [================>            ] 3/5: \
             dep_a                                           ",
        ],
    );
    build.compiled = 2;
    build.progress = Some(BuildProgress { done: 3, total: 5 });
    let buffer = render(&app_with(vec![build]), 120, 30);
    let screen = text(&buffer);
    assert_on_screen(
        &screen,
        &["Building [================>            ] 3/5: dep_a", "3/5"],
    );
    assert!(!screen.contains("crates compiled"), "{screen}");
    assert_eq!(style_of(&buffer, "Building [").fg, Some(Color::LightCyan));
}

#[test]
fn a_narrow_screen_shows_one_line_for_each_call() {
    let sync = Phase::TargetSync(Transfer {
        done: 2 * MIB,
        total: None,
        speed: MIB,
    });
    let app = app_with(vec![
        call(1, "alpha", sync, &[]),
        finished(call(2, "beta", Phase::Build, &[]), 101),
    ]);
    let screen = text(&render(&app, 40, 20));
    assert_on_screen(
        &screen,
        &[
            "cargo offload",
            " ◉ alpha  target sync · 1m05s",
            " ✗ beta   1m00s · exit 101",
        ],
    );
    assert!(!screen.contains("snapshot"), "no stepper:\n{screen}");
}

/// The target sync shows the bytes that came from sibling worktrees next
/// to the bytes of rsync (D-019).
#[test]
fn the_target_sync_shows_the_bytes_from_sibling_worktrees() {
    let sync = Phase::TargetSync(Transfer {
        done: 2 * MIB,
        total: None,
        speed: MIB,
    });
    let mut alpha = call(1, "alpha", sync, &[]);
    alpha.from_siblings = 5 * MIB;
    let screen = text(&render(&app_with(vec![alpha]), 120, 20));
    assert_on_screen(
        &screen,
        &["target sync  2.0 MiB + 5.0 MiB from worktrees · 1.0 MiB/s"],
    );
}

#[test]
fn an_empty_dashboard_waits_for_calls() {
    let screen = text(&render(&app_with(Vec::new()), 100, 20));
    assert_on_screen(&screen, &["0 running · 0 done", "Waiting for calls…"]);
    assert!(!screen.contains("output ·"), "{screen}");
}

#[test]
fn the_output_follows_new_lines_until_the_view_pauses() {
    let lines = |count: usize| -> Vec<String> { (0..count).map(|n| format!("line {n}")).collect() };
    let refresh = |count: usize| {
        let output = lines(count);
        let output: Vec<&str> = output.iter().map(String::as_str).collect();
        ViewEvent::Refresh {
            calls: vec![call(1, "alpha", Phase::Build, &output)],
            now: UnixMillis::new(NOW),
        }
    };
    let (width, height) = (80, 24);
    // The last row of the output stands right above the status bar.
    let bottom = |app: &App| {
        let screen = text(&render(app, width, height));
        let row = screen.lines().nth(usize::from(height) - 2).expect("row");
        (row.trim_end().to_owned(), screen)
    };
    let mut app = App::new(UnixMillis::new(0));
    app.apply(refresh(50));
    assert_eq!(
        bottom(&app).0,
        "line 49",
        "the first draw shows the latest line"
    );
    app.apply(refresh(60));
    assert_eq!(bottom(&app).0, "line 59", "new lines move a following view");

    let page = output_page(Rect::new(0, 0, width, height), &app);
    app.apply(ViewEvent::Action(Action::Older { page }));
    let (paused, screen) = bottom(&app);
    assert_eq!(paused, format!("line {}", 59 - page));
    assert!(screen.contains("paused · End to follow"), "{screen}");
    app.apply(refresh(70));
    assert_eq!(
        bottom(&app).0,
        paused,
        "new lines do not move a paused view"
    );

    app.apply(ViewEvent::Action(Action::Latest));
    let (latest, screen) = bottom(&app);
    assert_eq!(latest, "line 69");
    assert!(!screen.contains("paused"), "{screen}");
}
