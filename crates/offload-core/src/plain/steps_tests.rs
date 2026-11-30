use super::*;
use crate::{RemoteScript, ScriptCommand};

fn steps(toolchain: ToolchainSource, install: RustupInstall) -> PlainSteps {
    let work_dir = ShellWord::home_path(".cache/cargo-offload/ws/0123/src/app").expect("path");
    PlainSteps::new(".cache/cargo-offload", work_dir, toolchain, install).expect("relative root")
}

/// The text of a script with `step` as its only guard. The step text is
/// private to the script module, so the tests read it from a script.
fn script_with(step: ScriptStep) -> String {
    RemoteScript::builder(
        ShellWord::quote("ws").expect("word"),
        ShellWord::quote("ws/src").expect("word"),
        ScriptCommand::new(ShellWord::quote("cargo").expect("word")),
    )
    .guard(step)
    .build()
    .as_str()
    .to_owned()
}

#[test]
fn guard_answers_missing_rustup_only_without_both_rustups_and_without_a_yes() {
    let asking = script_with(steps(ToolchainSource::Stable, RustupInstall::Ask).guard());
    assert!(asking.contains(
        "plain_rustup=\"$HOME\"/'.cache/cargo-offload/rustup'\n\
         plain_own=\n\
         if ! command -v rustup >/dev/null 2>&1; then\n  \
         plain_own=1\n  \
         if [ ! -x \"$plain_rustup/cargo/bin/rustup\" ]; then\n    \
         printf '%s\\n' 'cargo-offload missing rustup'\n    \
         exit 0\n  \
         fi\n\
         fi\n"
    ));

    let approved = script_with(steps(ToolchainSource::Stable, RustupInstall::Approved).guard());
    assert!(approved.contains("if ! command -v rustup >/dev/null 2>&1; then\n  plain_own=1\nfi\n"));
    assert!(!approved.contains("missing rustup"));
}

#[test]
fn rustup_step_installs_only_after_a_yes_and_downloads_with_the_limits_of_d049() {
    let asking = script_with(steps(ToolchainSource::Stable, RustupInstall::Ask).rustup());
    assert!(asking.contains(
        "if [ -n \"$plain_own\" ]; then\n  \
         RUSTUP_HOME=$plain_rustup/home\n  \
         PATH=$plain_rustup/cargo/bin:$PATH\n  \
         export RUSTUP_HOME PATH\nfi\n"
    ));
    for tool in ["curl", "wget", "rustup-init", RUSTUP_PHASE_LINE] {
        assert!(!asking.contains(tool), "{tool}");
    }

    let approved = script_with(steps(ToolchainSource::Stable, RustupInstall::Approved).rustup());
    // D-049: a connect timeout of 30 s, a stop after 60 s without
    // progress, no total limit, and no retry.
    assert!(approved.contains(
        "          curl --proto =https --tlsv1.2 --fail --silent --show-error --location \
         --connect-timeout 30 --speed-limit 1 --speed-time 60 --output \"$plain_init\" \
         -- \"$plain_url\" </dev/null 8>&-\n"
    ));
    assert!(approved.contains(
        "          wget --quiet --connect-timeout=30 --read-timeout=60 --tries=1 \
         --output-document=\"$plain_init\" -- \"$plain_url\" </dev/null 8>&-\n"
    ));
    for unlimited in ["--max-time", "--retry", "--timeout=", "--dns-timeout"] {
        assert!(!approved.contains(unlimited), "{unlimited}");
    }
    assert!(approved.contains(
        "        RUSTUP_HOME=$plain_rustup/home CARGO_HOME=$plain_rustup/cargo \"$plain_init\" -y \
         --no-modify-path --default-toolchain none </dev/null 8>&-\n"
    ));
    assert!(approved.contains("    } 8>>\"$plain_rustup/lock\"\n"));
    assert!(approved.contains(&format!("echo '{RUSTUP_PHASE_LINE}' >&2\n")));
}

#[test]
fn toolchain_step_selects_stable_without_a_toolchain_file() {
    let stable = script_with(steps(ToolchainSource::Stable, RustupInstall::Ask).toolchain());
    assert!(stable.contains(&format!(
        "plain_dir=\"$HOME\"/'.cache/cargo-offload/ws/0123/src/app'\n\
         RUSTUP_TOOLCHAIN=stable\nexport RUSTUP_TOOLCHAIN\n\
         if ! plain_cargo=$(cd -- \"$plain_dir\" && RUSTUP_AUTO_INSTALL=0 rustup which cargo \
         2>/dev/null); then\n  \
         echo '{TOOLCHAIN_PHASE_LINE}' >&2\n  \
         (cd -- \"$plain_dir\" && rustup toolchain install --no-self-update stable) </dev/null\n  \
         plain_cargo=$(cd -- \"$plain_dir\" && rustup which cargo)\n\
         fi\n\
         PATH=${{plain_cargo%/*}}:$PATH\nexport PATH\n"
    )));

    let file = script_with(steps(ToolchainSource::ProjectFile, RustupInstall::Ask).toolchain());
    assert!(file.contains("unset RUSTUP_TOOLCHAIN\nif ! plain_cargo="));
    assert!(file.contains("rustup toolchain install --no-self-update) </dev/null\n"));
    assert!(!file.contains("stable"));
}

#[test]
fn the_prompt_installs_only_on_yes_and_asks_only_a_terminal() {
    let decide = |answer: &str| {
        RustupDecision::decide(Terminal::Interactive, || Ok::<_, ()>(answer.to_owned()))
    };
    for yes in ["y\n", "Y\n", "yes\n", " YES \n", "y"] {
        assert_eq!(decide(yes), Ok(RustupDecision::Install), "{yes:?}");
    }
    for no in ["", "\n", "n\n", "no\n", "yess\n", "ja\n", "y y\n"] {
        assert_eq!(decide(no), Ok(RustupDecision::Declined), "{no:?}");
    }
    let mut asked = false;
    let absent = RustupDecision::decide(Terminal::Absent, || {
        asked = true;
        Ok::<_, ()>("y\n".to_owned())
    });
    assert_eq!(absent, Ok(RustupDecision::NoTerminal));
    assert!(!asked, "nobody to ask without a terminal");
    assert_eq!(
        RustupDecision::decide(Terminal::Interactive, || Err::<String, _>("closed")),
        Err("closed")
    );
}
