//! The local copy between worktrees in one temporary folder. The hashes
//! are names of contents: the client compares them and never computes
//! one.

use std::{os::unix::fs::MetadataExt, sync::mpsc, thread};

use offload_core::{ClientId, DocFolder, ProfileDir, TargetReport};
use rustix::fs::{FlockOperation, flock};
use tempfile::TempDir;

use super::*;

const CLIENT: ClientId = ClientId::from_bytes([5; ClientId::LEN]);
const FILE: &str = "debug/deps/libapp-1111111111111111.rlib";
const OTHER_FILE: &str = "debug/deps/libdep-2222222222222222.rlib";

fn hash(name: char) -> String {
    name.to_string().repeat(64)
}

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

/// A report whose manifest lists `files`: hash, size, remote time, path.
fn report(files: &[(String, u64, &str, &str)]) -> TargetReport {
    let mut text = String::from("rsync yes\ntarget target\ncall 1 1\nprofile debug\n");
    for (hash, size, time, path) in files {
        text.push_str(&format!("file {hash} {size} {time} {path}\n"));
    }
    text.push_str("end\n");
    TargetReport::parse(text.as_bytes()).expect("report")
}

/// Worktrees of one repository, with the local state folder.
struct Repository {
    _temp: TempDir,
    root: PathBuf,
    key: RepositoryKey,
    profiles: [ProfileDir; 1],
}

impl Repository {
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let root = fs::canonicalize(temp.path()).expect("canonical");
        Self {
            _temp: temp,
            key: RepositoryKey::new(CLIENT, &root.join("repository/.git")).expect("key"),
            root,
            profiles: [ProfileDir::parse("debug").expect("profile")],
        }
    }

    /// The indexes as the worktree `name` sees them, and its target folder.
    fn worktree(&self, name: &str) -> (TargetIndexes, PathBuf) {
        let worktree = self.root.join(name);
        fs::create_dir_all(&worktree).expect("worktree");
        let key = WorktreeKey::new(CLIENT, &worktree).expect("key");
        let indexes = TargetIndexes::new(&self.root.join("state"), &self.key, &key, &worktree);
        (indexes, worktree.join("target"))
    }

    fn copy(&self) -> CopySet<'_> {
        CopySet::new(&self.profiles, &[], DocFolder::Keep)
    }

    /// Records `files` of the target `target` in the index of its worktree,
    /// as a finished sync does.
    fn record(&self, indexes: &TargetIndexes, target: &Path, report: &TargetReport) {
        record_files(
            indexes,
            target,
            "target",
            &self.copy(),
            report.manifest(),
            &mut |event| panic!("no other sync runs: {event:?}"),
        )
        .expect("record");
    }

    /// The local copy of `report` into `target` with `copy_file`, and the
    /// events that it reported.
    fn copy_into(
        &self,
        indexes: &TargetIndexes,
        target: &Path,
        report: &TargetReport,
        copy_file: CopyFile,
    ) -> Vec<String> {
        let mut events = Vec::new();
        copy_from_siblings(
            indexes,
            target,
            "target",
            &self.copy(),
            report.manifest(),
            copy_file,
            &mut |event| events.push(format!("{event:?}")),
        )
        .expect("local copy");
        events
    }
}

/// The worktree `one` holds the content of `FILE` from an earlier sync.
fn first_worktree(repository: &Repository) -> PathBuf {
    let (indexes, target) = repository.worktree("one");
    write(&target.join(FILE), "lib-v1", at(100));
    repository.record(&indexes, &target, &report(&[(hash('a'), 6, "100", FILE)]));
    target
}

/// The copy has the content and the remote time of the manifest, and a
/// file of its own: never a hard link to the sibling file.
#[test]
fn a_sibling_file_is_copied_with_the_remote_time_and_its_own_inode() {
    let repository = Repository::new();
    let source = first_worktree(&repository);
    let (indexes, target) = repository.worktree("two");

    let events = repository.copy_into(
        &indexes,
        &target,
        &report(&[(hash('a'), 6, "5.5", FILE)]),
        reflink_or_copy,
    );

    assert_eq!(
        events,
        [
            "LocalCopy { bytes: 6 }",
            "Copied(6)",
            "LocalCopyDone { bytes: 6 }"
        ]
    );
    let copied = fs::metadata(target.join(FILE)).expect("copied");
    let original = fs::metadata(source.join(FILE)).expect("source");
    assert_ne!(copied.ino(), original.ino());
    assert_eq!((copied.nlink(), original.nlink()), (1, 1), "no hard link");
    assert_eq!(
        fs::read_to_string(target.join(FILE)).expect("read"),
        "lib-v1"
    );
    assert_eq!(
        copied.modified().expect("time"),
        UNIX_EPOCH + Duration::from_millis(5_500)
    );
}

