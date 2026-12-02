//! Boundary test: the manifest of the target report (D-019), run in a
//! local `sh` through the bootstrap. A stand-in `sha256sum` logs the files
//! that it hashes, so the test sees the hash cache work.
//!
//! The scope `Changed` counts from the oldest call marker by the change
//! time (ctime) of the files, which no test can set. The test therefore
//! waits until the clock of the file system has moved past the files that
//! stay unchanged, changes one file, and dates the marker of an earlier
//! call by the ctime of that file.

use std::{
    env, fs,
    io::Write,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use offload_core::{
    BOOTSTRAP_COMMAND, CallTime, ManifestScope, RemoteScript, ReportMarker, ScriptCommand,
    ShellWord, TargetArgs, TargetReport, TargetReportStep,
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

mod support;
use support::ProcessGroup;

const SYNCED_CALL: u64 = 5;
const EARLIER_CALL: u64 = 20;
const THIS_CALL: u64 = 30;

/// The file that changes between the calls.
const CHANGED: &str = "debug/deps/libapp-1111111111111111.rlib";

/// The files that the manifest lists, relative to the target folder.
const LISTED: [&str; 10] = [
    "CACHEDIR.TAG",
    "check/debug/deps/libz-3333333333333333.rlib",
    "debug/.fingerprint/notes/info",
    "debug/.mbx-launcher-root",
    "debug/app",
    "debug/build/app/2222222222222222/out/gen.rs",
    CHANGED,
    "debug/deps/with space.txt",
    "debug/examples/demo-4444444444444444",
    "doc/index.html",
];

/// The files that the copy does not take, and the names that the manifest
/// cannot carry: a newline, a `\`, and a byte outside ASCII.
const UNLISTED: [&str; 9] = [
    "debug/.cargo-lock",
    "check/debug/.cargo-lock",
    "debug/.hidden",
    "debug/incremental/app/query",
    "debug/deps/bad\nname",
    "debug/deps/back\\slash",
    "debug/deps/caf\u{e9}",
    "doc/.lock",
    "tmp/scratch",
];

fn word(value: &str) -> ShellWord {
    ShellWord::quote(value).expect("test values have no NUL byte")
}

fn path_word(path: &Path) -> ShellWord {
    ShellWord::quote_os(path.as_os_str()).expect("temp paths are UTF-8")
}

fn find_tool(name: &str) -> PathBuf {
    let path = env::var_os("PATH").expect("PATH names the shell tools");
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("{name} is on PATH"))
}

fn ctime(path: &Path) -> SystemTime {
    let metadata = fs::symlink_metadata(path).expect("metadata");
    let secs = u64::try_from(metadata.ctime()).expect("after the epoch");
    let nanos = u32::try_from(metadata.ctime_nsec()).expect("a fraction");
    UNIX_EPOCH + Duration::new(secs, nanos)
}

/// A work tree with the target folder `target`, the workspace folder, and
/// the stand-in `sha256sum`.
struct Host {
    _temp: TempDir,
    root: PathBuf,
}

impl Host {
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let root = fs::canonicalize(temp.path()).expect("canonical");
        let bin = root.join("bin");
        fs::create_dir(&bin).expect("bin");
        let stand_in = bin.join("sha256sum");
        fs::write(
            &stand_in,
            format!(
                "#!{}\nfor a in \"$@\"; do [ \"$a\" = -- ] || printf '%s\\n' \"$a\"; done \
                 >>'{}'\nexec '{}' \"$@\"\n",
                find_tool("sh").display(),
                root.join("hashed").display(),
                find_tool("sha256sum").display(),
            ),
        )
        .expect("stand-in");
        fs::set_permissions(&stand_in, fs::Permissions::from_mode(0o755)).expect("chmod");
        for (index, path) in LISTED.iter().chain(&UNLISTED).enumerate() {
            let path = root.join("tree/target").join(path);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
            fs::write(&path, format!("content {index}")).expect("write");
        }
        Self { _temp: temp, root }
    }

    fn target(&self, path: &str) -> PathBuf {
        self.root.join("tree/target").join(path)
    }

    /// Runs a call with a manifest of `scope`, and returns its manifest as
    /// lines `<path> <hash> <size> <nanoseconds>`, and the files that the
    /// call hashed.
    fn run(&self, scope: ManifestScope) -> (Vec<String>, Vec<String>) {
        let marker = ReportMarker::new([0x3c; 16]);
        let tree = self.root.join("tree");
        let args = TargetArgs::parse("", ["build", "--target-dir", "target"]).expect("args");
        let script = RemoteScript::builder(
            path_word(&self.root.join("ws")),
            path_word(&tree),
            ScriptCommand::new(word("true")),
        )
        .target_report(TargetReportStep::new(
            marker.clone(),
            path_word(&tree),
            CallTime::from_nanos(THIS_CALL),
            Some(CallTime::from_nanos(SYNCED_CALL)),
            args,
            scope,
        ))
        .build();

        let path = env::join_paths(
            [self.root.join("bin")]
                .into_iter()
                .chain(env::split_paths(&env::var_os("PATH").expect("PATH"))),
        )
        .expect("PATH");
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(BOOTSTRAP_COMMAND)
            .env("PATH", path)
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .expect("sh runs");
        let group = ProcessGroup::new(&child);
        let mut stdin = child.stdin.take().expect("piped");
        stdin
            .write_all(&script.stdin_prefix())
            .expect("write script");
        let output = child.wait_with_output().expect("wait");
        group.disarm();
        drop(stdin);
        assert!(output.status.success(), "{output:?}");

        let start = output
            .stdout
            .windows(marker.as_bytes().len())
            .position(|window| window == marker.as_bytes())
            .expect("a report");
        let report =
            TargetReport::parse(&output.stdout[start + marker.as_bytes().len()..]).expect("report");
        let mut manifest: Vec<String> = report
            .manifest()
            .iter()
            .map(|file| {
                let stamp = file.stamp();
                format!(
                    "{} {} {} {}",
                    file.path(),
                    file.hash(),
                    stamp.size,
                    stamp.modified.get()
                )
            })
            .collect();
        manifest.sort();

        let log = self.root.join("hashed");
        let mut hashed: Vec<String> = fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        hashed.sort();
        let _ = fs::remove_file(&log);
        (manifest, hashed)
    }

    /// The manifest line of `path` as the file is now.
    fn expected(&self, path: &str) -> String {
        let file = self.target(path);
        let content = fs::read(&file).expect("read");
        let hash: String = Sha256::digest(&content)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let metadata = fs::metadata(&file).expect("metadata");
        let nanos = metadata
            .modified()
            .expect("time")
            .duration_since(UNIX_EPOCH)
            .expect("after the epoch")
            .as_nanos();
        format!("{path} {hash} {} {nanos}", content.len())
    }
}

