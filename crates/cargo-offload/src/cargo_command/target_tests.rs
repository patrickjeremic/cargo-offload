//! The target sync between two temporary folders: a local rsync stands in
//! for rsync over SSH. The units use the build-dir layout; the core tests
//! cover the rules of both layouts.

use std::{
    env,
    io::{BufRead, BufReader},
    os::unix::{
        fs::{MetadataExt, PermissionsExt, symlink},
        process::CommandExt,
    },
    process::Child,
    sync::mpsc,
    thread,
    time::{Duration, UNIX_EPOCH},
};

use offload_core::{ClientId, DocFolder};
use tempfile::TempDir;

use super::*;
use crate::{cargo_command::CargoError, runner::ProcessGroup};

const CLIENT: ClientId = ClientId::from_bytes([3; ClientId::LEN]);
const BUILT: &str = "debug/build/app/1111111111111111";
const KEPT: &str = "debug/build/app/2222222222222222";
const NEW: &str = "debug/build/dep/3333333333333333";

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn write(path: &Path, content: &str, time: SystemTime) {
    fs::create_dir_all(path.parent().expect("a file in a folder")).expect("folder");
    fs::write(path, content).expect("write");
    File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(time))
        .expect("set time");
}

fn modified(path: &Path) -> SystemTime {
    fs::metadata(path).and_then(|m| m.modified()).expect("time")
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("read")
}

/// The local target of `worktree` with its records in `state`. All
/// worktrees of the tests belong to one repository.
fn local_target(worktree: &Path, state: &Path, creation: TargetCreation) -> LocalTarget {
    let key = WorktreeKey::new(CLIENT, worktree).expect("key");
    let repository = RepositoryKey::new(CLIENT, Path::new("/repository/.git")).expect("key");
    LocalTarget::new(worktree, &key, &repository, state, creation)
}

/// A remote and a local target in one temporary folder. Cargo names the
/// folder `target` of the worktree.
struct Fixture {
    _temp: TempDir,
    remote: PathBuf,
    local: LocalTarget,
    /// The local target folder.
    dir: PathBuf,
}

impl Fixture {
    /// The remote target has three units with remote times: `BUILT`, which
    /// Cargo wrote in this call, `KEPT`, which an earlier call built and
    /// which exists locally, and `NEW`, which exists only remotely. Each
    /// remote unit has the files of a build-script run as well: a
    /// generated `out/gen.rs` and `run/stdout`.
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let root = fs::canonicalize(temp.path()).expect("canonical");
        let remote = root.join("remote");
        let worktree = root.join("worktree");
        fs::create_dir_all(&worktree).expect("worktree");
        let local = local_target(&worktree, &root.join("state"), TargetCreation::Plain);
        let dir = worktree.join("target");
        for unit in [BUILT, KEPT, NEW] {
            for file in UNIT_FILES {
                write(&remote.join(unit).join(file), "remote", at(2_000));
            }
        }
        write(&remote.join("debug/.cargo-lock"), "", at(2_000));
        write(
            &dir.join(KEPT).join("fingerprint/dep-lib"),
            "local",
            at(1_000),
        );
        write(&dir.join(KEPT).join("out/lib.rlib"), "local", at(1_000));
        Self {
            _temp: temp,
            remote,
            local,
            dir,
        }
    }

    fn transfer(&self) -> TargetTransfer {
        let mut source = self.remote.as_os_str().to_owned();
        source.push("/");
        TargetTransfer {
            rsync: Command::new("rsync"),
            source,
        }
    }

    /// This call has T = 3000 s and started on the remote host at 1999.5 s,
    /// before `BUILT` was written.
    fn report(&self, rsync: &str) -> TargetReport {
        let text = format!(
            "rsync {rsync}\ntarget target\ncall {THIS_CALL} 1999.5\nprofile debug\n\
             unit {BUILT} 2000\nend\n"
        );
        TargetReport::parse(text.as_bytes()).expect("report")
    }

    fn sync_report(&self, report: &TargetReport) -> Result<TargetSync, TargetSyncError> {
        sync_target(
            report,
            &self.local,
            CallTime::from_nanos(THIS_CALL),
            |folder| {
                assert_eq!(folder, "target");
                self.transfer()
            },
            |event| assert!(matches!(event, SyncEvent::Transferred(_)), "{event:?}"),
        )
    }

    fn sync(&self) -> Result<TargetSync, TargetSyncError> {
        self.sync_report(&self.report("yes"))
    }

    fn local_file(&self, unit: &str, file: &str) -> PathBuf {
        self.dir.join(unit).join(file)
    }
}

