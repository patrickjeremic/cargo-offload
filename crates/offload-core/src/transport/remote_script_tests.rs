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
fn command_always_gets_colors_and_a_progress_bar_after_the_dev_shell() {
    let prefix = ScriptCommand::new(word("nix")).arg(word("develop"));
    let width = ProgressWidth::new(NonZeroU16::new(132).expect("nonzero"));
    for (progress, setting) in [
        (None, "'CARGO_TERM_PROGRESS_WIDTH=100'"),
        (Some(width), "'CARGO_TERM_PROGRESS_WIDTH=132'"),
    ] {
        let mut script = builder().command_prefix(prefix.clone());
        if let Some(progress) = progress {
            script = script.progress_width(progress);
        }
        let expected = format!(
            "'nix' 'develop' 'env' 'MBX_SHARE_OUT_DIR=0' 'MBX_TARGET_VIEWS=0' \
             'CARGO_TERM_COLOR=always' 'CARGO_TERM_PROGRESS_WHEN=always' {setting} 'true'"
        );
        let script = script.build();
        assert!(
            script.as_str().contains(&expected),
            "{progress:?}: {}",
            script.as_str()
        );
        assert!(!script.as_str().contains("export "), "{progress:?}");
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

/// The workspace lock text from before the generator took a descriptor.
#[test]
fn workspace_lock_step_keeps_its_text() {
    let expected = r#"if command -v flock >/dev/null 2>&1; then
  flock 9
elif command -v lockf >/dev/null 2>&1; then
  lockf -s 9
elif command -v perl >/dev/null 2>&1; then
  perl -MFcntl=:flock -e 'open(my $h, ">&=", 9) or die "$!"; flock($h, LOCK_EX) or die "$!"'
else
  echo 'cargo-offload: the remote host has none of flock, lockf, and perl for the workspace lock' >&2
  exit 1
fi
"#;
    assert_eq!(lock_step(9, "workspace"), expected);
    assert!(builder().build().as_str().contains(expected));
}
