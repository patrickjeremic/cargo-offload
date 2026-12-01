//! Boundary test: the filter rules of the target copy, applied by a local
//! rsync between two temporary folders, in the form the client uses:
//! `rsync -a -H --filter='. -'` with the rules on standard input.

use std::{
    fs,
    io::Write,
    os::unix::fs::MetadataExt,
    path::Path,
    process::{Command, Stdio},
};

use offload_core::{CopySet, DocFolder, ProfileDir, TargetUnit};
use tempfile::TempDir;

const H1: &str = "1111111111111111";
const H2: &str = "2222222222222222";
const H3: &str = "3333333333333333";
const H4: &str = "4444444444444444";
const H5: &str = "5555555555555555";
const H6: &str = "6666666666666666";

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().expect("a file in a folder")).expect("create folder");
    fs::write(path, content).expect("write file");
}

/// Every file below `root`, relative to it, sorted.
fn files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).expect("read folder") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let relative = path.strip_prefix(root).expect("below the root");
                found.push(relative.to_str().expect("UTF-8").to_owned());
            }
        }
    }
    found.sort();
    found
}

/// A remote target with a build-dir layout profile, an mbx check lane, an
/// older layout profile, `doc/`, `CACHEDIR.TAG`, and the files that must
/// stay remote.
fn remote_target(root: &Path) {
    for (path, content) in [
        ("CACHEDIR.TAG", "tag"),
        (".rustc_info.json", "{}"),
        ("doc/index.html", "doc"),
        ("doc/app/index.html", "doc of app"),
        ("doc/.lock", ""),
        ("tmp/scratch", "tmp"),
        ("debug/.cargo-lock", ""),
        ("debug/.cargo-build-lock", ""),
        ("debug/.cargo-artifact-lock", ""),
        ("debug/.mbx-launcher-root", "/remote/mbx/debug"),
        ("debug/.mbx-build-script-shims/abc/mbx", "#!/bin/sh"),
        ("debug/incremental/app-1/query-cache.bin", "inc"),
        ("debug/app.d", "deps"),
        (&format!("debug/examples/demo-{H5}"), "example"),
        (&format!("debug/build/app/{H1}/fingerprint/bin-app"), "fp"),
        (&format!("debug/build/app/{H1}/out/app"), "binary"),
        (
            &format!("debug/build/kept/{H2}/fingerprint/lib-kept"),
            "remote",
        ),
        (&format!("debug/build/kept/{H2}/out/libkept.rlib"), "remote"),
        ("check/debug/.cargo-lock", ""),
        (
            &format!("check/debug/build/app/{H3}/fingerprint/lib-app"),
            "fp",
        ),
        ("check/debug/incremental/x", "inc"),
        ("old/.cargo-lock", ""),
        (&format!("old/.fingerprint/foo-{H4}/lib-foo"), "fp"),
        (&format!("old/deps/libfoo-{H4}.rlib"), "lib"),
        (&format!("old/deps/foo-{H4}.d"), "deps"),
        (&format!("old/build/foo-{H4}/output"), "out"),
        (&format!("old/.fingerprint/bar-{H6}/lib-bar"), "remote"),
        (&format!("old/deps/libbar-{H6}.rlib"), "remote"),
        (&format!("old/build/bar-{H6}/output"), "remote"),
        ("old/incremental/y", "inc"),
    ] {
        write(root, path, content);
    }
    // Cargo uplifts a binary as a hard link to its output.
    fs::hard_link(
        root.join(format!("debug/build/app/{H1}/out/app")),
        root.join("debug/app"),
    )
    .expect("hard link");
}