/// Syncs with a fake rsync found only through the transfer command's PATH.
/// The fake copies local folders for a successful transfer and logs the
/// first argument of every invocation, separating probes from transfers.
fn sync_with_fake_rsync(
    fixture: &Fixture,
    version_line: &str,
    version_status: i32,
) -> (Result<TargetSync, TargetSyncError>, String) {
    let root = fixture.remote.parent().expect("the temporary folder");
    let real_rsync = env::var_os("PATH")
        .into_iter()
        .flat_map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join("rsync"))
        .find(|candidate| candidate.is_file())
        .expect("real rsync for the transfer");
    let bin = root.join("fake-bin");
    fs::create_dir(&bin).expect("fake bin");
    let program = bin.join("rsync");
    fs::write(
        &program,
        r#"#!/bin/sh
printf '%s\n' "$1" >>"$RSYNC_TEST_LOG"
if [ "$1" = "--version" ]; then
    printf '%s\n' "$RSYNC_TEST_VERSION_LINE"
    exit "$RSYNC_TEST_VERSION_STATUS"
fi
exec "$RSYNC_TEST_REAL" "$@"
"#,
    )
    .expect("fake rsync");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("executable");
    let log = root.join("rsync-calls");
    let mut transfer = fixture.transfer();
    transfer.rsync = Command::new("rsync");
    transfer
        .rsync
        .env("PATH", &bin)
        .env("RSYNC_TEST_REAL", real_rsync)
        .env("RSYNC_TEST_LOG", &log)
        .env("RSYNC_TEST_VERSION_LINE", version_line)
        .env("RSYNC_TEST_VERSION_STATUS", version_status.to_string());
    let result = sync_target(
        &fixture.report("yes"),
        &fixture.local,
        CallTime::from_nanos(THIS_CALL),
        |folder| {
            assert_eq!(folder, "target");
            transfer
        },
        |event| assert!(matches!(event, SyncEvent::Transferred(_)), "{event:?}"),
    );
    let calls = fs::read_to_string(log).expect("rsync calls");
    (result, calls)
}

/// T of this call: 3000 s after the Unix epoch, in nanoseconds.
const THIS_CALL: u64 = 3_000_000_000_000;

/// The files of each remote unit of the fixture.
const UNIT_FILES: [&str; 4] = [
    "fingerprint/dep-lib",
    "out/lib.rlib",
    "out/gen.rs",
    "run/stdout",
];

/// Every file of a unit that this call wrote gets T, also the files that
/// its build script generated (D-039).
#[test]
fn written_units_get_t_kept_units_stay_and_new_units_keep_the_remote_time() {
    let fixture = Fixture::new();

    assert_eq!(fixture.sync().expect("sync"), TargetSync::Copied);

    for file in UNIT_FILES {
        let path = fixture.local_file(BUILT, file);
        assert_eq!(read(&path), "remote", "{file}");
        assert_eq!(modified(&path), at(3_000), "{file} of a unit of this call");
        let new = fixture.local_file(NEW, file);
        assert_eq!(
            modified(&new),
            at(2_000),
            "{file} of an absent unit keeps the remote time"
        );
    }
    let kept = |file| fixture.local_file(KEPT, file);
    assert_eq!(read(&kept("fingerprint/dep-lib")), "local");
    assert_eq!(
        read(&kept("out/lib.rlib")),
        "local",
        "a kept unit keeps its local output"
    );
    assert_eq!(modified(&kept("fingerprint/dep-lib")), at(1_000));
    assert_eq!(modified(&kept("out/lib.rlib")), at(1_000));
    assert!(!kept("out/gen.rs").exists(), "nothing of a kept unit syncs");
    assert_eq!(
        fixture.local.synced_through().expect("record"),
        Some(CallTime::from_nanos(THIS_CALL)),
        "a finished sync records its call"
    );
    assert_eq!(
        fixture.local.known_folders().expect("record"),
        [PathBuf::from("target")],
        "the snapshot leaves the reported folder out"
    );
    assert!(
        is_tagged(&fixture.dir),
        "the sync tags the local target folder"
    );
}

