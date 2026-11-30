//! Boundary test: the target report of a script, run in a local `sh`
//! through the bootstrap. The command stands in for Cargo: it writes the
//! fingerprint of one unit in each layout, with a file time far after the
//! call start. An earlier call without a finished sync left its marker
//! and a unit, both dated 2050; the units of finished syncs are dated
//! 2000. A stand-in `cargo metadata` names the target folder. `PATH` holds
//! links to the tools of the script only, so the test decides whether the
//! host has rsync.

use std::{
    env, fs,
    io::Write,
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use offload_core::{
    BOOTSTRAP_COMMAND, CallTime, CargoTarget, DocFolder, ProfileDir, RemoteRsync, RemoteScript,
    ReportMarker, ScriptCommand, ShellWord, TargetArgs, TargetReport, TargetReportStep,
};
use tempfile::TempDir;

const OLD: &str = "200001010000";
const UNSYNCED: &str = "202001010000";
const UNSYNCED_UNIT: &str = "202006010000";
const THIS_CALL_START: &str = "205001010000";
const NEW: &str = "210001010000";

/// The call times: an earlier call whose sync finished, an earlier call
/// without a finished sync, and this call.
const SYNCED_CALL: u64 = 5;
const UNSYNCED_CALL: u64 = 20;
const THIS_CALL: u64 = 30;

/// The tools of the script and of the stand-in command. The command runs
/// through `env`, so it needs `echo` as a program, not as the builtin.
const TOOLS: [&str; 16] = [
    "sh", "dd", "echo", "env", "flock", "mkdir", "rm", "find", "sed", "sort", "wc", "sleep",
    "touch", "cat", "ls", "head",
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

/// The stand-in for the Cargo build of `target`. It dates the marker of
/// this call to 2050, so no file time of the test depends on the clock. It
/// writes one unit and one doc unit in each layout.
fn build(root: &Path, target: &Path) -> ScriptCommand {
    ScriptCommand::new(word("sh"))
        .arg(word("-c"))
        .arg(word(&format!(
            "echo cargo output; \
         touch -t {THIS_CALL_START} \"$2\"/{THIS_CALL}; \
         touch -t {NEW} \"$1\"/debug/build/app/1111111111111111/fingerprint/bin-app \
         \"$1\"/debug/build/app/7777777777777777/fingerprint/doc-lib-app \
         \"$1\"/old/.fingerprint/foo-4444444444444444/lib-foo \
         \"$1\"/old/.fingerprint/foo-8888888888888888/doc-lib-foo.json"
        )))
        .arg(word("sh"))
        .arg(path_word(target))
        .arg(path_word(&root.join("ws/calls")))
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
    let marker = ReportMarker::new([0x5a; 16]);
    let script = RemoteScript::builder(path_word(&root.join("ws")), path_word(root), command)
        .target_report(TargetReportStep::new(
            marker.clone(),
            path_word(root),
            CallTime::from_nanos(THIS_CALL),
            Some(CallTime::from_nanos(SYNCED_CALL + 1)),
            args,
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
        .process_group(0)
        .spawn()
        .expect("sh runs");
    let mut stdin = child.stdin.take().expect("piped");
    stdin
        .write_all(&script.stdin_prefix())
        .expect("write script");
    // Standard input closes after Cargo exits, so the watcher stays.
    let output = child.wait_with_output().expect("wait");
    drop(stdin);
    assert!(output.status.success(), "{output:?}");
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
    (before, report)
}

#[test]
fn the_report_gives_each_unit_the_call_that_wrote_it() {
    for rsync in [RemoteRsync::Present, RemoteRsync::Missing] {
        let temp = TempDir::new().expect("temp dir");
        let root = fs::canonicalize(temp.path()).expect("canonical");
        let target = root.join("target");
        for path in [
            "debug/.cargo-lock",
            "debug/build/app/1111111111111111/fingerprint/bin-app",
            "debug/build/app/7777777777777777/fingerprint/doc-lib-app",
            "debug/build/app/1111111111111111/out/app",
            "debug/build/kept/2222222222222222/fingerprint/lib-kept",
            "check/debug/.cargo-lock",
            "check/debug/build/app/3333333333333333/fingerprint/lib-app",
            "old/.cargo-lock",
            "old/.fingerprint/foo-4444444444444444/lib-foo",
            "old/.fingerprint/foo-8888888888888888/doc-lib-foo.json",
            "old/.fingerprint/bar-6666666666666666/lib-bar",
            "doc/index.html",
        ] {
            stamped(&target.join(path), OLD);
        }
        let calls = root.join("ws/calls");
        stamped(&calls.join(SYNCED_CALL.to_string()), OLD);
        stamped(&calls.join(UNSYNCED_CALL.to_string()), UNSYNCED);
        stamped(
            &target.join("check/debug/build/app/3333333333333333/fingerprint/lib-app"),
            UNSYNCED_UNIT,
        );

        let (before, report) = run(
            &root,
            build(&root, &target),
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
/// listed; a failed `cargo metadata` puts its error into the report.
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