#[test]
fn the_copy_takes_the_profile_folders_and_keeps_local_units() {
    let temp = TempDir::new().expect("temp dir");
    let remote = temp.path().join("remote");
    let local = temp.path().join("local");
    remote_target(&remote);
    for (path, content) in [
        ("debug/.cargo-lock", "local lock"),
        ("doc/local.html", "local doc"),
        (
            &format!("debug/build/kept/{H2}/fingerprint/lib-kept"),
            "local",
        ),
        (&format!("debug/build/kept/{H2}/out/libkept.rlib"), "local"),
        (&format!("old/.fingerprint/bar-{H6}/lib-bar"), "local"),
        (&format!("old/deps/libbar-{H6}.rlib"), "local"),
    ] {
        write(&local, path, content);
    }
    let profiles = ["debug", "check/debug", "old"].map(|p| ProfileDir::parse(p).expect("profile"));
    let kept = [
        format!("debug/build/kept/{H2}"),
        format!("old/.fingerprint/bar-{H6}"),
    ]
    .map(|unit| TargetUnit::parse(&unit).expect("unit"));
    let copy = CopySet::new(&profiles, &kept, DocFolder::Sync);
    let rules = copy.rules();

    let mut rsync = Command::new("rsync")
        .args(["-a", "-H", "--filter=. -"])
        .arg(format!("{}/", remote.display()))
        .arg(format!("{}/", local.display()))
        .stdin(Stdio::piped())
        .spawn()
        .expect("rsync runs");
    rsync
        .stdin
        .take()
        .expect("piped")
        .write_all(rules.as_bytes())
        .expect("write rules");
    assert!(rsync.wait().expect("wait").success());

    let expected = [
        "CACHEDIR.TAG",
        "check/debug/build/app/3333333333333333/fingerprint/lib-app",
        "debug/.cargo-lock",
        "debug/.mbx-build-script-shims/abc/mbx",
        "debug/.mbx-launcher-root",
        "debug/app",
        "debug/app.d",
        "debug/build/app/1111111111111111/fingerprint/bin-app",
        "debug/build/app/1111111111111111/out/app",
        "debug/build/kept/2222222222222222/fingerprint/lib-kept",
        "debug/build/kept/2222222222222222/out/libkept.rlib",
        "debug/examples/demo-5555555555555555",
        "doc/app/index.html",
        "doc/index.html",
        "doc/local.html",
        "old/.fingerprint/bar-6666666666666666/lib-bar",
        "old/.fingerprint/foo-4444444444444444/lib-foo",
        "old/build/foo-4444444444444444/output",
        "old/deps/foo-4444444444444444.d",
        "old/deps/libbar-6666666666666666.rlib",
        "old/deps/libfoo-4444444444444444.rlib",
    ];
    assert_eq!(files(&local), expected);
    // The local copy from sibling worktrees takes the same files as rsync.
    let read_from = |root: &Path, path: &str| fs::read(root.join(path)).ok();
    for path in files(&remote) {
        let copied = read_from(&local, &path) == read_from(&remote, &path);
        assert_eq!(copy.includes(&path), copied, "{path}");
    }
    for folder in [
        "debug/incremental",
        "check/debug/incremental",
        "old/incremental",
    ] {
        assert!(!local.join(folder).exists(), "{folder} stays remote");
    }
    let read = |path: &str| fs::read_to_string(local.join(path)).expect("read");
    assert_eq!(
        read("debug/.cargo-lock"),
        "local lock",
        "the lock file stays local"
    );
    for kept_file in [
        format!("debug/build/kept/{H2}/fingerprint/lib-kept"),
        format!("debug/build/kept/{H2}/out/libkept.rlib"),
        format!("old/.fingerprint/bar-{H6}/lib-bar"),
        format!("old/deps/libbar-{H6}.rlib"),
    ] {
        assert_eq!(read(&kept_file), "local", "{kept_file} is a kept unit");
    }
    let inode = |path: &str| fs::metadata(local.join(path)).expect("metadata").ino();
    assert_eq!(
        inode("debug/app"),
        inode(&format!("debug/build/app/{H1}/out/app")),
        "-H keeps the uplifted binary a hard link"
    );
}
