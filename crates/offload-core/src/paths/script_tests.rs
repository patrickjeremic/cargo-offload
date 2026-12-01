use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

use super::*;
use crate::{ClientId, RemoteScript, ScriptBuilder};

fn key() -> WorktreeKey {
    WorktreeKey::new(ClientId::from_bytes([7; 16]), Path::new("/home/me/project")).expect("key")
}

fn same_paths(cargo_home: &str, worktree: &str) -> Result<SamePaths, LocalPathError> {
    SamePaths::new(
        Path::new(cargo_home),
        None,
        Path::new(worktree),
        &[],
        "crates/app",
        ".cache/cargo-offload",
        &key(),
    )
}

fn builder() -> ScriptBuilder {
    RemoteScript::builder(
        ShellWord::quote("ws").expect("word"),
        ShellWord::quote("ws/src").expect("word"),
        ScriptCommand::new(ShellWord::quote("cargo").expect("word")),
    )
}

fn script(paths: SamePaths) -> String {
    builder()
        .command_prefix(ScriptCommand::new(ShellWord::quote("nix").expect("word")))
        .same_paths(paths)
        .build()
        .as_str()
        .to_owned()
}

fn problem(result: Result<SamePaths, LocalPathError>) -> LocalPathProblem {
    result.expect_err("an invalid path").problem()
}

#[test]
fn local_paths_are_normalized_or_refused() {
    let text = script(same_paths("/home/me/./.cargo/", "//home/me/project").expect("valid"));
    assert!(text.contains(
        "'env' 'MBX_SHARE_OUT_DIR=0' 'MBX_TARGET_VIEWS=0' 'CARGO_TERM_COLOR=always' \
         'CARGO_TERM_PROGRESS_WHEN=always' 'CARGO_TERM_PROGRESS_WIDTH=100' \
         'CARGO_HOME=/home/me/.cargo' 'cargo'"
    ));
    assert!(text.contains("\nl2='\\''/home/me/project'\\''\n"));
    assert!(text.contains("\ndir='\\''/home/me/project/crates/app'\\''\n"));
    // The remote work tree is a home path, so it stays valid after the
    // script changes to the work folder.
    let key = key();
    let key = key.as_str();
    assert!(text.contains(&format!(
        "\nr2=\"$HOME\"/'\\''.cache/cargo-offload/ws/{key}/src'\\''\n"
    )));

    for (cargo_home, worktree, expected) in [
        ("home/.cargo", "/p", LocalPathProblem::Relative),
        (
            "/home/.cargo",
            "/home/me/../p",
            LocalPathProblem::ParentFolder,
        ),
        ("/", "/p", LocalPathProblem::Root),
        ("/home/.cargo", "/", LocalPathProblem::Root),
    ] {
        assert_eq!(problem(same_paths(cargo_home, worktree)), expected);
    }
    let not_utf8 = Path::new(OsStr::from_bytes(b"/home/\xff"));
    let result = SamePaths::new(
        not_utf8,
        None,
        Path::new("/p"),
        &[],
        "",
        "root",
        &self::key(),
    );
    assert_eq!(problem(result), LocalPathProblem::NotUtf8);
    let result = SamePaths::new(
        Path::new("/c"),
        None,
        Path::new("/p"),
        &[],
        "",
        "/abs",
        &self::key(),
    );
    assert_eq!(
        problem(result),
        LocalPathProblem::RemotePath(QuoteError::AbsoluteHomePath)
    );
}

#[test]
fn values_with_shell_syntax_stay_one_word() {
    let text = script(same_paths("/home/it's $HOME/.cargo", "/p").expect("valid"));
    assert!(text.contains("'CARGO_HOME=/home/it'\\''s $HOME/.cargo' 'cargo'"));
    assert!(text.contains("  paths_dir='/home/it'\\''s $HOME/.cargo'\n"));
}

