use offload_core::dashboard::{CallProcess, Finished, Phase, ProcessStart, UnixMillis};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

use super::*;
use crate::dashboard::app::ViewEvent;

const NOW: u64 = 600_000;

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
        finished: None,
    }
}

fn render(calls: Vec<CallState>) -> Buffer {
    let mut app = App::new(UnixMillis::new(0));
    app.apply(ViewEvent::Refresh {
        calls,
        now: UnixMillis::new(NOW),
    });
    let mut terminal = Terminal::new(TestBackend::new(140, 30)).expect("test terminal");
    terminal.draw(|frame| draw(frame, &app)).expect("draw");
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

#[test]
fn two_running_calls_and_one_failed_call() {
    let upload = Phase::Upload(Transfer {
        done: 3 * 1024 * 1024,
        total: Some(4 * 1024 * 1024),
        speed: 2 * 1024 * 1024,
    });
    let mut failed = call(
        3,
        "gamma",
        Phase::Build,
        &["error[E0308]: mismatched types"],
    );
    failed.finished = Some(Finished {
        exit_code: 101,
        ended: UnixMillis::new(NOW - 5_000),
    });
    let buffer = render(vec![
        call(
            1,
            "alpha",
            upload,
            &["\u{1b}[1m\u{1b}[32m   Compiling\u{1b}[0m alpha v0.1.0"],
        ),
        call(2, "beta", Phase::Build, &["    Building [==> ] 3/9"]),
        failed,
    ]);
    let screen = text(&buffer);

    assert!(
        screen.contains("↑ 2.0 MiB/s  ↓ 0 B/s  · 2 running · 1 finished"),
        "{screen}"
    );
    assert!(screen.contains("Calls · 1/3"), "{screen}");
    for expected in [
        "▸ alpha",
        "hetzner",
        "build --release",
        "upload",
        "████████░░  75%",
        "3.0 MiB / 4.0 MiB",
        "1m05s",
        "beta",
        "gamma",
        "failed",
        "101",
        "Output · alpha · cargo build --release · latest",
        "   Compiling alpha v0.1.0",
        "1–1 of 1",
        "PgUp/Dn",
    ] {
        assert!(screen.contains(expected), "{expected:?} in\n{screen}");
    }
    assert!(
        !screen.contains("mismatched"),
        "only the selected output shows"
    );
    assert_eq!(style_of(&buffer, "failed").fg, Some(theme::MISS));
    assert_eq!(
        style_of(&buffer, "Compiling").fg,
        Some(ratatui::style::Color::Green)
    );
}

#[test]
fn an_empty_dashboard_waits_for_calls() {
    let screen = text(&render(Vec::new()));
    assert!(screen.contains("0 running"), "{screen}");
    assert!(screen.contains("Waiting for calls…"), "{screen}");
    assert!(!screen.contains("Output"), "{screen}");
}
