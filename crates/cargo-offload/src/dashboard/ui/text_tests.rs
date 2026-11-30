use ratatui::style::Color;

use super::*;

fn plain(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

#[test]
fn the_current_line_is_the_last_line_with_text_without_its_indent() {
    let output = [
        "   Compiling a v0.1.0".to_owned(),
        "\u{1b}[1m\u{1b}[32m   Compiling\u{1b}[0m b v0.2.0".to_owned(),
        // A progress bar that Cargo cleared, and an empty line.
        "\u{1b}[K".to_owned(),
        String::new(),
    ];
    let line = current_line(&output).expect("a line with text");
    assert_eq!(plain(&line), "Compiling b v0.2.0");
    assert_eq!(line.spans[0].style.fg, Some(Color::Green), "colors stay");
    assert!(current_line(&output[2..]).is_none());
    assert!(current_line(&[]).is_none());
}

#[test]
fn the_first_candidate_that_fits_wins() {
    let candidates = || {
        vec![
            Line::from("long text"),
            Line::from("short"),
            Line::from("tiny"),
        ]
    };
    assert_eq!(plain(&fitting(9, candidates())), "long text");
    assert_eq!(plain(&fitting(8, candidates())), "short");
    assert_eq!(plain(&fitting(2, candidates())), "tiny");
}

#[test]
fn sizes_and_times_read_short() {
    assert_eq!(size(1023), "1023 B");
    assert_eq!(speed(5 * 1024 * 1024 + 300 * 1024), "5.3 MiB/s");
    assert_eq!(duration(Duration::from_secs(42)), "42s");
    assert_eq!(duration(Duration::from_secs(185)), "3m05s");
    assert_eq!(duration(Duration::from_secs(7_620)), "2h07m");
    assert_eq!(project_name("/work/dlint"), "dlint");
}