#[test]
fn plain_mode_mirrors_rustup_and_rewrites_its_environment() {
    let text = script(
        SamePaths::new(
            Path::new("/home/me/.cargo"),
            Some(Path::new("/home/me/.rustup")),
            Path::new("/home/me/project"),
            &[],
            "crates/app",
            ".cache/cargo-offload",
            &key(),
        )
        .expect("valid paths"),
    );
    for expected in [
        "np=3\n",
        "paths_rustup_local='\\''/home/me/.rustup'\\''\n",
        "paths_rustup_remote=${RUSTUP_HOME:-$HOME/.rustup}\n",
        "l3='\\''/home/me/.rustup'\\''\nr3=$paths_rustup_remote\n",
        "if [ \"$l\" != \"$r\" ]; then\n    mount --rbind \"$r\" \"$root$l\"\n",
        "RUSTUP_HOME=$paths_rustup_local\n",
        "PATH=$paths_rustup_local${paths_first#\"$paths_rustup_remote\"}:$PATH\n",
        "export RUSTUP_HOME PATH\n",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
}

/// The namespace comes first, then the direct method, then none; each
/// failed namespace step names its reason.
#[test]
fn selection_tries_the_namespace_then_the_direct_path() {
    let text = script(same_paths("/home/me/.cargo", "/home/me/project").expect("valid"));
    let order = [
        "paths_method=none\n",
        "mkdir -p -- \"$ws/root\" \"$HOME\"/'.cache/cargo-offload/cargo-home'\n",
        "if ! command -v unshare >/dev/null 2>&1; then\n  paths_reason=no-unshare\n",
        "elif ! unshare --map-root-user --mount --propagation=unchanged true </dev/null \
         2>/dev/null; then\n  paths_reason=userns\n",
        "  unshare --map-root-user --mount sh -c \"$paths_setup\" sh \"$ws\" \"$paths_uid\" \
         \"$paths_gid\" probe </dev/null 2>/dev/null || paths_rc=$?\n",
        "  0) paths_method=namespace\n  ;;\n  80) paths_reason=host-path\n  ;;\n  \
         81) paths_reason=map-user\n  ;;\n  *) paths_reason=mount\n  ;;\n  esac\n",
        "paths_tmp=\nif [ \"$paths_method\" = namespace ]; then\n  \
         if paths_tmp=$(mktemp -d /var/tmp/cargo-offload.XXXXXXXX 2>/dev/null); then\n    \
         TMPDIR=$paths_tmp\n    export TMPDIR\n  else\n    paths_tmp=\n",
        "if [ \"$paths_method\" = none ]; then\n  paths_dir='/home/me/.cargo'\n",
        "    if mkdir -p -- '/home/me/.cargo' 2>/dev/null; then\n      paths_method=direct\n",
        "} >/dev/null 9>&-\n",
        "cd -- 'ws/src'\n",
        "  printf '%s\\n' 'cargo-offload ready namespace'\nelse\n  \
         printf '%s %s %s\\n' 'cargo-offload ready' \"$paths_method\" \"$paths_reason\"\n",
        "namespace) unshare --map-root-user --mount sh -c \"$paths_setup\" sh \"$ws\" \
         \"$paths_uid\" \"$paths_gid\" run 'nix' 'env' 'MBX_SHARE_OUT_DIR=0' \
         'MBX_TARGET_VIEWS=0' 'CARGO_TERM_COLOR=always' 'CARGO_TERM_PROGRESS_WHEN=always' \
         'CARGO_TERM_PROGRESS_WIDTH=100' 'CARGO_HOME=/home/me/.cargo' 'cargo' </dev/null 9>&- & ;;\n",
        "direct) 'nix' 'env' 'MBX_SHARE_OUT_DIR=0' 'MBX_TARGET_VIEWS=0' \
         'CARGO_TERM_COLOR=always' 'CARGO_TERM_PROGRESS_WHEN=always' \
         'CARGO_TERM_PROGRESS_WIDTH=100' 'CARGO_HOME=/home/me/.cargo' 'cargo' </dev/null 9>&- & ;;\n",
        "*) 'nix' 'env' 'MBX_SHARE_OUT_DIR=0' 'MBX_TARGET_VIEWS=0' 'CARGO_TERM_COLOR=always' \
         'CARGO_TERM_PROGRESS_WHEN=always' 'CARGO_TERM_PROGRESS_WIDTH=100' 'cargo' \
         </dev/null 9>&- & ;;\nesac\nc=$!\n",
    ];
    let mut rest = text.as_str();
    for expected in order {
        let index = rest
            .find(expected)
            .unwrap_or_else(|| panic!("missing {expected:?} after the earlier parts in\n{text}"));
        rest = &rest[index + expected.len()..];
    }
}

/// The single exit trap removes the `TMPDIR` of the namespace; without a
/// namespace attempt there is nothing to remove.
#[test]
fn the_exit_trap_removes_the_namespace_tmpdir() {
    let text = script(same_paths("/home/me/.cargo", "/home/me/project").expect("valid"));
    assert!(text.contains(
        "  fi\n  {\nif [ -n \"${paths_tmp:-}\" ]; then\n  rm -rf -- \"$paths_tmp\"\n\
         fi\n  } 9>&- || :\n}\n"
    ));
    let text = script(same_paths("/home/me/project/.cargo", "/home/me/project").expect("valid"));
    assert!(!text.contains("exit_cleanup"));
}

#[test]
fn nested_paths_skip_the_namespace() {
    for (cargo_home, worktree) in [
        ("/home/me/project/.cargo", "/home/me/project"),
        ("/home/me", "/home/me/project"),
        ("/home/me/project", "/home/me/project"),
    ] {
        let text = script(same_paths(cargo_home, worktree).expect("valid"));
        assert!(text.contains("paths_method=none\npaths_reason=nested-paths\n"));
        assert!(!text.contains("unshare"), "{cargo_home} {worktree}");
    }
    let text = script(same_paths("/home/me/project-cargo", "/home/me/project").expect("valid"));
    assert!(
        text.contains("unshare"),
        "a common name prefix is not nesting"
    );
}

/// Every command of the setup that creates a folder, a file, or a link
/// names a target under the new root or under the upper `tmpfs`, never a
/// path of the host.
#[test]
fn the_setup_creates_entries_only_under_the_new_root() {
    let creating: Vec<&str> = SETUP
        .lines()
        .map(str::trim)
        .filter(|line| {
            ["mkdir ", "ln ", "touch "]
                .iter()
                .any(|tool| line.starts_with(tool))
        })
        .collect();
    assert_eq!(creating.len(), 9, "{creating:?}");
    let derived = [
        "\"$target\"",
        "\"$upper\"",
        "\"$layer\"",
        "\"$layer/upper\"",
        "\"$layer/work\"",
    ];
    for line in creating {
        let target = line.rsplit(' ').next().expect("a target");
        assert!(
            target.starts_with("\"$root") || derived.contains(&target),
            "{line}"
        );
    }
    for definition in [
        "\n  target=$root/${entry##*/}\n",
        "\nupper=$root/.cargo-offload-upper\n",
        "\n  layer=$upper/$n\n",
    ] {
        assert!(SETUP.contains(definition), "{definition:?}");
    }
}
