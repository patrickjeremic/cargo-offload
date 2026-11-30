use super::*;

#[test]
fn sgr_sequences_become_styles_and_other_sequences_go() {
    let line = styled_line("\u{1b}[1m\u{1b}[32m   Compiling\u{1b}[0m app\u{1b}[K\tv0.1\u{7}");
    let green_bold = Style::new().add_modifier(Modifier::BOLD).fg(Color::Green);
    assert_eq!(
        line.spans,
        [
            Span::styled("   Compiling", green_bold),
            Span::styled(" app v0.1", Style::new()),
        ]
    );
}

#[test]
fn extended_colors_and_resets_apply() {
    let line = styled_line("\u{1b}[38;5;208ma\u{1b}[38;2;1;2;3;1mb\u{1b}[22;39mc\u{1b}7d");
    assert_eq!(
        line.spans,
        [
            Span::styled("a", Style::new().fg(Color::Indexed(208))),
            Span::styled(
                "b",
                Style::new()
                    .fg(Color::Rgb(1, 2, 3))
                    .add_modifier(Modifier::BOLD)
            ),
            Span::styled(
                "cd",
                Style::new()
                    .fg(Color::Reset)
                    .remove_modifier(Modifier::BOLD | Modifier::DIM)
            ),
        ]
    );
}
