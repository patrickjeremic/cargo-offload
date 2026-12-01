//! Boundary test: the target report of a script, run in a local `sh`
//! through the bootstrap. The command stands in for Cargo: it writes the
//! fingerprint of one unit in each layout, and writes one unit of an
//! earlier call again. That earlier call has no finished sync and ended
//! before it could set its unit times; it left its marker and two units.
//! The units of finished syncs are older than its marker. A stand-in
//! `cargo metadata` names the target folder. `PATH` holds links to the
//! tools of the script only, so the test decides whether the host has
//! rsync.
//!
//! Units of a call that the script has not handled yet belong to it by the
//! change time (ctime) of their files, which no test can set. The test
//! therefore dates the marker of the interrupted call by the ctime of its
//! first unit. The units of the finished sync carry records, which keep
//! them with that call whatever their ctime.

use std::{
    env, fs,
    io::Write,
    os::unix::{
        fs::{MetadataExt, PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use offload_core::{
    BOOTSTRAP_COMMAND, CallTime, CargoTarget, DocFolder, ManifestScope, ProfileDir, RemoteRsync,
    RemoteScript, ReportMarker, ScriptCommand, ShellWord, TargetArgs, TargetReport,
    TargetReportStep, touch_stamp,
};
use tempfile::TempDir;

mod support;
use support::ProcessGroup;

const OLD: &str = "200001010000";

/// The call times: an earlier call whose sync finished, an earlier call
/// without a finished sync, and this call.
const SYNCED_CALL: u64 = 5;
const UNSYNCED_CALL: u64 = 20;
const THIS_CALL: u64 = 30;

/// The tools of the script and of the stand-in command. The command runs
/// through `env`, so it needs `echo` as a program, not as the builtin.
const TOOLS: [&str; 23] = [
    "sh", "dd", "echo", "env", "flock", "mkdir", "rm", "find", "sed", "sort", "wc", "sleep",
    "touch", "cat", "ls", "head", "awk", "xargs", "grep", "mv", "tee", "cmp", "readlink",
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

/// A folder of links to the tools, and to rsync when `rsync` is present.
fn tool_dir(root: &Path, rsync: RemoteRsync) -> PathBuf {
    let dir = root.join(match rsync {
        RemoteRsync::Present => "bin-rsync",
        RemoteRsync::Missing => "bin",
    });
    fs::create_dir(&dir).expect("tool folder");
    let mut tools = TOOLS.to_vec();
    if rsync == RemoteRsync::Present {
        tools.push("rsync");
    }
    for tool in tools {
        symlink(find_tool(tool), dir.join(tool)).expect("link tool");
    }
    dir
}

/// A file with a fixed file time (`touch -t`).
fn stamped(path: &Path, stamp: &str) {
    fs::create_dir_all(path.parent().expect("a file in a folder")).expect("folder");
    fs::write(path, "x").expect("write");
    let status = Command::new("touch")
        .args(["-t", stamp])
        .arg(path)
        .status()
        .expect("touch runs");
    assert!(status.success());
}

/// What the stand-in `cargo metadata` answers.
enum Metadata<'a> {
    /// It names this target folder.
    Target(&'a Path),
    /// It fails with this error.
    Fails(&'a str),
}

/// A stand-in `cargo` in `dir` that answers only `cargo metadata`, and
/// writes its arguments to `cargo.args` in `dir`, one for each line.
fn fake_cargo(dir: &Path, metadata: &Metadata<'_>) {
    let answer = match metadata {
        Metadata::Target(target) => format!(
            "printf '%s\\n' '{{\"packages\":[],\"resolve\":null,\"target_directory\":\"{}\",\
             \"version\":1}}'",
            target.display()
        ),
        Metadata::Fails(error) => format!("echo '{error}' >&2\nexit 101"),
    };
    let path = dir.join("cargo");
    fs::write(
        &path,
        format!(
            "#!{}\n[ \"$1\" = metadata ] || exit 64\nprintf '%s\\n' \"$@\" >\"$0.args\"\n\
             {answer}\n",
            find_tool("sh").display()
        ),
    )
    .expect("write the stand-in");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// The unit of the earlier call that the stand-in for Cargo writes again.
const REWRITTEN: &str = "debug/build/two/5555555555555555/fingerprint/lib-two";

/// The stand-in for the Cargo build of `target`: it writes one unit and
/// one doc unit in each layout, an output of the unit in the older layout,
/// and the unit [`REWRITTEN`] of the earlier call again.
fn build(target: &Path) -> ScriptCommand {
    ScriptCommand::new(word("sh"))
        .arg(word("-c"))
        .arg(word(&format!(
            "echo cargo output; \
             for f in debug/build/app/1111111111111111/fingerprint/bin-app \
             debug/build/app/1111111111111111/out/app \
             debug/build/app/7777777777777777/fingerprint/doc-lib-app \
             old/.fingerprint/foo-4444444444444444/lib-foo \
             old/deps/libfoo-4444444444444444.rlib \
             old/.fingerprint/foo-8888888888888888/doc-lib-foo.json \
             {REWRITTEN}; do \
             echo new >\"$1/$f\"; done"
        )))
        .arg(word("sh"))
        .arg(path_word(target))
}

/// The ctime of `path`.
fn ctime(path: &Path) -> SystemTime {
    let metadata = fs::symlink_metadata(path).expect("metadata");
    let secs = u64::try_from(metadata.ctime()).expect("after the epoch");
    let nanos = u32::try_from(metadata.ctime_nsec()).expect("a fraction");
    UNIX_EPOCH + Duration::new(secs, nanos)
}

fn mtime(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .expect("file time")
}

fn at(nanos: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(nanos)
}

/// Runs `command` in the work tree `root` with the target report of a
/// command with `args`, and returns the output before the marker and the
/// parsed report.
fn run(
    root: &Path,
    command: ScriptCommand,
    args: TargetArgs,
    metadata: &Metadata<'_>,
    rsync: RemoteRsync,
) -> (String, TargetReport) {
    run_code(root, command, args, metadata, rsync, 0)
}

/// [`run`] with the exit code that the command must return.
fn run_code(
    root: &Path,
    command: ScriptCommand,
    args: TargetArgs,
    metadata: &Metadata<'_>,
    rsync: RemoteRsync,
    expected_code: i32,
) -> (String, TargetReport) {
    let marker = ReportMarker::new([0x5a; 16]);
    let script = RemoteScript::builder(path_word(&root.join("ws")), path_word(root), command)
        .target_report(TargetReportStep::new(
            marker.clone(),
            path_word(root),
            CallTime::from_nanos(THIS_CALL),
            Some(CallTime::from_nanos(SYNCED_CALL + 1)),
            args,
            ManifestScope::All,
        ))
        .build();
    assert_eq!(script.report_marker(), Some(&marker));
    let tools = tool_dir(root, rsync);
    fake_cargo(&tools, metadata);

    let mut child = Command::new("sh")
        .arg("-c")
        .arg(BOOTSTRAP_COMMAND)
        .env("PATH", tools)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("sh runs");
    let group = ProcessGroup::new(&child);
    let mut stdin = child.stdin.take().expect("piped");
    stdin
        .write_all(&script.stdin_prefix())
        .expect("write script");
    // Standard input closes after Cargo exits, so the watcher stays.
    let output = child.wait_with_output().expect("wait");
    group.disarm();
    drop(stdin);
    assert_eq!(output.status.code(), Some(expected_code), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("cd: "),
        "the report enters only folders that exist: {stderr}"
    );
    let stdout = output.stdout;
    let start = stdout
        .windows(marker.as_bytes().len())
        .position(|window| window == marker.as_bytes())
        .expect("the report follows the output");
    let before = String::from_utf8(stdout[..start].to_vec()).expect("UTF-8");
    let report = TargetReport::parse(&stdout[start + marker.as_bytes().len()..]).expect("report");
    assert!(
        !root.join("ws/metadata").exists(),
        "the script removes the output of `cargo metadata`"
    );
    assert!(!root.join("ws/cargo-stderr").exists());
    assert!(!root.join("ws/cargo-status").exists());
    assert!(!root.join("ws/metadata-repeated").exists());
    (before, report)
}

/// The remote clock as the script finds it.
#[derive(Clone, Copy, Debug)]
enum Clock {
    /// The clock runs on.
    OnTime,
    /// The clock went back: the records of the earlier settles are dated
    /// 2100, after every write of this call.
    WentBack,
}

/// The script writes the marker of this call, gives the units of the
/// interrupted earlier call their T and records them, runs Cargo, gives the
/// units of this call their T, and reports every unit with the call that
/// wrote it (D-039, D-043). The settle of the earlier call writes its
/// units after the marker of this call, as Cargo does, so only the records
/// tell them apart: a unit of the earlier call that Cargo did not write
/// again keeps that call, one that Cargo wrote again counts for this call.
/// No order of the clock matters and nothing waits for it.
#[test]
fn the_report_gives_each_unit_the_call_that_wrote_it() {
    for (rsync, clock) in [
        (RemoteRsync::Present, Clock::OnTime),
        (RemoteRsync::Missing, Clock::WentBack),
    ] {
        println!("step: {rsync:?}, {clock:?}");
        let temp = TempDir::new().expect("temp dir");
        let root = fs::canonicalize(temp.path()).expect("canonical");
        let target = root.join("target");
        let this_call = [
            "debug/build/app/1111111111111111/fingerprint/bin-app",
            "debug/build/app/1111111111111111/out/app",
            "debug/build/app/7777777777777777/fingerprint/doc-lib-app",
            "old/.fingerprint/foo-4444444444444444/lib-foo",
            "old/deps/libfoo-4444444444444444.rlib",
            "old/.fingerprint/foo-8888888888888888/doc-lib-foo.json",
        ];
        let kept = [
            "debug/.cargo-lock",
            "check/debug/.cargo-lock",
            "old/.cargo-lock",
            "old/deps/libbar-6666666666666666.rlib",
            "doc/index.html",
        ];
        // The units of the finished sync: their records keep them with
        // that call, whatever their ctime.
        let kept_units = [
            "debug/build/kept/2222222222222222/fingerprint/lib-kept",
            "old/.fingerprint/bar-6666666666666666/lib-bar",
        ];
        for path in this_call.iter().chain(&kept).chain(&kept_units) {
            stamped(&target.join(path), OLD);
        }
        for path in kept_units {
            fs::File::options()
                .write(true)
                .open(target.join(path))
                .and_then(|file| file.set_modified(at(SYNCED_CALL)))
                .expect("the time of the finished call");
        }
        let unsynced_unit =
            target.join("check/debug/build/app/3333333333333333/fingerprint/lib-app");
        let rewritten = target.join(REWRITTEN);
        for unit in [&unsynced_unit, &rewritten] {
            fs::create_dir_all(unit.parent().expect("a folder")).expect("folder");
            fs::write(unit, "x").expect("write");
        }
        let calls = root.join("ws/calls");
        stamped(&calls.join(SYNCED_CALL.to_string()), OLD);
        // The interrupted call started before its units and never set
        // their times.
        let unsynced_marker = calls.join(UNSYNCED_CALL.to_string());
        fs::write(
            &unsynced_marker,
            format!("{}\n", touch_stamp(UNSYNCED_CALL)),
        )
        .expect("marker");
        fs::File::options()
            .write(true)
            .open(&unsynced_marker)
            .and_then(|file| file.set_modified(ctime(&unsynced_unit)))
            .expect("date the marker");
        let target_text = format!("{}\n", target.to_str().expect("UTF-8"));
        fs::write(root.join("ws/target"), &target_text).expect("target record");
        fs::write(root.join("ws/settled"), format!("{SYNCED_CALL}\n")).expect("settled");
        fs::write(
            root.join("ws/settled-units"),
            format!(
                "{SYNCED_CALL} debug/build/kept/2222222222222222\n\
                 {SYNCED_CALL} old/.fingerprint/bar-6666666666666666\n"
            ),
        )
        .expect("settled units");
        match clock {
            Clock::OnTime => {}
            Clock::WentBack => {
                for record in ["target", "settled", "settled-units"] {
                    let status = Command::new("touch")
                        .args(["-m", "-d", "2100-01-01T00:00:00Z"])
                        .arg(root.join("ws").join(record))
                        .status()
                        .expect("touch runs");
                    assert!(status.success());
                }
            }
        }
        let old = mtime(&target.join(kept[3]));

        let (before, report) = run(
            &root,
            build(&target),
            TargetArgs::default(),
            &Metadata::Target(&target),
            rsync,
        );

        assert_eq!(before, "cargo-offload ready\ncargo output\n");
        assert_eq!(report.rsync(), rsync);
        assert_eq!(report.target(), &CargoTarget::Worktree("target".to_owned()));
        let mut profiles: Vec<&str> = report.profiles().iter().map(ProfileDir::as_str).collect();
        profiles.sort_unstable();
        assert_eq!(profiles, ["check/debug", "debug", "old"]);
        let written: Vec<(String, u64)> = report
            .written()
            .iter()
            .map(|written| (written.unit().fingerprint_dir(), written.call().as_nanos()))
            .collect();
        assert_eq!(
            written,
            [
                (
                    "check/debug/build/app/3333333333333333/fingerprint".to_owned(),
                    UNSYNCED_CALL
                ),
                (
                    "debug/build/app/1111111111111111/fingerprint".to_owned(),
                    THIS_CALL
                ),
                (
                    "debug/build/app/7777777777777777/fingerprint".to_owned(),
                    THIS_CALL
                ),
                (
                    "debug/build/two/5555555555555555/fingerprint".to_owned(),
                    THIS_CALL
                ),
                (
                    "old/.fingerprint/foo-4444444444444444".to_owned(),
                    THIS_CALL
                ),
                (
                    "old/.fingerprint/foo-8888888888888888".to_owned(),
                    THIS_CALL
                ),
            ]
        );
        assert_eq!(report.docs(), DocFolder::Sync, "doc units of both layouts");

        assert_eq!(mtime(&unsynced_unit), at(UNSYNCED_CALL), "set before Cargo");
        assert_eq!(mtime(&rewritten), at(THIS_CALL), "written again by Cargo");
        for path in this_call {
            assert_eq!(mtime(&target.join(path)), at(THIS_CALL), "{path}");
        }
        for path in kept_units {
            assert_eq!(mtime(&target.join(path)), at(SYNCED_CALL), "{path}");
        }
        assert_eq!(
            mtime(&target.join(kept[3])),
            old,
            "an output keeps its time"
        );

        let this_marker = calls.join(THIS_CALL.to_string());
        assert!(
            ctime(&unsynced_unit) >= mtime(&this_marker),
            "the settle of the earlier call wrote after the marker of this call"
        );
        assert_eq!(
            fs::read_to_string(&this_marker).expect("marker"),
            format!("{}\n", touch_stamp(THIS_CALL))
        );
        assert_eq!(
            fs::read_to_string(root.join("ws/settled")).expect("settled"),
            format!("{UNSYNCED_CALL}\n{THIS_CALL}\n")
        );

        let mut records: Vec<String> = fs::read_to_string(root.join("ws/settled-units"))
            .expect("settled units")
            .lines()
            .map(str::to_owned)
            .collect();
        records.sort_unstable();
        assert_eq!(
            records,
            [
                format!("{UNSYNCED_CALL} check/debug/build/app/3333333333333333"),
                format!("{THIS_CALL} debug/build/app/1111111111111111"),
                format!("{THIS_CALL} debug/build/app/7777777777777777"),
                format!("{THIS_CALL} debug/build/two/5555555555555555"),
                format!("{THIS_CALL} old/.fingerprint/foo-4444444444444444"),
                format!("{THIS_CALL} old/.fingerprint/foo-8888888888888888"),
                format!("{SYNCED_CALL} debug/build/kept/2222222222222222"),
                format!("{SYNCED_CALL} old/.fingerprint/bar-6666666666666666"),
            ],
            "one entry for each unit, the last settle of each"
        );
        assert_eq!(
            fs::read_to_string(root.join("ws/target")).expect("target record"),
            target_text
        );

        let mut markers: Vec<String> = fs::read_dir(&calls)
            .expect("calls")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .into_string()
                    .expect("UTF-8")
            })
            .collect();
        markers.sort_unstable();
        assert_eq!(
            markers,
            [UNSYNCED_CALL.to_string(), THIS_CALL.to_string()],
            "the marker of the finished sync is gone"
        );
    }
}

/// A target folder outside the work tree is named as Cargo named it and not
/// listed; a folder in the work tree that no build made yet is named and
/// not entered; a failed `cargo metadata` puts its error into the report.
#[test]
fn the_report_names_an_outside_folder_or_the_error_of_cargo_metadata() {
    let temp = TempDir::new().expect("temp dir");
    let root = fs::canonicalize(temp.path()).expect("canonical");
    let (tree, other) = (root.join("tree"), root.join("other"));
    let outside = root.join("elsewhere/target");
    stamped(&outside.join("debug/.cargo-lock"), OLD);
    let echo = ScriptCommand::new(word("echo")).arg(word("built"));

    println!("step: a target folder outside the work tree");
    fs::create_dir(&tree).expect("tree");
    let metadata = Metadata::Target(&outside);
    let (before, report) = run(
        &tree,
        echo.clone(),
        TargetArgs::default(),
        &metadata,
        RemoteRsync::Present,
    );
    assert_eq!(before, "cargo-offload ready\nbuilt\n");
    let named = outside.to_str().expect("UTF-8").to_owned();
    assert_eq!(report.target(), &CargoTarget::Outside(named));
    assert!(report.profiles().is_empty(), "the folder is not listed");

    println!("step: a target folder in the work tree that does not exist yet");
    let fresh = root.join("fresh");
    fs::create_dir(&fresh).expect("tree");
    let missing = fresh.join("target");
    let (_, report) = run(
        &fresh,
        echo.clone(),
        TargetArgs::default(),
        &Metadata::Target(&missing),
        RemoteRsync::Present,
    );
    assert_eq!(report.target(), &CargoTarget::Worktree("target".to_owned()));
    assert!(report.profiles().is_empty(), "no folder, no profiles");
    assert!(!missing.exists(), "the report creates no folder");

    println!("step: `cargo metadata` fails");
    fs::create_dir(&other).expect("tree");
    let error = "error: could not find `Cargo.toml` in `/x` or any parent directory";
    let (_, report) = run(
        &other,
        echo,
        TargetArgs::default(),
        &Metadata::Fails(error),
        RemoteRsync::Present,
    );
    assert_eq!(report.target(), &CargoTarget::Unknown(format!("{error}\n")));
}

/// Cargo's stdout stays out of the stderr capture. Only a failed Cargo
/// whose stderr exactly matches the metadata error produces the repeated
/// record; different output, or the same output after Cargo succeeded,
/// keeps the metadata output in the report.
#[test]
fn a_repeated_metadata_error_requires_the_same_bytes_and_a_cargo_failure() {
    let temp = TempDir::new().expect("temp dir");
    let root = fs::canonicalize(temp.path()).expect("canonical");
    let error = "error: could not find `Cargo.toml`";
    for (name, cargo_error, cargo_code, repeated) in [
        ("same-failure", error, 101, true),
        (
            "different-failure",
            "error: another Cargo failure",
            101,
            false,
        ),
        ("same-success", error, 0, false),
    ] {
        println!("step: {name}");
        let tree = root.join(name);
        fs::create_dir(&tree).expect("tree");
        let command = ScriptCommand::new(word("sh"))
            .arg(word("-c"))
            .arg(word(&format!(
                "printf 'cargo stdout\\n'; printf '%s\\n' '{cargo_error}' >&2; exit {cargo_code}"
            )));
        let (before, report) = run_code(
            &tree,
            command,
            TargetArgs::default(),
            &Metadata::Fails(error),
            RemoteRsync::Present,
            cargo_code,
        );
        assert_eq!(before, "cargo-offload ready\ncargo stdout\n");
        let expected = if repeated {
            CargoTarget::Repeated
        } else {
            CargoTarget::Unknown(format!("{error}\n"))
        };
        assert_eq!(report.target(), &expected);
    }
}

/// The arguments of the command that move the target folder or the
/// workspace go to `cargo metadata`, without those after `--` (D-040).
#[test]
fn cargo_metadata_gets_the_arguments_of_the_command() {
    let temp = TempDir::new().expect("temp dir");
    let root = fs::canonicalize(temp.path()).expect("canonical");
    let target = root.join("target");
    let args = TargetArgs::parse(
        "",
        [
            "build",
            "--config",
            "build.target-dir='a b'",
            "-Zunstable-options",
            "--manifest-path=m/Cargo.toml",
            "--release",
            "--",
            "--config",
            "x=1",
        ],
    )
    .expect("no NUL byte");
    let echo = ScriptCommand::new(word("echo")).arg(word("built"));

    let (_, report) = run(
        &root,
        echo,
        args,
        &Metadata::Target(&target),
        RemoteRsync::Present,
    );

    assert_eq!(report.target(), &CargoTarget::Worktree("target".to_owned()));
    let forwarded = fs::read_to_string(root.join("bin-rsync/cargo.args")).expect("args");
    assert_eq!(
        forwarded,
        "metadata\n--no-deps\n--format-version\n1\n--config\nbuild.target-dir='a b'\n\
         -Zunstable-options\n--manifest-path=m/Cargo.toml\n"
    );
}

/// `--target-dir` names the folder without `cargo metadata`: a relative
/// folder from the folder of the call, and an absolute one as it is.
#[test]
fn the_target_dir_argument_names_the_folder() {
    let temp = TempDir::new().expect("temp dir");
    let root = fs::canonicalize(temp.path()).expect("canonical");
    let echo = ScriptCommand::new(word("echo")).arg(word("built"));
    // A call of `cargo metadata` would fail the report.
    let metadata = Metadata::Fails("error: not called");

    println!("step: a relative folder from a subfolder");
    let tree = root.join("tree");
    stamped(&tree.join("out/debug/.cargo-lock"), OLD);
    fs::create_dir(tree.join("sub")).expect("the folder of the call");
    let args = TargetArgs::parse("sub", ["build", "--target-dir", "../out"]).expect("args");
    let (_, report) = run(&tree, echo.clone(), args, &metadata, RemoteRsync::Present);
    assert_eq!(report.target(), &CargoTarget::Worktree("out".to_owned()));
    assert_eq!(
        report.profiles(),
        [ProfileDir::parse("debug").expect("profile")]
    );
    assert!(!tree.join("bin-rsync/cargo.args").exists(), "no metadata");

    println!("step: an absolute folder outside the tree");
    let other = root.join("other");
    fs::create_dir(&other).expect("tree");
    let outside = root.join("elsewhere");
    let dir = outside.to_str().expect("UTF-8");
    let flag = format!("--target-dir={dir}");
    let args = TargetArgs::parse("", ["build", flag.as_str()]).expect("args");
    let (_, report) = run(&other, echo, args, &metadata, RemoteRsync::Present);
    assert_eq!(report.target(), &CargoTarget::Outside(dir.to_owned()));
    assert!(!other.join("bin-rsync/cargo.args").exists(), "no metadata");
}
