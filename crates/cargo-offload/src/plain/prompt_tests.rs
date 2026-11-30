use std::io::Cursor;

use tempfile::TempDir;

use super::*;

fn host() -> Host {
    Host::parse("build-box".to_owned()).expect("valid host")
}

/// Asks with `answer` as the input of a terminal `terminal`, and returns
/// the result and the text that the prompt showed.
fn ask(terminal: Terminal, answer: &str) -> (Result<(), PlainError>, String) {
    let mut shown = Vec::new();
    let result =
        RustupPrompt::new(terminal, Cursor::new(answer.as_bytes()), &mut shown).ask(&host());
    (result, String::from_utf8(shown).expect("UTF-8 question"))
}

const QUESTION: &str = "cargo-offload: build-box has no rustup. Install rustup into \
                        ~/.cache/cargo-offload/rustup on build-box? [y/N] ";

#[test]
fn the_prompt_installs_on_yes_only_and_defaults_to_no() {
    let (result, shown) = ask(Terminal::Interactive, "y\n");
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(shown, QUESTION);

    for answer in ["\n", "", "n\n", "maybe\n"] {
        let (result, shown) = ask(Terminal::Interactive, answer);
        assert!(
            matches!(&result, Err(PlainError::Declined(host)) if host == "build-box"),
            "{answer:?}: {result:?}"
        );
        assert_eq!(shown, QUESTION);
    }
}

#[test]
fn without_a_terminal_the_prompt_asks_nothing_and_stops() {
    let (result, shown) = ask(Terminal::Absent, "y\n");
    let error = result.expect_err("nobody to ask");
    assert!(
        matches!(&error, PlainError::NoTerminal(host) if host == "build-box"),
        "{error:?}"
    );
    assert!(shown.is_empty(), "no question without a terminal");
    assert!(
        error
            .to_string()
            .contains("run the command once in a terminal and answer y"),
        "{error}"
    );
}

#[test]
fn a_toolchain_file_in_the_worktree_above_the_current_folder_selects_it() {
    let root = TempDir::new().expect("temp dir");
    let worktree = root.path().join("repo");
    let current = worktree.join("crates/app");
    fs::create_dir_all(&current).expect("folders");
    // Above the worktree, and a folder of the same name: neither counts.
    fs::write(root.path().join("rust-toolchain.toml"), "").expect("outer file");
    fs::create_dir(current.join("rust-toolchain")).expect("folder");
    assert_eq!(
        toolchain_source(&worktree, &current).expect("look"),
        ToolchainSource::Stable
    );

    for name in TOOLCHAIN_FILES {
        let file = worktree.join(name);
        fs::write(&file, "[toolchain]\nchannel = \"1.99.0\"\n").expect("file");
        assert_eq!(
            toolchain_source(&worktree, &current).expect("look"),
            ToolchainSource::ProjectFile,
            "{name}"
        );
        fs::remove_file(file).expect("remove");
    }
}