/// Stray files at any unit-folder level are not Cargo units. A symbolic
/// link is not traversed as a local unit directory either (S-02).
#[test]
fn stray_files_and_symlinks_do_not_stop_the_sync() {
    let fixture = Fixture::new();
    let strays = [
        "debug/build/stray",
        "debug/build/app/4444444444444444",
        "debug/.fingerprint/app-5555555555555555",
    ];
    for path in strays {
        write(&fixture.dir.join(path), "stray", at(1_000));
    }
    let root = fixture.remote.parent().expect("the temporary folder");
    let outside = root.join("outside");
    let linked_unit = "debug/build/linked/6666666666666666";
    write(
        &outside.join("6666666666666666/fingerprint/dep-lib"),
        "outside",
        at(1_000),
    );
    let link = fixture.dir.join("debug/build/linked");
    symlink(&outside, &link).expect("unit-folder symlink");
    let profiles = [ProfileDir::parse("debug").expect("profile")];
    let kept = kept_units(&fixture.dir, &profiles, &[]).expect("local units");
    for path in [strays[1], strays[2], linked_unit] {
        assert!(
            !kept.iter().any(|unit| unit.folder() == path),
            "non-directory or linked unit {path} was kept"
        );
    }

    assert_eq!(fixture.sync().expect("sync"), TargetSync::Copied);

    for path in strays {
        assert_eq!(read(&fixture.dir.join(path)), "stray", "{path}");
    }
    assert!(
        fs::symlink_metadata(link)
            .expect("symlink")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        read(&outside.join("6666666666666666/fingerprint/dep-lib")),
        "outside"
    );
    assert_eq!(read(&fixture.local_file(BUILT, "out/lib.rlib")), "remote");
    assert_eq!(read(&fixture.local_file(KEPT, "out/lib.rlib")), "local");
}

/// A file whose content a sibling worktree holds comes from there with the
/// remote time, so rsync transfers none of its bytes; the files of the
/// written unit then get T, as after rsync (D-019, D-039). The kept unit
/// stays local, and the index of the worktree records what synced. The
/// name of the content "remote" stands for its hash.
#[test]
fn sibling_content_is_copied_locally_and_rsync_skips_it() {
    let fixture = Fixture::new();
    let root = fixture.remote.parent().expect("the temporary folder");
    let content = format!("{:064x}", 1);
    let mut manifest = String::new();
    for unit in [BUILT, KEPT, NEW] {
        for file in UNIT_FILES {
            manifest.push_str(&format!("file {content} 6 2000 {unit}/{file}\n"));
        }
    }
    let report = TargetReport::parse(
        format!(
            "rsync yes\ntarget target\ncall {THIS_CALL} 1999.5\nprofile debug\n\
             unit {BUILT} 2000\n{manifest}end\n"
        )
        .as_bytes(),
    )
    .expect("report");

    println!("step: a sibling worktree synced the content before");
    let sibling_tree = root.join("sibling");
    let sibling = local_target(&sibling_tree, &root.join("state"), TargetCreation::Plain);
    let sibling_dir = sibling_tree.join("target");
    for unit in [BUILT, NEW] {
        for file in UNIT_FILES {
            write(&sibling_dir.join(unit).join(file), "remote", at(2_500));
        }
    }
    let profiles = [ProfileDir::parse("debug").expect("profile")];
    let everything = CopySet::new(&profiles, &[], DocFolder::Keep);
    record_files(
        &sibling.indexes,
        &sibling_dir,
        "target",
        &everything,
        report.manifest(),
        &mut |event| panic!("no other sync: {event:?}"),
    )
    .expect("index of the sibling");

    println!("step: the sync of this worktree");
    let mut events = Vec::new();
    let synced = sync_target(
        &report,
        &fixture.local,
        CallTime::from_nanos(THIS_CALL),
        |_| fixture.transfer(),
        |event| events.push(format!("{event:?}")),
    );

    assert_eq!(synced.expect("sync"), TargetSync::Copied);
    let copied = 2 * UNIT_FILES.len() * 6;
    assert_eq!(events[0], format!("LocalCopy {{ bytes: {copied} }}"));
    assert!(events.contains(&format!("LocalCopyDone {{ bytes: {copied} }}")));
    let rsync: Vec<&String> = events
        .iter()
        .filter(|event| event.starts_with("Transferred"))
        .collect();
    assert!(
        rsync.iter().all(|event| *event == "Transferred(0)"),
        "rsync transfers no file: {rsync:?}"
    );
    for file in UNIT_FILES {
        let built = fixture.local_file(BUILT, file);
        assert_eq!(read(&built), "remote");
        assert_eq!(modified(&built), at(3_000), "{file} of a unit of this call");
        assert_eq!(
            modified(&fixture.local_file(NEW, file)),
            at(2_000),
            "{file}"
        );
        let inode = |path: &Path| fs::metadata(path).expect("metadata").ino();
        assert_ne!(inode(&built), inode(&sibling_dir.join(BUILT).join(file)));
    }
    assert_eq!(read(&fixture.local_file(KEPT, "out/lib.rlib")), "local");
    let index = fixture.local.indexes.read_own().expect("an index");
    let entry = index
        .get(&format!("target/{BUILT}/out/lib.rlib"))
        .expect("an entry of a written unit");
    assert_eq!(entry.stamp.modified.get(), THIS_CALL);
    assert!(
        index.get(&format!("target/{KEPT}/out/lib.rlib")).is_none(),
        "a kept unit did not sync"
    );
}

