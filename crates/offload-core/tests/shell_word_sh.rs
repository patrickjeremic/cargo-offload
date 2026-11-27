//! Boundary test: `sh` reads each quoted word back as the original string.

use std::process::Command;

use offload_core::ShellWord;

/// Runs `printf %s <word>` in `sh` and returns its output.
fn sh_round_trip(value: &str) -> String {
    let word = ShellWord::quote(value).expect("test values have no NUL byte");
    let output = Command::new("sh")
        .arg("-c")
        .arg(format!("printf %s {word}"))
        .output()
        .expect("sh runs");
    assert!(output.status.success(), "sh failed for {value:?}");
    String::from_utf8(output.stdout).expect("sh prints the UTF-8 input back")
}

#[test]
fn sh_reads_quoted_words_back_unchanged() {
    let values = [
        "",
        "plain",
        "two words",
        "'",
        "''",
        "it's",
        "end'",
        "'start",
        "a\nb\n",
        "\t tab",
        "$HOME ${x} $(id) `id`",
        "back\\slash \\' \\\\",
        "\"double\"",
        "glob * ? [a]",
        "; | & < > ( ) { } # ~ !",
        "-n",
        "--",
        "%s %d",
        "ü € 漢字 🦀",
        "\u{1}\u{7f}",
    ];
    for value in values {
        assert_eq!(sh_round_trip(value), value, "round trip of {value:?}");
    }
}

#[test]
fn sh_reads_a_home_path_as_the_same_path_after_cd() {
    let word = ShellWord::home_path(".cache/it's $x").expect("relative path");
    let output = Command::new("sh")
        .arg("-c")
        .arg(format!("cd /; printf %s {word}"))
        .env("HOME", "/home/some one")
        .output()
        .expect("sh runs");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"/home/some one/.cache/it's $x");
}
