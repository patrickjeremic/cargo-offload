use std::os::unix::fs::PermissionsExt;

use tempfile::TempDir;

use super::*;

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().expect("a file in a folder")).expect("create folder");
    fs::write(path, content).expect("write file");
}

/// A local `cargo metadata` that lists the workspace `workspace` with its
/// one package, or the package of the `--manifest-path` it gets, each
/// without path dependencies.
fn fake_cargo(path: &Path, workspace: &Path) {
    let workspace = workspace.to_str().expect("UTF-8 temp path");
    write(
        path,
        &format!(
            r#"#!/bin/sh
manifest=
while [ "$#" -gt 0 ]; do
  case $1 in --manifest-path) manifest=$2; shift ;; esac
  shift
done
if [ -n "$manifest" ]; then
  root=${{manifest%/Cargo.toml}}
else
  root='{workspace}'
fi
printf '{{"workspace_root":"%s","packages":[{{"manifest_path":"%s/Cargo.toml","dependencies":[]}}]}}\n' "$root" "$root"
"#
        ),
    );
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// The `[patch]` entries with a `path` of the workspace root manifest, of
/// a `.cargo/config.toml` above the folder of the call, of the
/// `CARGO_HOME` configuration, and of a `--config` value, each relative to
/// the folder that Cargo resolves it from, become outside paths when they
/// lie outside the worktree.
#[test]
fn patched_folders_outside_the_worktree_are_outside_paths() {
    let temp = TempDir::new().expect("temp dir");
    let root = fs::canonicalize(temp.path()).expect("canonical temp dir");
    let worktree = root.join("ws");
    write(
        &worktree.join("Cargo.toml"),
        "[package]\nname = \"ws\"\n\n[patch.crates-io]\nfoo = { path = \"../foo\" }\n",
    );
    write(
        &root.join(".cargo/config.toml"),
        "[patch.crates-io]\nbar = { path = \"bar\" }\n",
    );
    let cargo_home = root.join("home/.cargo");
    write(
        &cargo_home.join("config.toml"),
        "[patch.crates-io.baz]\npath = \"baz\"\n",
    );
    let cargo = root.join("cargo");
    fake_cargo(&cargo, &worktree);

    let args = TargetArgs::parse(
        "",
        [
            "build",
            "--config",
            "patch.crates-io.inside.path = \"vendor/inside\"",
            "--config=patch.crates-io.qux.path = \"../qux\"",
        ],
    )
    .expect("no NUL byte");
    let items = outside_items(cargo.as_os_str(), &worktree, &worktree, &cargo_home, &args)
        .expect("outside paths");
    let expected: Vec<PathBuf> = ["bar", "foo", "home/baz", "qux"]
        .iter()
        .map(|folder| root.join(folder))
        .collect();
    assert_eq!(items.items(), expected);
}