/// A sibling file that no longer has the stamp of its entry, before or
/// during the copy, may hold other content: rsync transfers the file.
#[test]
fn a_sibling_file_that_changed_is_not_copied() {
    let repository = Repository::new();
    let source = first_worktree(&repository);
    let (indexes, target) = repository.worktree("two");
    let manifest = report(&[(hash('a'), 6, "5", FILE)]);

    println!("step: the sibling file changed before the copy");
    write(&source.join(FILE), "lib-v2", at(200));
    let events = repository.copy_into(&indexes, &target, &manifest, reflink_or_copy);
    assert_eq!(
        events,
        ["LocalCopy { bytes: 6 }", "LocalCopyDone { bytes: 0 }"]
    );
    assert!(!target.join(FILE).exists());

    println!("step: the sibling file changes during the copy");
    write(&source.join(FILE), "lib-v1", at(100));
    fn copy_then_touch(source: &File, dest: &File) -> io::Result<()> {
        reflink_or_copy(source, dest)?;
        source.set_modified(at(300))
    }
    let events = repository.copy_into(&indexes, &target, &manifest, copy_then_touch);
    assert_eq!(
        events,
        ["LocalCopy { bytes: 6 }", "LocalCopyDone { bytes: 0 }"]
    );
    let left: Vec<_> = fs::read_dir(target.join("debug/deps"))
        .expect("folder")
        .collect();
    assert!(left.is_empty(), "no copy and no temporary file: {left:?}");
}

/// Two syncs of one worktree update its index in turn: the second waits
/// for the lock that the first holds, then adds its files to those of the
/// first. Without the lock, the second would write its index over the
/// first one's.
#[test]
fn the_index_lock_keeps_the_updates_of_two_parallel_syncs() {
    let repository = Repository::new();
    let (indexes, target) = repository.worktree("one");
    write(&target.join(FILE), "lib-v1", at(100));
    write(&target.join(OTHER_FILE), "dep-v1", at(100));
    let lock_path = indexes.dir.join(LOCK_FILE);
    fs::create_dir_all(&indexes.dir).expect("index folder");
    let first = File::create(&lock_path).expect("lock file");
    flock(&first, FlockOperation::LockExclusive).expect("lock");

    let (events, received) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let second = report(&[(hash('b'), 6, "100", OTHER_FILE)]);
            record_files(
                &indexes,
                &target,
                "target",
                &repository.copy(),
                second.manifest(),
                &mut |event| {
                    events.send(format!("{event:?}")).expect("send");
                },
            )
            .expect("record");
            events.send("done".to_owned()).expect("send");
        });
        println!("step: wait until the second sync waits for the index lock");
        let wait = received.recv().expect("event");
        assert!(
            wait.starts_with("IndexWait"),
            "the second sync waits: {wait}"
        );

        println!("step: the first sync writes its index and lets go");
        let first_report = report(&[(hash('a'), 6, "100", FILE)]);
        let mut index = WorktreeIndex::new(target.parent().and_then(Path::to_str).expect("path"))
            .expect("absolute");
        let file = &first_report.manifest()[0];
        let entry = IndexEntry {
            stamp: stamp_of(&target.join(FILE)).expect("a file"),
            hash: file.hash(),
        };
        index.insert(format!("target/{FILE}"), entry);
        let text = index.to_text();
        write_state_file(&indexes.own, text.strip_suffix('\n').unwrap_or(&text)).expect("write");
        drop(first);
        assert_eq!(received.recv().expect("event"), "done");
    });

    let index = indexes.read_own().expect("an index");
    let paths: Vec<&str> = index.entries().map(|(path, _)| path).collect();
    assert_eq!(
        paths,
        [format!("target/{FILE}"), format!("target/{OTHER_FILE}")]
    );
}

/// An index that does not parse counts as none, so the next manifest
/// lists every file, and the next sync writes a new one. An entry whose
/// file changed leaves the index.
#[test]
fn a_broken_index_is_discarded_and_changed_files_leave_the_index() {
    let repository = Repository::new();
    let (indexes, target) = repository.worktree("one");
    assert_eq!(indexes.manifest_scope(), ManifestScope::All);
    write_state_file(&indexes.own, "cargo-offload target index 0\n").expect("write");
    assert_eq!(indexes.manifest_scope(), ManifestScope::All);

    write(&target.join(FILE), "lib-v1", at(100));
    repository.record(&indexes, &target, &report(&[(hash('a'), 6, "100", FILE)]));
    assert_eq!(indexes.manifest_scope(), ManifestScope::Changed);
    assert!(
        indexes
            .read_own()
            .expect("index")
            .get(&format!("target/{FILE}"))
            .is_some()
    );

    write(&target.join(FILE), "local!", at(150));
    repository.record(&indexes, &target, &report(&[]));
    assert_eq!(indexes.read_own().expect("index").entries().count(), 0);
}