/// In the older layout, the outputs of a written unit lie in `deps/`,
/// `build/`, and `examples/`, named after its hash: they get T with its
/// fingerprint folder, and the files of another unit keep their time.
#[test]
fn every_file_of_a_written_unit_of_the_older_layout_gets_t() {
    const WRITTEN: &str = "1111111111111111";
    const OTHER: &str = "2222222222222222";
    let fixture = Fixture::new();
    let written = [
        format!(".fingerprint/gen-{WRITTEN}/lib-gen"),
        format!(".fingerprint/gen-{WRITTEN}/dep-lib-gen"),
        format!("deps/libgen-{WRITTEN}.rlib"),
        format!("deps/gen-{WRITTEN}.d"),
        format!("build/gen-{WRITTEN}/out/gen.rs"),
        format!("build/gen-{WRITTEN}/output"),
        format!("examples/demo-{WRITTEN}"),
    ];
    let other = [
        format!(".fingerprint/dep-{OTHER}/lib-dep"),
        format!("deps/libdep-{OTHER}.rlib"),
        format!("deps/libgen-{WRITTEN}0.rlib"),
    ];
    for file in written.iter().chain(&other) {
        write(
            &fixture.remote.join("debug").join(file),
            "remote",
            at(2_000),
        );
    }
    let report = TargetReport::parse(
        format!(
            "rsync yes\ntarget target\ncall {THIS_CALL} 1999.5\nprofile debug\n\
             unit debug/.fingerprint/gen-{WRITTEN} 2000\nend\n"
        )
        .as_bytes(),
    )
    .expect("report");

    fixture.sync_report(&report).expect("sync");

    let local = |file: &str| fixture.dir.join("debug").join(file);
    for file in &written {
        assert_eq!(modified(&local(file)), at(3_000), "{file}");
    }
    for file in &other {
        assert_eq!(modified(&local(file)), at(2_000), "{file}");
    }
}

