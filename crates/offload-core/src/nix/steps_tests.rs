use std::path::Path;

use super::*;
use crate::{ClientId, RemoteScript, ScriptBuilder};

const DRV: &str = "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell.drv";

fn worktree() -> WorktreeKey {
    WorktreeKey::new(ClientId::from_bytes([7; 16]), Path::new("/home/me/project")).expect("key")
}

/// The text of a script with `step` as its only guard. The step text is
/// private to the script module, so the tests read it from a script.
fn script_with(step: ScriptStep) -> String {
    builder().guard(step).build().as_str().to_owned()
}

fn builder() -> ScriptBuilder {
    RemoteScript::builder(
        ShellWord::quote("ws").expect("word"),
        ShellWord::quote("ws/src").expect("word"),
        ScriptCommand::new(ShellWord::quote("cargo").expect("word")),
    )
}

fn steps(root: &str) -> NixSteps {
    let drv = StoreDerivation::parse(DRV).expect("valid derivation");
    NixSteps::new(root, &worktree(), &drv).expect("no NUL byte")
}

#[test]
fn derivation_parse_rejects_paths_that_are_no_store_derivations() {
    for path in [
        "nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell.drv",
        "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell",
        "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxe-nix-shell.drv",
        "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkx-nix-shell.drv",
        "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-.drv",
        "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-.hidden.drv",
        "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-a b.drv",
        "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell.drv\n",
        "/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell.drv/x",
        "",
    ] {
        assert!(StoreDerivation::parse(path).is_err(), "{path:?}");
    }
    let drv = StoreDerivation::parse("/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-a+b_c-1.2?=.drv")
        .expect("all store name characters");
    assert_eq!(drv.hash(), "0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc");
}

#[test]
fn guard_checks_the_profile_then_the_store_and_answers_stale_env() {
    let text = script_with(steps(".cache/cargo-offload").guard());
    assert!(text.contains(
        "nix_env=\"$HOME\"/'.cache/cargo-offload/envs/v1/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc'\n\
         nix_job=\n\
         if [ ! -e \"$nix_env/profile\" ]; then\n"
    ));
    assert!(text.contains(&format!(
        "  if ! nix-store --check-validity '{DRV}' </dev/null >/dev/null 2>&1; then\n    \
         printf '%s\\n' 'cargo-offload stale env'\n    exit 0\n  fi\n"
    )));
}

#[test]
fn guard_starts_the_build_in_the_background_under_the_env_lock() {
    let text = script_with(steps(".cache/cargo-offload").guard());
    for expected in [
        &format!(
            "      (\n{}      ) &\n      wait \"$!\"\n      if {}; then break; fi\n",
            lock_exec_step(8, "dev shell"),
            lock_holds_file(8, "\"$nix_env/lock\"")
        ),
        "    done\n    if [ -e \"$nix_env/profile\" ]; then exit 0; fi\n",
        "  exec flock 8\n",
        &format!(
            "    nix develop '{DRV}' --profile \"$nix_env/profile\" -c true </dev/null 8>&- &\n    \
             wait \"$!\"\n  ) </dev/null >/dev/null 8>>\"$nix_env/lock\" 9>&- &\n  nix_job=$!\n"
        ),
        "    trap 'kill -s TERM \"${!:-}\" 2>/dev/null || :; wait \"${!:-}\" 2>/dev/null || :; \
         exit 1' USR1\n",
        "  fi\n  {\nif [ -n \"${nix_job:-}\" ]; then\n  kill -s USR1 \"$nix_job\" \
         2>/dev/null || :\n  wait \"$nix_job\" 2>/dev/null || :\nfi\n  } 9>&- || :\n}\n",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
}

#[test]
fn realise_waits_for_the_build_job_then_links_the_workspace() {
    let text = script_with(steps(".cache/cargo-offload").realise());
    for expected in [
        "if [ -n \"${nix_job:-}\" ]; then\n  nix_rc=0\n  wait \"$nix_job\" || nix_rc=$?\n  \
         nix_job=\n",
        "    exit \"$nix_rc\"\n",
        &format!(
            "  {{\n    while :; do\n{}      if {}; then break; fi\n",
            lock_step(8, "dev shell"),
            lock_holds_file(8, "\"$nix_env/lock\"")
        ),
        "    done\n    if [ ! -e \"$nix_env/profile\" ]; then\n",
        "  flock 8\n",
        &format!(
            "      nix develop '{DRV}' --profile \"$nix_env/profile\" -c true </dev/null 8>&-\n"
        ),
        "  } 8>>\"$nix_env/lock\"\n",
        "touch -- \"$nix_env/last-use\"\n",
        &format!(
            "ln -s -- '../../envs/v1/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc/profile' \
             \"$HOME\"/'.cache/cargo-offload/ws/{}/env'\n",
            worktree().as_str()
        ),
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
}

#[test]
fn root_with_shell_syntax_stays_one_word() {
    let text = script_with(steps("it's $HOME").realise());
    assert!(
        text.contains(
            "nix_env=\"$HOME\"/'it'\\''s $HOME/envs/v1/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc'\n"
        )
    );
}

#[test]
fn prefix_enters_the_profile_by_its_home_path() {
    let script = builder()
        .command_prefix(steps("root").command_prefix())
        .build();
    assert!(script.as_str().contains(
        "\n'nix' 'develop' \"$HOME\"/'root/envs/v1/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc/profile' '-c' \
         'env' 'MBX_SHARE_OUT_DIR=0' 'MBX_TARGET_VIEWS=0' 'CARGO_TERM_COLOR=always' \
         'CARGO_TERM_PROGRESS_WHEN=always' 'CARGO_TERM_PROGRESS_WIDTH=100' 'cargo' </dev/null 9>&- &\n"
    ));
}