/// The first call lists and hashes every file that the copy takes. After
/// one change, a call that lists the changed files hashes only that file,
/// and a call that lists all files takes the others from the hash cache.
#[test]
fn the_manifest_lists_the_copy_and_hashes_only_new_content() {
    let host = Host::new();
    let all_listed: Vec<String> = LISTED.iter().map(|path| (*path).to_owned()).collect();

    println!("step: a call with every file");
    let (manifest, hashed) = host.run(ManifestScope::All);
    let expected: Vec<String> = LISTED.iter().map(|path| host.expected(path)).collect();
    assert_eq!(manifest, expected);
    assert_eq!(hashed, all_listed);

    println!("step: wait until the file system clock passes the unchanged files");
    let newest = LISTED
        .iter()
        .map(|path| ctime(&host.target(path)))
        .max()
        .expect("files");
    let probe = host.root.join("probe");
    while {
        fs::write(&probe, "").expect("probe");
        ctime(&probe) <= newest
    } {}
    fs::write(host.target(CHANGED), "a new build").expect("change");
    let marker = host.root.join("ws/calls").join(EARLIER_CALL.to_string());
    fs::write(&marker, "").expect("marker of an earlier call");
    fs::File::options()
        .write(true)
        .open(&marker)
        .and_then(|file| file.set_modified(ctime(&host.target(CHANGED))))
        .expect("date the marker");

    println!("step: a call with the changed files");
    let (manifest, hashed) = host.run(ManifestScope::Changed);
    assert_eq!(manifest, [host.expected(CHANGED)]);
    assert_eq!(hashed, [CHANGED]);

    println!("step: a call with every file, from the hash cache");
    let (manifest, hashed) = host.run(ManifestScope::All);
    let expected: Vec<String> = LISTED.iter().map(|path| host.expected(path)).collect();
    assert_eq!(manifest, expected);
    assert!(hashed.is_empty(), "{hashed:?}");
    let cache = fs::read_to_string(host.root.join("ws/hashes")).expect("hash cache");
    assert_eq!(
        cache.lines().count(),
        LISTED.len(),
        "one line for each file"
    );
}

/// A manifest-free report lists and hashes no file and writes no hash
/// cache, and the report still parses; the metadata and unit settlement of
/// the same report are covered by the report tests (D-060).
#[test]
fn a_manifest_free_report_lists_and_hashes_nothing() {
    let host = Host::new();
    let (manifest, hashed) = host.run(ManifestScope::None);
    assert!(manifest.is_empty(), "no `file` line: {manifest:?}");
    assert!(hashed.is_empty(), "no `sha256sum` call: {hashed:?}");
    assert!(
        !host.root.join("ws/hashes").exists(),
        "a manifest-free call writes no hash cache"
    );
    assert!(
        !host.root.join("ws/manifest-files").exists(),
        "a manifest-free call lists no file"
    );
}
