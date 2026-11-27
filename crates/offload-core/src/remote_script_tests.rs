use super::*;

fn word(value: &str) -> ShellWord {
    ShellWord::quote(value).expect("test values have no NUL byte")
}

fn builder() -> ScriptBuilder {
    RemoteScript::builder(word("ws"), word("ws/src"), ScriptCommand::new(word("true")))
}

#[test]
fn stdin_prefix_is_length_newline_script() {
    let script = builder().build();
    let text = script.as_str();
    let expected = format!("{}\n{text}", text.len());
    assert_eq!(script.stdin_prefix(), expected.as_bytes());
}

#[test]
fn bootstrap_is_fish_safe() {
    assert!(is_fish_safe(BOOTSTRAP_COMMAND));
    for unsafe_command in [
        r"sh -c 'a\b'",
        r"sh -c 'it'\''s'",
        "sh -c 'a' 'b'",
        "sh -c 'open",
        "sh -c plain",
    ] {
        assert!(!is_fish_safe(unsafe_command), "{unsafe_command}");
    }
}

#[test]
fn terminal_style_sets_cargo_terminal_variables() {
    let width = NonZeroU16::new(132).expect("nonzero");
    let cases = [
        (TerminalStyle::Plain, Vec::new()),
        (
            TerminalStyle::Color,
            vec!["export CARGO_TERM_COLOR='always'"],
        ),
        (
            TerminalStyle::ColorAndProgress { width },
            vec![
                "export CARGO_TERM_COLOR='always'",
                "export CARGO_TERM_PROGRESS_WHEN='always'",
                "export CARGO_TERM_PROGRESS_WIDTH='132'",
            ],
        ),
    ];
    for (style, expected) in cases {
        let script = builder().terminal(style).build();
        let exports: Vec<&str> = script
            .as_str()
            .lines()
            .filter(|line| line.starts_with("export "))
            .collect();
        assert_eq!(exports, expected, "{style:?}");
    }
}

#[test]
fn default_watchdog_tick_waits_the_agreed_interval() {
    let script = builder().build();
    assert!(
        script.as_str().contains("\n    'sleep' '15' &\n"),
        "D-027: one watchdog tick is 15 s"
    );
}
