//! The target sync between two temporary folders: a local rsync stands in
//! for rsync over SSH. The units use the build-dir layout; the core tests
//! cover the rules of both layouts.

use std::{
    io::{BufRead, BufReader},
    os::unix::process::CommandExt,
    process::Child,
    sync::mpsc,
    thread,
    time::{Duration, UNIX_EPOCH},
};

use offload_core::ClientId;
use tempfile::TempDir;

use super::*;
use crate::cargo_command::CargoError;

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
    /// which exists locally, and `NEW`, which exists only remotely.
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let root = fs::canonicalize(temp.path()).expect("canonical");
        let remote = root.join("remote");
        let worktree = root.join("worktree");
        fs::create_dir_all(&worktree).expect("worktree");
        let key = WorktreeKey::new(CLIENT, &worktree).expect("key");
        let local = LocalTarget::new(&worktree, &key, &root.join("state"), TargetCreation::Plain);
        let dir = worktree.join("target");
        for unit in [BUILT, KEPT, NEW] {
            write(
                &remote.join(unit).join("fingerprint/dep-lib"),
                "remote",
                at(2_000),
            );
            write(&remote.join(unit).join("out/lib.rlib"), "remote", at(2_000));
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
            |_| panic!("no lock is held"),
        )
    }

    fn sync(&self) -> Result<TargetSync, TargetSyncError> {
        self.sync_report(&self.report("yes"))
    }

    fn local_file(&self, unit: &str, file: &str) -> PathBuf {
        self.dir.join(unit).join(file)
    }
}

/// T of this call: 3000 s after the Unix epoch, in nanoseconds.
const THIS_CALL: u64 = 3_000_000_000_000;

#[test]
fn written_units_get_t_kept_units_stay_and_new_units_keep_the_remote_time() {
    let fixture = Fixture::new();

    assert_eq!(fixture.sync().expect("sync"), TargetSync::Copied);

    let fingerprint = |unit| fixture.local_file(unit, "fingerprint/dep-lib");
    let output = |unit| fixture.local_file(unit, "out/lib.rlib");
    assert_eq!(
        modified(&fingerprint(BUILT)),
        at(3_000),
        "written in this call"
    );
    assert_eq!(
        modified(&output(BUILT)),
        at(2_000),
        "outputs keep the remote time"
    );
    assert_eq!(read(&fingerprint(KEPT)), "local");
    assert_eq!(
        read(&output(KEPT)),
        "local",
        "a kept unit keeps its local output"
    );
    assert_eq!(modified(&fingerprint(KEPT)), at(1_000));
    assert_eq!(read(&fingerprint(NEW)), "remote");
    assert_eq!(
        modified(&fingerprint(NEW)),
        at(2_000),
        "absent units keep the remote time"
    );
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
            |_| panic!("no lock is held"),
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
    let key = WorktreeKey::new(CLIENT, &worktree).expect("key");
    let local = LocalTarget::new(&worktree, &key, temp.path(), TargetCreation::Plain);
    for folder in ["target", "build/out"] {
        let dir = worktree.join(folder);
        local.ensure(&dir).expect("create");
        assert!(dir.is_dir());
        local.ensure(&dir).expect("an existing target stays");
    }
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
exec 5<>"$3"
flock -x 7
echo build >"$2"
read -r _ <&5
if flock -n -x 8 && flock -n -x 9; then echo all >"$2"; else echo conflict >"$2"; fi
read -r _ <&5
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
