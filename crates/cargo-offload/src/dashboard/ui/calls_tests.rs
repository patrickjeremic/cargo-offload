use super::*;

fn plain(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn style_of(line: &Line<'_>, content: &str) -> Style {
    line.spans
        .iter()
        .find(|span| span.content == content)
        .map(|span| span.style)
        .expect("span on the line")
}

#[test]
fn the_stepper_marks_done_phases_and_highlights_the_current_one() {
    let line = stepper(&Phase::Build, 80);
    assert_eq!(
        plain(&line),
        "● snapshot ── ● dev shell ── ● upload ── ◉ build ── ○ target sync"
    );
    assert_eq!(style_of(&line, "● upload"), Step::Done.style());
    assert_eq!(style_of(&line, "◉ build"), Step::Current.style());
    assert_eq!(style_of(&line, "○ target sync"), Step::Later.style());
    assert_eq!(Step::Current.style().fg, Some(theme::ACCENT));

    let first = stepper(&Phase::Snapshot, 80);
    assert_eq!(style_of(&first, "◉ snapshot"), Step::Current.style());
    assert_eq!(plain(&stepper(&Phase::Build, 40)), "●─●─●─◉ build─○");
    let unknown = Phase::Other {
        name: "fetch".to_owned(),
        transfer: None,
    };
    assert_eq!(plain(&stepper(&unknown, 80)), "◉ fetch");
}

#[test]
fn the_stepper_shows_an_installation_of_plain_mode_while_it_runs() {
    for (phase, name) in [(Phase::Rustup, "rustup"), (Phase::Toolchain, "toolchain")] {
        let line = stepper(&phase, 100);
        assert_eq!(
            plain(&line),
            format!(
                "● snapshot ── ● dev shell ── ● upload ── ◉ {name} ── ○ build ── ○ target sync"
            )
        );
        assert_eq!(style_of(&line, &format!("◉ {name}")), Step::Current.style());
        assert_eq!(plain(&stepper(&phase, 30)), format!("●─●─●─◉ {name}─○─○"));
    }
    assert!(!plain(&stepper(&Phase::Build, 100)).contains("rustup"));
}

/// The local copy from sibling worktrees shows only while it runs, right
/// before the target sync (D-019).
#[test]
fn the_stepper_shows_the_local_copy_while_it_runs() {
    let line = stepper(&Phase::LocalCopy(Transfer::new(Some(10))), 120);
    assert_eq!(
        plain(&line),
        "● snapshot ── ● dev shell ── ● upload ── ● build ── ◉ local copy ── ○ target sync"
    );
    let sync = stepper(&Phase::TargetSync(Transfer::new(None)), 120);
    assert!(!plain(&sync).contains("local copy"));
}

#[test]
fn the_time_left_needs_a_total_and_a_speed() {
    let transfer = |done, total, speed| Transfer { done, total, speed };
    assert_eq!(
        time_left(&transfer(10, Some(100), 30)).as_deref(),
        Some("~3s left")
    );
    assert_eq!(time_left(&transfer(10, None, 30)), None);
    assert_eq!(time_left(&transfer(10, Some(100), 0)), None);
    assert_eq!(time_left(&transfer(100, Some(100), 30)), None);
}