/// After a sync, the client reads the tracked variables of the build-script
/// runs among the written units and names each variable whose recorded
/// value differs from its own, also when it is unset on one side (D-046).
/// The fingerprint of a kept unit is not read.
#[test]
fn a_tracked_variable_that_differs_is_named_with_its_package() {
    let fixture = Fixture::new();
    let json = |vars: &str| format!(r#"{{"rustc":1,"local":[{vars}]}}"#);
    write(
        &fixture
            .remote
            .join(BUILT)
            .join("fingerprint/run-build-script-build-script-build.json"),
        &json(
            r#"{"RerunIfEnvChanged":{"var":"SAME","val":"x"}},
               {"RerunIfEnvChanged":{"var":"OTHER","val":"remote"}},
               {"RerunIfEnvChanged":{"var":"REMOTE_ONLY","val":"x"}},
               {"RerunIfEnvChanged":{"var":"LOCAL_ONLY","val":null}},
               {"RerunIfEnvChanged":{"var":"CI","val":"remote"}},
               {"RerunIfEnvChanged":{"var":"CARGO_INCREMENTAL","val":"1"}},
               {"RerunIfEnvChanged":{"var":"CARGO_PROFILE_DEV_DEBUG","val":"2"}}"#,
        ),
        at(2_000),
    );
    write(
        &fixture
            .dir
            .join(KEPT)
            .join("fingerprint/run-build-script-build-script-build.json"),
        &json(r#"{"RerunIfEnvChanged":{"var":"KEPT_ONLY","val":"x"}}"#),
        at(1_000),
    );
    let report = fixture.report("yes");
    fixture.sync_report(&report).expect("sync");

    let differences = tracked_env_differences(&report, &fixture.local, |var| match var {
        "SAME" => Some("x".to_owned()),
        "OTHER" | "LOCAL_ONLY" => Some("local".to_owned()),
        _ => None,
    })
    .expect("readable fingerprints");

    let named: Vec<(&str, &[String])> = differences
        .iter()
        .map(|difference| (difference.var(), difference.packages()))
        .collect();
    let app = ["app".to_owned()];
    assert_eq!(
        named,
        [
            ("LOCAL_ONLY", &app[..]),
            ("OTHER", &app[..]),
            ("REMOTE_ONLY", &app[..])
        ]
    );
}

/// Cargo's target folder lies outside the worktree (D-040): nothing syncs,
/// and the call counts as synced, so the next call prunes its marker.
#[test]
fn a_target_folder_outside_the_worktree_stays_remote() {
    let fixture = Fixture::new();
    for (line, outside) in [
        ("target-outside /elsewhere/target", "/elsewhere/target"),
        ("target sub/../../target", "sub/../../target"),
    ] {
        println!("step: {line}");
        let report = TargetReport::parse(
            format!("rsync yes\n{line}\ncall {THIS_CALL} 1999.5\nend\n").as_bytes(),
        )
        .expect("report");
        let synced = sync_target(
            &report,
            &fixture.local,
            CallTime::from_nanos(THIS_CALL),
            |_| panic!("nothing to transfer"),
            |event| panic!("nothing syncs: {event:?}"),
        )
        .expect("no sync");
        let worktree = fixture.dir.parent().expect("the worktree");
        assert_eq!(synced, TargetSync::Outside(worktree.join(outside)));
        assert!(!fixture.local_file(BUILT, "out/lib.rlib").exists());
        assert_eq!(
            fixture.local.synced_through().expect("record"),
            Some(CallTime::from_nanos(THIS_CALL))
        );
        assert!(fixture.local.known_folders().expect("record").is_empty());
    }
}

/// `doc/` syncs only when a call since the last finished sync wrote a doc
/// unit (D-040): without one, the local pages stay as they are.
#[test]
fn the_doc_folder_syncs_only_when_a_doc_unit_was_written() {
    const DOC: &str = "debug/build/app/4444444444444444";
    for (doc_line, expected) in [
        (String::new(), "local"),
        (format!("doc {DOC} 2000\n"), "remote"),
    ] {
        println!("step: report lines {doc_line:?}");
        let fixture = Fixture::new();
        let page = "doc/app/index.html";
        write(&fixture.remote.join(page), "remote", at(2_000));
        write(
            &fixture.remote.join(DOC).join("fingerprint/doc-lib-app"),
            "remote",
            at(2_000),
        );
        write(&fixture.dir.join(page), "local", at(1_000));
        let report = TargetReport::parse(
            format!(
                "rsync yes\ntarget target\ncall {THIS_CALL} 1999.5\nprofile debug\n\
                 unit {BUILT} 2000\n{doc_line}end\n"
            )
            .as_bytes(),
        )
        .expect("report");

        fixture.sync_report(&report).expect("sync");

        assert_eq!(read(&fixture.dir.join(page)), expected);
    }
}

/// A failed `cargo metadata` fails the sync with its error text.
#[test]
fn a_failed_metadata_call_fails_the_sync() {
    let fixture = Fixture::new();
    let report = TargetReport::parse(
        format!(
            "rsync yes\nmetadata-error error: could not find `Cargo.toml`\n\
             call {THIS_CALL} 1999.5\nend\n"
        )
        .as_bytes(),
    )
    .expect("report");

    let error = fixture.sync_report(&report).expect_err("no target folder");

    assert!(
        error
            .to_string()
            .ends_with(":\nerror: could not find `Cargo.toml`"),
        "{error}"
    );
    assert_eq!(fixture.local.synced_through().expect("record"), None);
    assert_eq!(
        CargoError::from(error).exit_code(),
        TargetSyncError::EXIT_CODE
    );
}

/// An earlier call (T = 2500 s) rebuilt `KEPT` on the remote host, and its
/// sync never happened. Its marker is still there, so `KEPT` syncs whole
/// with the T of that call.
#[test]
fn a_unit_of_an_unsynced_call_syncs_with_the_time_of_that_call() {
    let fixture = Fixture::new();
    let report = TargetReport::parse(
        format!(
            "rsync yes\ntarget target\ncall {THIS_CALL} 1999.5\ncall 2500000000000 1500\n\
             profile debug\nunit {KEPT} 1600\nunit {BUILT} 2000\nend\n"
        )
        .as_bytes(),
    )
    .expect("report");

    fixture.sync_report(&report).expect("sync");

    assert_eq!(read(&fixture.local_file(KEPT, "out/lib.rlib")), "remote");
    assert_eq!(
        modified(&fixture.local_file(KEPT, "fingerprint/dep-lib")),
        at(2_500)
    );
    assert_eq!(
        modified(&fixture.local_file(BUILT, "fingerprint/dep-lib")),
        at(3_000)
    );
}

#[test]
fn an_old_local_rsync_fails_before_target_work_or_transfer() {
    let fixture = Fixture::new();
    let (result, calls) =
        sync_with_fake_rsync(&fixture, "rsync  version 3.1.2  protocol version 31", 0);

    let error = result.expect_err("old rsync");
    assert!(
        matches!(
            &error,
            TargetSyncError::RsyncTooOld { found } if *found == (3, 1, 2)
        ),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("found local rsync 3.1.2"), "{message}");
    assert!(message.contains("needs rsync 3.1.3 or later"), "{message}");
    assert_eq!(
        CargoError::from(error).exit_code(),
        TargetSyncError::EXIT_CODE
    );
    assert_eq!(calls, "--version\n", "one probe and no transfer");
    assert!(!fixture.local_file(BUILT, "out/lib.rlib").exists());
    assert!(
        !fixture.dir.join("debug/.cargo-lock").exists(),
        "the version fails before local target work"
    );
    assert!(fixture.local.known_folders().expect("record").is_empty());
}

#[test]
fn the_minimum_local_rsync_syncs_after_one_version_probe() {
    let fixture = Fixture::new();
    let (result, calls) =
        sync_with_fake_rsync(&fixture, "rsync  version 3.1.3  protocol version 31", 0);

    assert_eq!(result.expect("sync"), TargetSync::Copied);
    assert_eq!(calls, "--version\n-a\n", "one probe and one transfer");
    assert_eq!(read(&fixture.local_file(BUILT, "out/lib.rlib")), "remote");
    assert_eq!(read(&fixture.local_file(KEPT, "out/lib.rlib")), "local");
}

#[test]
fn an_unparseable_local_rsync_version_is_actionable() {
    let fixture = Fixture::new();
    let (result, calls) = sync_with_fake_rsync(&fixture, "rsync version unknown", 0);

    let error = result.expect_err("unparseable version");
    assert!(
        matches!(&error, TargetSyncError::RsyncVersionUnparseable(_)),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("`rsync --version`"), "{message}");
    assert!(message.contains("rsync version unknown"), "{message}");
    assert!(message.contains("rsync 3.1.3 or later"), "{message}");
    assert_eq!(calls, "--version\n", "one probe and no transfer");
}

#[test]
fn a_failed_local_rsync_version_probe_is_actionable() {
    let fixture = Fixture::new();
    let (result, calls) = sync_with_fake_rsync(&fixture, "probe failed", 23);

    let error = result.expect_err("failed version probe");
    assert!(
        matches!(
            &error,
            TargetSyncError::RsyncVersionFailed(status) if status.code() == Some(23)
        ),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("`rsync --version` failed"), "{message}");
    assert!(
        message.contains("working rsync 3.1.3 or later"),
        "{message}"
    );
    assert_eq!(calls, "--version\n", "one probe and no transfer");
}

#[test]
fn an_unstartable_local_rsync_version_probe_preserves_its_io_source() {
    let fixture = Fixture::new();
    let root = fixture.remote.parent().expect("the temporary folder");
    let empty_bin = root.join("empty-bin");
    fs::create_dir(&empty_bin).expect("empty bin");
    let mut transfer = fixture.transfer();
    transfer.rsync = Command::new("rsync");
    transfer.rsync.env("PATH", &empty_bin);

    let error = sync_target(
        &fixture.report("yes"),
        &fixture.local,
        CallTime::from_nanos(THIS_CALL),
        |_| transfer,
        |event| panic!("no sync: {event:?}"),
    )
    .expect_err("rsync cannot start");

    assert!(
        matches!(
            &error,
            TargetSyncError::RsyncVersionProbe(source) if source.kind() == ErrorKind::NotFound
        ),
        "{error:?}"
    );
    let source = Error::source(&error).expect("I/O source");
    assert_eq!(
        source
            .downcast_ref::<io::Error>()
            .expect("I/O error")
            .kind(),
        ErrorKind::NotFound
    );
    assert!(!fixture.local_file(BUILT, "out/lib.rlib").exists());
}

#[test]
fn a_failed_copy_records_no_sync_and_exits_with_the_sync_code() {
    let fixture = Fixture::new();
    fs::remove_dir_all(&fixture.remote).expect("remove the remote target");

    let error = fixture.sync().expect_err("rsync fails");

    assert!(matches!(error, TargetSyncError::Rsync(_)), "{error:?}");
    assert_eq!(
        fixture.local.synced_through().expect("record"),
        None,
        "the next call keeps the marker of this call"
    );
    let error = CargoError::from(error);
    assert_eq!(error.exit_code(), TargetSyncError::EXIT_CODE);
    assert_ne!(error.exit_code(), 101);
    assert_ne!(error.exit_code(), 255);
}

#[test]
fn a_host_without_rsync_is_a_clear_error() {
    let fixture = Fixture::new();
    let error = fixture
        .sync_report(&fixture.report("no"))
        .expect_err("no rsync");
    assert!(
        matches!(error, TargetSyncError::RemoteRsyncMissing),
        "{error:?}"
    );
    assert!(!fixture.local_file(BUILT, "out/lib.rlib").exists());
}

#[test]
fn a_missing_target_folder_is_created() {
    let temp = TempDir::new().expect("temp dir");
    let worktree = temp.path().join("worktree");
    fs::create_dir(&worktree).expect("worktree");
    let local = local_target(&worktree, temp.path(), TargetCreation::Plain);
    for folder in ["target", "build/out"] {
        let dir = worktree.join(folder);
        local.ensure(&dir).expect("create");
        assert!(dir.is_dir());
        local.ensure(&dir).expect("an existing target stays");
    }
}

/// With local mbx, the check lane below a missing `target` gets that
/// `target` through `mbx adopt` first, so mbx keeps managing it, and the
/// lane becomes a folder in the managed target. A fake `mbx` logs its
/// arguments and, like `mbx adopt`, replaces the empty `target` with a link
/// into a managed folder.
#[test]
fn the_check_lane_below_a_missing_target_gets_the_target_through_mbx_adopt() {
    let temp = TempDir::new().expect("temp dir");
    let root = fs::canonicalize(temp.path()).expect("canonical");
    let worktree = root.join("worktree");
    fs::create_dir(&worktree).expect("worktree");
    fs::write(worktree.join("Cargo.toml"), "[workspace]\n").expect("manifest");
    let view = root.join("view");
    let log = root.join("mbx.log");
    let mbx = root.join("mbx");
    fs::write(
        &mbx,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >>'{log}'\n[ \"$1\" = adopt ] || exit 2\n\
             rmdir -- \"$2/target\" && mkdir -p -- '{view}' && ln -s -- '{view}' \"$2/target\"\n",
            log = log.display(),
            view = view.display(),
        ),
    )
    .expect("fake mbx");
    fs::set_permissions(&mbx, fs::Permissions::from_mode(0o755)).expect("executable");
    let creation = TargetCreation::Mbx {
        target_dir: worktree.join("target"),
        mbx: mbx.into_os_string(),
    };
    let local = local_target(&worktree, &root.join("state"), creation);

    let lane = worktree.join("target/check");
    local.ensure(&lane).expect("create the lane");
    local.ensure(&lane).expect("an existing lane stays");

    let target = fs::symlink_metadata(worktree.join("target")).expect("target");
    assert!(target.file_type().is_symlink(), "mbx adopted `target`");
    assert!(
        view.join("check").is_dir(),
        "the lane is in the managed target"
    );
    assert!(is_tagged(&view.join("check")));
    assert_eq!(
        fs::read_to_string(&log).expect("log"),
        format!("adopt {}\n", worktree.display()),
        "one `mbx adopt` of the workspace"
    );
}

/// A stand-in for local Cargo: `flock(1)` takes the locks of `profile` in
/// the order of Cargo 1.100. It takes the build lock, reports `build`, and
/// waits for a line on `gate`. Then it tries the other two locks without
/// waiting, reports `all` or `conflict`, and holds what it has until a
/// second line on `gate`. It takes `.cargo-lock` exclusively, as Cargo
/// before the build-dir layout does, so that any lock of the copy on it
/// conflicts: with the shared mode of Cargo 1.100, a copy that took
/// `.cargo-lock` before the build lock would go unnoticed.
fn fake_cargo(profile: &Path, events: &Path, gate: &Path) -> Child {
    let script = r#"
exec 7>>"$1/.cargo-build-lock" 8>>"$1/.cargo-lock" 9>>"$1/.cargo-artifact-lock"
exec 5<"$3"
flock -x 7
echo build >"$2"
read -r _ <&5 || exit 1
if flock -n -x 8 && flock -n -x 9; then echo all >"$2"; else echo conflict >"$2"; fi
read -r _ <&5 || exit 1
"#;
    Command::new("sh")
        .arg("-c")
        .arg(script)
        .arg("sh")
        .args([profile, events, gate])
        .process_group(0)
        .spawn()
        .expect("sh runs")
}

#[test]
fn the_copy_waits_for_local_cargo_in_cargo_lock_order() {
    let temp = TempDir::new().expect("temp dir");
    let target = temp.path().join("target");
    let profile = target.join("debug");
    fs::create_dir_all(&profile).expect("profile folder");
    let [events, gate] = ["events", "gate"].map(|name| temp.path().join(name));
    for fifo in [&events, &gate] {
        let status = Command::new("mkfifo").arg(fifo).status().expect("mkfifo");
        assert!(status.success());
    }
    let mut events_reader = BufReader::new(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&events)
            .expect("open events"),
    );
    let mut gate_writer = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&gate)
        .expect("open gate");
    let mut next_event = || {
        let mut line = String::new();
        events_reader.read_line(&mut line).expect("event");
        line
    };
    let mut cargo = fake_cargo(&profile, &events, &gate);
    let cargo_group = ProcessGroup::new(&cargo);
    println!("step: wait until local Cargo holds the build lock");
    assert_eq!(next_event(), "build\n");

    let profiles = [ProfileDir::parse("debug").expect("profile")];
    let (waits_tx, waits_rx) = mpsc::channel();
    thread::scope(|scope| {
        let copy = scope.spawn(|| {
            ProfileLocks::acquire(&target, &profiles, |path| {
                waits_tx.send(path.to_path_buf()).expect("send");
            })
        });

        // The checks follow the exit of local Cargo, so that a failed one
        // does not leave the copy thread waiting for a lock of Cargo.
        println!("step: wait until the copy waits for a lock");
        let waited = waits_rx.recv().expect("the copy waits");

        println!("step: local Cargo takes its other locks");
        writeln!(gate_writer, "go").expect("gate");
        let taken = next_event();

        println!("step: local Cargo exits");
        writeln!(gate_writer, "go").expect("gate");
        let locks = copy.join().expect("copy thread").expect("locks");
        assert!(cargo.wait().expect("wait").success());
        cargo_group.disarm();
        assert_eq!(waited, profile.join(".cargo-build-lock"));
        assert_eq!(taken, "all\n", "the copy holds no lock that Cargo needs");

        println!("step: the copy holds the locks now");
        let probe = Command::new("flock")
            .args(["-n", "-x"])
            .arg(profile.join(".cargo-build-lock"))
            .arg("true")
            .status()
            .expect("flock runs");
        assert!(!probe.success(), "the copy holds the build lock");
        drop(locks);
    });
}
