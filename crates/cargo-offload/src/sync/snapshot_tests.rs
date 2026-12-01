//! Snapshots of a local user repository, synced through the real runner into
//! a local remote home with `sh`. git runs without the configuration of the
//! host in both places.

use std::{
    collections::BTreeMap,
    env,
    fs::{self, Metadata},
    os::unix::{
        fs::{MetadataExt, symlink},
        process::CommandExt,
    },
    thread,
    time::{Duration, UNIX_EPOCH},
};

use offload_core::{
    BOOTSTRAP_COMMAND, ClientId, FileTimes, ObjectFormat, OutsidePaths, RemoteScript, Repair,
    RepositoryKey, ScriptCommand, ShellWord, SourceKey, SourceSync, TimeScope, WorktreeKey,
};
use tempfile::TempDir;

use super::*;
use crate::{
    cargo_command::CargoError,
    dashboard::Publisher,
    runner::{self, CallOutput, CallStop, LocalStreams, RunOutcome},
};

const CLIENT: ClientId = ClientId::from_bytes([7; ClientId::LEN]);

/// git without the system and global configuration of the host, with a
/// fixed identity for the commits of the fixture.
fn isolated_git() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid");
    command
}

/// Runs git in `dir` and returns its standard output.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = isolated_git()
        .current_dir(dir)
        .args(args)
        .stderr(Stdio::inherit())
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

fn write(dir: &Path, name: &str, content: &str) {
    fs::write(dir.join(name), content).expect("write fixture file");
}

/// A user repository with one commit of `files`.
fn user_repo(dir: &Path, files: &[(&str, &str)]) {
    user_repo_format(dir, files, "sha1");
}

fn user_repo_format(dir: &Path, files: &[(&str, &str)], object_format: &str) {
    fs::create_dir_all(dir).expect("create user repo");
    git(
        dir,
        &["init", "-q", &format!("--object-format={object_format}")],
    );
    for (name, content) in files {
        write(dir, name, content);
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
}

fn open(dir: &Path) -> Repository {
    Repository::discover_with(dir, isolated_git).expect("discover")
}

/// A snapshot of `repo` with the times of all files and no outside path.
fn take(repo: &Repository, known_targets: &[PathBuf]) -> Snapshot {
    repo.snapshot(
        known_targets,
        TimeScope::All,
        None,
        &OutsideItems::default(),
    )
    .expect("snapshot")
}

/// The commit of a snapshot of `repo` with the times of all files.
fn commit(repo: &Repository, known_targets: &[PathBuf]) -> CommitId {
    take(repo, known_targets).commit
}

/// The object folders of a snapshot of `repo` without nested repositories.
fn own_objects(repo: &Repository) -> ObjectFolders {
    ObjectFolders(vec![repo.user_objects().to_path_buf()])
}

fn host() -> Host {
    Host::parse("test-host".to_owned()).expect("valid host")
}

/// Files of a snapshot, as `git ls-tree -r` names them.
fn snapshot_files(repo: &Repository, snapshot: &CommitId) -> String {
    let mut ls_tree = repo.tool_git(&[]);
    ls_tree.args(["ls-tree", "-r", "--name-only", snapshot.as_str()]);
    String::from_utf8(run(Step::Pack, ls_tree, None).expect("ls-tree")).expect("UTF-8 names")
}

/// The content of the file `name` of a snapshot, from the tool objects and
/// the object folders `objects`.
fn snapshot_bytes(repo: &Repository, objects: &[PathBuf], snapshot: &str, name: &str) -> Vec<u8> {
    let mut show = repo.tool_git(objects);
    show.args(["cat-file", "blob", &format!("{snapshot}:{name}")]);
    run(Step::Pack, show, None).expect("cat-file")
}

fn snapshot_file(repo: &Repository, snapshot: &CommitId, name: &str) -> String {
    String::from_utf8(snapshot_bytes(repo, &[], snapshot.as_str(), name)).expect("UTF-8 content")
}

/// Every file under `dir` with its size, to compare a folder before and
/// after.
fn tree_listing(dir: &Path) -> BTreeMap<PathBuf, u64> {
    let mut listing = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("dir entry").path();
            let metadata = fs::symlink_metadata(&path).expect("metadata");
            if metadata.is_dir() {
                pending.push(path);
            } else {
                listing.insert(path, metadata.len());
            }
        }
    }
    listing
}

/// The state of the user repository that a snapshot must not change.
fn user_state(dir: &Path) -> (String, String, String, BTreeMap<PathBuf, u64>) {
    (
        git(dir, &["for-each-ref"]),
        git(dir, &["ls-files", "-s"]),
        git(dir, &["rev-parse", "HEAD"]),
        tree_listing(&dir.join(".git/objects")),
    )
}

#[test]
fn snapshot_leaves_the_user_repository_unchanged() {
    let temp = TempDir::new().expect("temp dir");
    // A `:` in the path needs quotes in GIT_ALTERNATE_OBJECT_DIRECTORIES.
    let dir = temp.path().join("user:repo");
    user_repo(
        &dir,
        &[
            (".gitignore", "*.log\n"),
            ("staged.txt", "staged 1\n"),
            ("unstaged.txt", "unstaged 1\n"),
            ("renamed.txt", "renamed\n"),
            ("deleted.txt", "deleted\n"),
        ],
    );
    write(&dir, "staged.txt", "staged 2\n");
    git(&dir, &["add", "staged.txt"]);
    write(&dir, "unstaged.txt", "unstaged 2\n");
    git(&dir, &["mv", "renamed.txt", "moved.txt"]);
    fs::remove_file(dir.join("deleted.txt")).expect("delete");
    write(&dir, "untracked.txt", "untracked\n");
    write(&dir, "secret.log", "ignored\n");
    let before = user_state(&dir);

    let repo = open(&dir);
    let snapshot = commit(&repo, &[]);

    assert_eq!(
        user_state(&dir),
        before,
        "refs, index, HEAD, or objects changed"
    );
    assert_eq!(
        snapshot_files(&repo, &snapshot),
        ".gitignore\nmoved.txt\nstaged.txt\nunstaged.txt\nuntracked.txt\n"
    );
    assert_eq!(snapshot_file(&repo, &snapshot, "staged.txt"), "staged 2\n");
    assert_eq!(
        snapshot_file(&repo, &snapshot, "unstaged.txt"),
        "unstaged 2\n"
    );
    assert_eq!(
        commit(&repo, &[]),
        snapshot,
        "an unchanged tree gives the same snapshot"
    );
}

/// A file that the user's index tracks goes into every snapshot although
/// an ignore rule matches it, until the user removes it from that index.
#[test]
fn tracked_ignored_files_follow_the_user_index() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(
        &dir,
        &[
            (".gitignore", "*ledger-*/\ntarget/\n"),
            ("Cargo.toml", "[workspace]\n"),
        ],
    );
    let ledger = dir.join("node/bft/ledger-service");
    fs::create_dir_all(&ledger).expect("ledger folder");
    write(&ledger, "Cargo.toml", "[package]\n");
    cargo_tag(&dir.join("target"));
    fs::create_dir_all(dir.join("target/debug")).expect("profile folder");
    write(&dir.join("target"), "debug/output", "build output\n");
    git(
        &dir,
        &[
            "add",
            "-f",
            "node/bft/ledger-service/Cargo.toml",
            "target/CACHEDIR.TAG",
            "target/debug/output",
        ],
    );
    git(&dir, &["commit", "-q", "-m", "track ignored files"]);
    let before = user_state(&dir);

    let repo = open(&dir);
    let first = commit(&repo, &[]);
    assert_eq!(
        snapshot_files(&repo, &first),
        ".gitignore\nCargo.toml\nnode/bft/ledger-service/Cargo.toml\n"
    );
    assert_eq!(user_state(&dir), before, "the user repository is read-only");

    println!("step: an uncommitted edit syncs");
    write(&ledger, "Cargo.toml", "[package]\n# edited\n");
    let edited = commit(&repo, &[]);
    assert_eq!(
        snapshot_file(&repo, &edited, "node/bft/ledger-service/Cargo.toml"),
        "[package]\n# edited\n"
    );

    println!("step: a deletion on disk drops the file");
    fs::remove_file(ledger.join("Cargo.toml")).expect("delete tracked file");
    assert_eq!(
        snapshot_files(&repo, &commit(&repo, &[])),
        ".gitignore\nCargo.toml\n"
    );

    println!("step: a recreated file returns, then `git rm --cached` drops it");
    write(&ledger, "Cargo.toml", "[package]\n# recreated\n");
    assert_eq!(
        snapshot_files(&repo, &commit(&repo, &[])),
        ".gitignore\nCargo.toml\nnode/bft/ledger-service/Cargo.toml\n"
    );
    git(
        &dir,
        &["rm", "--cached", "node/bft/ledger-service/Cargo.toml"],
    );
    assert_eq!(
        snapshot_files(&repo, &commit(&repo, &[])),
        ".gitignore\nCargo.toml\n"
    );
}

#[test]
fn snapshot_takes_the_content_and_not_the_lfs_pointer() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(&dir, &[(".gitattributes", "*.bin filter=lfs\n")]);
    // A stand-in clean filter that would store a pointer.
    git(&dir, &["config", "filter.lfs.clean", "echo pointer"]);
    git(&dir, &["config", "filter.lfs.required", "true"]);
    write(&dir, "data.bin", "content\n");

    let repo = open(&dir);
    let snapshot = commit(&repo, &[]);
    assert_eq!(snapshot_file(&repo, &snapshot, "data.bin"), "content\n");
}

/// A local "remote home" that runs the bootstrap with `sh`, in its own
/// process group as sshd starts a session without a TTY.
struct Remote {
    home: TempDir,
}

impl Remote {
    fn new() -> Self {
        Self {
            home: TempDir::new().expect("remote home"),
        }
    }

    fn root(&self) -> &str {
        self.home.path().to_str().expect("UTF-8 temp path")
    }

    fn work_dir(&self, repo: &Repository) -> PathBuf {
        let worktree = WorktreeKey::new(CLIENT, repo.worktree()).expect("absolute worktree");
        self.home
            .path()
            .join("ws")
            .join(worktree.as_str())
            .join("src")
    }

    /// One call: the sync of `plan` without file times, then `true` as the
    /// command.
    fn call(&self, repo: &Repository, plan: &SyncPlan) -> (RunOutcome, Option<Vec<u8>>) {
        let times = FileTimes::new(TimeScope::All);
        self.call_with(repo, plan, &times, None, &own_objects(repo))
    }

    /// One call: the sync of `plan` with `times` and the `outside` tree,
    /// whose pack reads `objects`, then `true` as the command.
    fn call_with(
        &self,
        repo: &Repository,
        plan: &SyncPlan,
        times: &FileTimes,
        outside: Option<&OutsideTree>,
        objects: &ObjectFolders,
    ) -> (RunOutcome, Option<Vec<u8>>) {
        let repository =
            RepositoryKey::new(CLIENT, repo.common_git_dir()).expect("absolute git dir");
        let worktree = WorktreeKey::new(CLIENT, repo.worktree()).expect("absolute worktree");
        let sync = SourceSync::new(self.root(), &repository, &worktree, repo.object_format())
            .expect("no NUL byte");
        let command = ScriptCommand::new(ShellWord::quote("true").expect("no NUL byte"));
        let builder = RemoteScript::builder(sync.workspace(), sync.work_dir(), command);
        let script = sync.apply_to(builder, plan, times, outside).build();
        let pack = repo.pack(plan, objects).expect("pack");

        let mut transport = Command::new("sh");
        transport
            .arg("-c")
            .arg(BOOTSTRAP_COMMAND)
            .current_dir(self.home.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .process_group(0);
        let mut output = Vec::new();
        let stop = CallStop::default();
        let outcome = runner::run(
            transport,
            &script,
            pack.as_deref(),
            &mut CallOutput {
                output: &mut output,
                publisher: &Publisher::disabled(),
                streams: LocalStreams::TERMINALS,
            },
            &stop,
        )
        .expect("run");
        assert!(output.is_empty(), "`true` prints nothing");
        (outcome, pack)
    }

    /// A sync as the client does it: assume the confirmed snapshots and
    /// send the times of the changed files, or of all files when the host
    /// confirmed no snapshot of the worktree; on `stale tree` forget the
    /// confirmed snapshots and send a full pack once; on `stale times`
    /// send the times of all files once; record the snapshot after
    /// `ready`. Returns the bytes of the pack that applied, and the repair
    /// that the first call asked for.
    fn sync_repaired(&self, repo: &Repository) -> (Option<usize>, Option<Repair>) {
        self.sync_with(repo, &OutsideItems::default())
    }

    /// [`Remote::sync_repaired`] with the `outside` paths.
    fn sync_with(
        &self,
        repo: &Repository,
        outside: &OutsideItems,
    ) -> (Option<usize>, Option<Repair>) {
        let confirmed = repo.confirmed(&host());
        let worktree = WorktreeKey::new(CLIENT, repo.worktree()).expect("absolute worktree");
        let scope = if confirmed.holds(&worktree).expect("read the record") {
            TimeScope::Changed
        } else {
            TimeScope::All
        };
        let snapshot = repo.snapshot(&[], scope, None, outside).expect("snapshot");
        let plan = SyncPlan::new(snapshot.commit.clone(), confirmed.load().expect("load"));
        let call = |plan: &SyncPlan, snapshot: &Snapshot| {
            self.call_with(
                repo,
                plan,
                &snapshot.times,
                snapshot.outside.as_ref(),
                &snapshot.objects,
            )
        };
        let (outcome, pack) = call(&plan, &snapshot);
        let (repair, (outcome, pack)) = match outcome {
            RunOutcome::Repair(Repair::StaleTree) => {
                confirmed.forget_all().expect("forget");
                let full = repo
                    .snapshot(&[], TimeScope::All, None, outside)
                    .expect("snapshot");
                let plan = SyncPlan::new(full.commit.clone(), []);
                (Some(Repair::StaleTree), call(&plan, &full))
            }
            RunOutcome::Repair(Repair::StaleTimes) => {
                let full = repo
                    .snapshot(&[], TimeScope::All, None, outside)
                    .expect("snapshot");
                (Some(Repair::StaleTimes), call(&plan, &full))
            }
            other => (None, (other, pack)),
        };
        assert_finished(outcome);
        confirmed
            .confirm(&worktree, &snapshot.commit)
            .expect("confirm");
        (pack.map(|pack| pack.len()), repair)
    }

    /// [`Remote::sync_repaired`] without its repair.
    fn sync(&self, repo: &Repository) -> Option<usize> {
        self.sync_repaired(repo).0
    }
}

fn assert_finished(outcome: RunOutcome) {
    match outcome {
        RunOutcome::Finished {
            exit,
            paths: None,
            report: None,
        } => assert!(exit.success(), "{exit}"),
        other => panic!("unexpected outcome {other:?}"),
    }
}

fn file_identity(metadata: &Metadata) -> (u64, i64, i64) {
    (metadata.ino(), metadata.mtime(), metadata.mtime_nsec())
}

#[test]
fn unchanged_file_keeps_its_time_and_deleted_file_goes() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(
        &dir,
        &[
            ("kept.txt", "kept\n"),
            ("edited.txt", "old\n"),
            ("deleted.txt", "x\n"),
        ],
    );
    let repo = open(&dir);
    let remote = Remote::new();
    println!("step: first sync");
    remote.sync(&repo).expect("the first sync sends a pack");
    let src = remote.work_dir(&repo);
    let kept = fs::metadata(src.join("kept.txt")).expect("kept file");

    write(&dir, "edited.txt", "new\n");
    fs::remove_file(dir.join("deleted.txt")).expect("delete");
    println!("step: second sync");
    remote.sync(&repo).expect("a changed tree sends a pack");

    let kept_after = fs::metadata(src.join("kept.txt")).expect("kept file");
    assert_eq!(file_identity(&kept_after), file_identity(&kept));
    assert_eq!(
        fs::read_to_string(src.join("edited.txt")).expect("read"),
        "new\n"
    );
    assert!(!src.join("deleted.txt").exists(), "deleted file stays");

    println!("step: sync without a change");
    assert_eq!(remote.sync(&repo), None, "an unchanged tree sends no pack");
}

#[test]
fn missing_base_gives_stale_tree_then_a_full_pack_succeeds() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(&dir, &[("file.txt", "one\n")]);
    let repo = open(&dir);
    println!("step: sync to the first remote home");
    Remote::new().sync(&repo).expect("pack");

    // The host lost its state: a new remote home under the same host name.
    let remote = Remote::new();
    write(&dir, "file.txt", "two\n");
    let confirmed = repo.confirmed(&host());
    let assumed = confirmed.load().expect("load");
    assert_eq!(assumed.len(), 1);
    let snapshot = commit(&repo, &[]);
    println!("step: call with the lost base");
    let (outcome, _) = remote.call(&repo, &SyncPlan::new(snapshot.clone(), assumed));
    assert!(matches!(outcome, RunOutcome::Repair(Repair::StaleTree)));

    println!("step: call with a full pack");
    let (outcome, pack) = remote.call(&repo, &SyncPlan::new(snapshot, []));
    assert_finished(outcome);
    assert!(pack.is_some(), "a full pack");
    let src = remote.work_dir(&repo);
    assert_eq!(
        fs::read_to_string(src.join("file.txt")).expect("read"),
        "two\n"
    );
}

/// The object count of a pack: a 4-byte big-endian number after the
/// `PACK` signature and the version.
fn pack_objects(pack: &[u8]) -> u32 {
    assert_eq!(&pack[..4], b"PACK");
    u32::from_be_bytes(pack[8..12].try_into().expect("4 bytes"))
}

/// A user repository and a linked worktree, with enough content that a
/// full pack is clearly larger than a delta.
fn two_worktrees(temp: &TempDir) -> (Repository, Repository) {
    let main = temp.path().join("main");
    // xorshift64 lines: content that zlib cannot shrink much, so the size
    // of a full pack follows the size of the files.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut lines = |count: usize| -> String {
        (0..count)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                format!("{state:016x}\n")
            })
            .collect()
    };
    let (a, b) = (lines(200), lines(400));
    user_repo(&main, &[("a.txt", &a), ("b.txt", &b), ("c.txt", "c\n")]);
    let linked = temp.path().join("linked");
    git(
        &main,
        &["worktree", "add", "-q", linked.to_str().expect("UTF-8")],
    );
    (open(&main), open(&linked))
}

#[test]
fn first_sync_of_a_second_worktree_sends_only_the_difference() {
    let temp = TempDir::new().expect("temp dir");
    let (main, linked) = two_worktrees(&temp);
    let remote = Remote::new();
    println!("step: sync the first worktree");
    let full = remote.sync(&main).expect("full pack");

    let edited = format!(
        "{}changed\n",
        fs::read_to_string(linked.worktree().join("a.txt")).expect("read")
    );
    write(linked.worktree(), "a.txt", &edited);
    let confirmed = linked.confirmed(&host()).load().expect("load");
    let snapshot = commit(&linked, &[]);
    let plan = SyncPlan::new(snapshot.clone(), confirmed);
    let full_of_linked = linked
        .pack(&SyncPlan::new(snapshot, []), &own_objects(&linked))
        .expect("pack")
        .expect("a full pack");
    println!("step: first sync of the second worktree");
    let (outcome, pack) = remote.call(&linked, &plan);
    assert_finished(outcome);
    let pack = pack.expect("a delta pack");

    // The snapshot, the helper commit, the root tree, and `a.txt`.
    assert_eq!(pack_objects(&pack), 4);
    assert!(
        pack.len() * 10 < full_of_linked.len() && pack.len() * 10 < full,
        "delta pack {} bytes, full packs {} and {full} bytes",
        pack.len(),
        full_of_linked.len()
    );
    let src = remote.work_dir(&linked);
    assert_eq!(fs::read_to_string(src.join("a.txt")).expect("read"), edited);
}

#[test]
fn two_worktrees_sync_at_the_same_time() {
    let temp = TempDir::new().expect("temp dir");
    let (main, linked) = two_worktrees(&temp);
    let remote = Remote::new();
    for round in 0..2 {
        for repo in [&main, &linked] {
            let content = format!("round {round} in {}\n", repo.worktree().display());
            write(repo.worktree(), "c.txt", &content);
        }
        println!("step: round {round}");
        thread::scope(|scope| {
            let first = scope.spawn(|| remote.sync(&main));
            let second = scope.spawn(|| remote.sync(&linked));
            for sync in [first, second] {
                assert!(sync.join().expect("sync thread").is_some(), "changed tree");
            }
        });
        for repo in [&main, &linked] {
            let synced = fs::read_to_string(remote.work_dir(repo).join("c.txt")).expect("read");
            assert_eq!(
                synced,
                format!("round {round} in {}\n", repo.worktree().display())
            );
        }
    }
    let confirmed = main.confirmed(&host()).load().expect("load");
    assert_eq!(confirmed.len(), 2, "both worktrees kept their entry");
}

#[test]
fn unreadable_or_other_confirmed_snapshot_versions_are_ignored_and_replaced() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(&dir, &[("a.txt", "a\n")]);
    let repo = open(&dir);
    let record = repo
        .common_git_dir()
        .join("cargo-offload/v1/confirmed/test-host.snapshots");
    fs::create_dir_all(record.parent().expect("parent")).expect("record folder");
    fs::write(&record, "cargo-offload confirmed snapshots 0\nold data\n").expect("old record");
    let confirmed = repo.confirmed(&host());
    let worktree = WorktreeKey::new(CLIENT, repo.worktree()).expect("worktree key");

    assert!(confirmed.load().expect("ignore old version").is_empty());
    assert!(!confirmed.holds(&worktree).expect("ignore old version"));
    let snapshot = CommitId::parse(&"1".repeat(40)).expect("commit ID");
    confirmed.confirm(&worktree, &snapshot).expect("replace");
    assert_eq!(confirmed.load().expect("load"), vec![snapshot.clone()]);
    assert!(
        fs::read_to_string(&record)
            .expect("record")
            .starts_with("cargo-offload confirmed snapshots 1\n")
    );

    fs::write(
        &record,
        "cargo-offload confirmed snapshots 1\nnot a record\n",
    )
    .expect("malformed record");
    assert!(
        confirmed
            .load()
            .expect("ignore malformed record")
            .is_empty()
    );
    confirmed.confirm(&worktree, &snapshot).expect("replace");
    assert_eq!(confirmed.load().expect("load"), vec![snapshot]);
}

/// Writes `CACHEDIR.TAG` into `folder` as Cargo does: the signature, then
/// comment lines.
fn cargo_tag(folder: &Path) {
    fs::create_dir_all(folder).expect("target folder");
    let mut tag = CACHE_TAG_SIGNATURE.to_vec();
    tag.extend_from_slice(b"\n# This file is a cache directory tag created by cargo.\n");
    fs::write(folder.join(CACHE_TAG), tag).expect("write tag");
}

/// A user repository in `temp` with one committed `Cargo.toml`; no file
/// ignores a target folder.
fn target_repo(temp: &TempDir) -> PathBuf {
    let dir = temp.path().join("user");
    user_repo(&dir, &[("Cargo.toml", "[workspace]\n")]);
    dir
}

/// Rule 1: a folder with Cargo's tag stays out, at the top and in a
/// subfolder workspace; a `CACHEDIR.TAG` without the signature marks none.
#[test]
fn a_folder_with_the_cache_tag_stays_out_of_the_snapshot() {
    let temp = TempDir::new().expect("temp dir");
    let dir = target_repo(&temp);
    cargo_tag(&dir.join("target"));
    write(&dir.join("target"), "app", "binary");
    cargo_tag(&dir.join("tools/cli/target"));
    write(&dir.join("tools/cli/target"), "out", "output");
    fs::create_dir_all(dir.join("fixtures")).expect("fixtures");
    write(&dir.join("fixtures"), CACHE_TAG, "not a cache tag\n");

    let repo = open(&dir);
    let snapshot = commit(&repo, &[]);

    assert_eq!(
        snapshot_files(&repo, &snapshot),
        "Cargo.toml\nfixtures/CACHEDIR.TAG\n"
    );
}

/// Rule 2: a link to a folder with the tag or with a profile folder stays
/// out, as mbx keeps `target`; a link to another folder stays in.
#[test]
fn a_link_to_a_target_folder_stays_out_of_the_snapshot() {
    let temp = TempDir::new().expect("temp dir");
    let dir = target_repo(&temp);
    let tagged = temp.path().join("mbx/tagged");
    cargo_tag(&tagged);
    let profile = temp.path().join("mbx/untagged/check/debug");
    fs::create_dir_all(&profile).expect("profile folder");
    write(&profile, ".cargo-lock", "");
    let plain = temp.path().join("plain");
    fs::create_dir_all(&plain).expect("plain folder");
    fs::create_dir_all(dir.join("a")).expect("folder");
    symlink(&tagged, dir.join("a/target")).expect("link");
    symlink(temp.path().join("mbx/untagged"), dir.join("target")).expect("link");
    symlink(&plain, dir.join("notes")).expect("link");

    let repo = open(&dir);
    let snapshot = commit(&repo, &[]);

    assert_eq!(snapshot_files(&repo, &snapshot), "Cargo.toml\nnotes\n");
}

/// Rules 3 and 4: the folders that the client knows, the folder of the
/// last report and the empty link that mbx names, stay out without a tag;
/// the files of a target folder that an earlier snapshot took leave the
/// tool index.
#[test]
fn known_target_folders_stay_out_of_the_snapshot() {
    let temp = TempDir::new().expect("temp dir");
    let dir = target_repo(&temp);
    fs::create_dir_all(dir.join("out/debug")).expect("folder");
    write(&dir.join("out/debug"), "app", "binary");
    let empty = temp.path().join("mbx/empty");
    fs::create_dir_all(&empty).expect("mbx folder");
    fs::create_dir_all(dir.join("sub")).expect("folder");
    symlink(&empty, dir.join("sub/target")).expect("link");
    let repo = open(&dir);
    assert_eq!(
        snapshot_files(&repo, &commit(&repo, &[])),
        "Cargo.toml\nout/debug/app\nsub/target\n",
        "unknown and untagged, both look like sources"
    );

    println!("step: a report named `out`, and mbx names `sub/target`");
    let known = [PathBuf::from("out"), PathBuf::from("sub/target")];
    let snapshot = commit(&repo, &known);
    assert_eq!(snapshot_files(&repo, &snapshot), "Cargo.toml\n");
}

/// An untracked source folder without a tag and without a profile folder
/// goes into the snapshot.
#[test]
fn an_untracked_source_folder_goes_into_the_snapshot() {
    let temp = TempDir::new().expect("temp dir");
    let dir = target_repo(&temp);
    fs::create_dir_all(dir.join("crates/new/src")).expect("folder");
    write(&dir.join("crates/new/src"), "lib.rs", "pub fn f() {}\n");
    write(&dir.join("crates/new"), "Cargo.toml", "[package]\n");

    let repo = open(&dir);
    let snapshot = commit(&repo, &[]);

    assert_eq!(
        snapshot_files(&repo, &snapshot),
        "Cargo.toml\ncrates/new/Cargo.toml\ncrates/new/src/lib.rs\n"
    );
}

/// The file time of `path` in nanoseconds since the Unix epoch.
fn mtime_nanos(path: &Path) -> u64 {
    let metadata = fs::metadata(path).expect("metadata");
    let secs = u64::try_from(metadata.mtime()).expect("after the epoch");
    let nanos = u64::try_from(metadata.mtime_nsec()).expect("a fraction");
    secs * 1_000_000_000 + nanos
}

fn set_mtime_nanos(path: &Path, nanos: u64) {
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(UNIX_EPOCH + Duration::from_nanos(nanos)))
        .expect("set the file time");
}

/// 2023-11-14, with a fraction that a time in seconds would lose. It lies
/// before the tool index is written: git checks the content of a file whose
/// time is not before the index ("racily clean"), and `git diff-files`
/// then does not report a file whose time alone changed.
const LOCAL_TIME: u64 = 1_700_000_000_123_456_789;

/// One second in nanoseconds. git compares file times in whole seconds
/// unless it is built with `USE_NSEC`, so the times of one file differ by
/// whole seconds in the tests.
const SECOND: u64 = 1_000_000_000;

/// The remote work tree takes the local time of every file on the first
/// sync, then of each changed or touched file, to the nanosecond (D-043).
#[test]
fn the_remote_work_tree_takes_the_local_file_times() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(
        &dir,
        &[
            ("kept.txt", "kept\n"),
            ("edited.txt", "old\n"),
            ("touched.txt", "same\n"),
        ],
    );
    write(&dir, "untracked.txt", "new\n");
    for (index, name) in ["kept.txt", "edited.txt", "touched.txt", "untracked.txt"]
        .iter()
        .enumerate()
    {
        set_mtime_nanos(&dir.join(name), LOCAL_TIME + index as u64 * SECOND);
    }
    let repo = open(&dir);
    let remote = Remote::new();
    let src = remote.work_dir(&repo);

    println!("step: the first sync sends the times of all files");
    remote.sync(&repo).expect("a pack");
    for name in ["kept.txt", "edited.txt", "touched.txt", "untracked.txt"] {
        assert_eq!(
            mtime_nanos(&src.join(name)),
            mtime_nanos(&dir.join(name)),
            "{name}"
        );
    }

    println!("step: an edit and a touch send their times");
    write(&dir, "edited.txt", "new\n");
    set_mtime_nanos(&dir.join("edited.txt"), LOCAL_TIME + 10 * SECOND);
    set_mtime_nanos(&dir.join("touched.txt"), LOCAL_TIME + 11 * SECOND);
    let kept_before = fs::metadata(src.join("kept.txt")).expect("kept");
    assert_eq!(remote.sync_repaired(&repo).1, None, "no repair");
    assert_eq!(
        fs::read_to_string(src.join("edited.txt")).expect("read"),
        "new\n"
    );
    assert_eq!(
        mtime_nanos(&src.join("edited.txt")),
        LOCAL_TIME + 10 * SECOND
    );
    assert_eq!(
        mtime_nanos(&src.join("touched.txt")),
        LOCAL_TIME + 11 * SECOND
    );
    let kept_after = fs::metadata(src.join("kept.txt")).expect("kept");
    assert_eq!(
        (
            kept_after.mtime_nsec(),
            kept_after.ctime(),
            kept_after.ctime_nsec()
        ),
        (
            kept_before.mtime_nsec(),
            kept_before.ctime(),
            kept_before.ctime_nsec()
        ),
        "an unchanged file is neither written nor touched"
    );
}

/// git without the configuration of the host that, before `git add` reads
/// the files, writes `racy.txt` again with new content and a newer time.
fn racing_git() -> Command {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(
            r#"case " $* " in
  *" add "*) printf 'new\n' >racy.txt && touch -m -d 2030-01-01T00:00:00Z racy.txt ;;
esac
exec git "$@""#,
        )
        .arg("sh")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    command
}

/// A file that changes after the client read its time and before git read
/// its content reaches the remote host with the new content and the older
/// time. The local file is then newer than the remote one, so local Cargo
/// builds again; it never takes the old build for the new content.
#[test]
fn a_file_changed_after_its_time_was_read_keeps_the_older_time() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(&dir, &[("racy.txt", "old\n")]);
    set_mtime_nanos(&dir.join("racy.txt"), LOCAL_TIME);
    let repo = Repository::discover_with(&dir, racing_git).expect("discover");
    let remote = Remote::new();

    remote.sync(&repo).expect("a pack");

    let src = remote.work_dir(&repo);
    assert_eq!(
        fs::read_to_string(src.join("racy.txt")).expect("read"),
        "new\n"
    );
    assert_eq!(
        mtime_nanos(&src.join("racy.txt")),
        LOCAL_TIME,
        "the time read first"
    );
    assert!(
        mtime_nanos(&dir.join("racy.txt")) > LOCAL_TIME,
        "the local file is newer"
    );
}

/// The remote work tree is a git work tree of the snapshot through its
/// `.git` file: git and Cargo there list the files of the snapshot. The
/// `.git` file stays out of the snapshot and survives later checkouts.
#[test]
fn the_remote_work_tree_is_a_git_work_tree_of_the_snapshot() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(&dir, &[("a.txt", "a\n"), ("gone.txt", "x\n")]);
    write(&dir, "untracked.txt", "u\n");
    let repo = open(&dir);
    let remote = Remote::new();
    let src = remote.work_dir(&repo);
    let remote_git = |args: &[&str]| -> String {
        let output = isolated_git()
            .current_dir(&src)
            .args(args)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).expect("UTF-8")
    };

    let check = |step: &str| {
        println!("step: {step}");
        remote.sync(&repo);
        let snapshot = commit(&repo, &[]);
        let git_dir = fs::canonicalize(src.parent().expect("workspace"))
            .expect("workspace")
            .join("git");
        assert_eq!(
            fs::read_to_string(src.join(".git")).expect("the .git file"),
            format!("gitdir: {}\n", git_dir.display())
        );
        assert_eq!(
            remote_git(&["rev-parse", "--is-bare-repository"]),
            "false\n"
        );
        assert_eq!(remote_git(&["rev-parse", "HEAD"]), format!("{snapshot}\n"));
        assert_eq!(remote_git(&["ls-files"]), snapshot_files(&repo, &snapshot));
        assert_eq!(
            remote_git(&["status", "--porcelain"]),
            "",
            "a clean work tree"
        );
        assert!(
            !snapshot_files(&repo, &snapshot).contains(".git"),
            "the .git file is no file of the snapshot"
        );
    };
    check("first sync");
    fs::remove_file(dir.join("gone.txt")).expect("delete");
    check("a sync that deletes a file");
    assert!(!src.join("gone.txt").exists());
}

/// Within the current workspace layout, another file-time format is
/// ignored and replaced by a full time sync, not migrated (D-055).
#[test]
fn another_file_time_version_is_replaced_without_replacing_the_workspace() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(&dir, &[("a.txt", "a\n")]);
    set_mtime_nanos(&dir.join("a.txt"), LOCAL_TIME);
    let repo = open(&dir);
    let remote = Remote::new();
    remote.sync(&repo).expect("first sync");
    let src = remote.work_dir(&repo);
    let workspace = src.parent().expect("workspace");
    fs::write(workspace.join("version"), "0\n").expect("old time version");
    fs::write(workspace.join("keep"), "current layout data").expect("workspace data");
    set_mtime_nanos(&src.join("a.txt"), LOCAL_TIME + 100);

    assert_eq!(remote.sync_repaired(&repo).1, Some(Repair::StaleTimes));
    assert_eq!(
        fs::read_to_string(workspace.join("version")).expect("version"),
        "1\n"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("keep")).expect("kept"),
        "current layout data"
    );
    assert_eq!(mtime_nanos(&src.join("a.txt")), LOCAL_TIME);
}

/// A workspace without the current layout marker is deleted and created
/// again, never migrated (D-055). `stale tree` makes the client forget its
/// confirmed snapshots, so the next call sends a full pack and all times.
#[test]
fn a_workspace_of_another_layout_is_replaced_and_gets_a_full_sync() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(&dir, &[("a.txt", "a\n"), ("b.txt", "b\n")]);
    set_mtime_nanos(&dir.join("a.txt"), LOCAL_TIME);
    set_mtime_nanos(&dir.join("b.txt"), LOCAL_TIME + 1);
    let repo = open(&dir);
    let remote = Remote::new();
    let src = remote.work_dir(&repo);
    let workspace = src.parent().expect("workspace").to_path_buf();

    println!("step: a workspace without the current layout marker");
    remote.sync(&repo).expect("a pack");
    fs::rename(workspace.join("git/index"), workspace.join("index")).expect("old index");
    fs::remove_dir_all(workspace.join("git")).expect("no git folder");
    fs::remove_file(workspace.join("version")).expect("no version file");
    fs::remove_file(workspace.join("layout-version")).expect("no layout marker");
    fs::remove_file(src.join(".git")).expect("no .git file");
    fs::create_dir_all(workspace.join("calls")).expect("calls folder");
    fs::write(workspace.join("calls/old-call"), "").expect("old call marker");
    for name in ["a.txt", "b.txt"] {
        set_mtime_nanos(&src.join(name), LOCAL_TIME + 100);
    }

    println!("step: the next call replaces it and sends a full sync");
    assert_eq!(remote.sync_repaired(&repo).1, Some(Repair::StaleTree));
    assert!(
        !workspace.join("index").exists(),
        "the old index was not moved"
    );
    assert!(!workspace.join("calls/old-call").exists());
    assert!(workspace.join("git/index").is_file());
    assert_eq!(
        fs::read_to_string(workspace.join("layout-version")).expect("layout version"),
        "1\n"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("version")).expect("version"),
        "1\n"
    );
    assert_eq!(mtime_nanos(&src.join("a.txt")), LOCAL_TIME);
    assert_eq!(mtime_nanos(&src.join("b.txt")), LOCAL_TIME + 1);

    println!("step: later calls need no repair");
    write(&dir, "a.txt", "edited\n");
    assert_eq!(remote.sync_repaired(&repo).1, None);
    assert_eq!(
        mtime_nanos(&src.join("a.txt")),
        mtime_nanos(&dir.join("a.txt"))
    );
}

/// Runs the Cargo of the dev shell with `args` in `dir`, without the
/// environment of the host, and without network or mbx.
fn cargo(dir: &Path, home: &Path, args: &[&str]) {
    let output = Command::new("cargo")
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", env::var_os("PATH").expect("PATH names cargo"))
        .env("HOME", home)
        .env("CARGO_HOME", home.join("cargo"))
        .env("MBX_DISABLE", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run cargo");
    assert!(output.status.success(), "cargo {args:?}: {output:?}");
}

/// The value that Cargo derived from the newest package file for the doc
/// unit of the package `listed` in `target`: `"<secs>.<nanos>s (<path>)"`.
fn doc_precalculated(target: &Path) -> String {
    let mut pending = vec![target.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .file_name()
                .is_some_and(|name| name == "doc-lib-listed.json")
            {
                let json = fs::read_to_string(&path).expect("fingerprint");
                let start = json
                    .find(r#""Precalculated":""#)
                    .expect("a precalculated value")
                    + r#""Precalculated":""#.len();
                let end = json[start..].find('"').expect("its end");
                return json[start..start + end].to_owned();
            }
        }
    }
    panic!("no doc unit in {}", target.display());
}

/// Remote Cargo lists the package files through the `.git` file as local
/// Cargo does: the newest file is untracked locally and hidden, which only
/// a git listing names, so a walk of the folder would name another file.
/// Both sides then give the doc unit the same value (D-043).
#[test]
fn remote_cargo_lists_the_package_files_as_local_cargo() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(
        &dir,
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"listed\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                 [lib]\npath = \"lib.rs\"\n",
            ),
            ("lib.rs", "//! A package for the listing.\n"),
        ],
    );
    write(&dir, ".notes.toml", "untracked = true\n");
    for name in ["Cargo.toml", "lib.rs"] {
        set_mtime_nanos(&dir.join(name), LOCAL_TIME);
    }
    set_mtime_nanos(&dir.join(".notes.toml"), LOCAL_TIME + 1_000_000);
    let repo = open(&dir);
    let remote = Remote::new();
    remote.sync(&repo).expect("a pack");

    println!("step: cargo doc on both sides");
    let home = temp.path().join("home");
    fs::create_dir(&home).expect("home");
    let (local_target, remote_target) = (temp.path().join("t-local"), temp.path().join("t-remote"));
    let doc = |dir: &Path, target: &Path| {
        let target = target.to_str().expect("UTF-8 temp path");
        cargo(dir, &home, &["doc", "--offline", "--target-dir", target]);
    };
    doc(&dir, &local_target);
    doc(&remote.work_dir(&repo), &remote_target);

    let local = doc_precalculated(&local_target);
    assert!(local.ends_with("s (.notes.toml)"), "{local}");
    assert_eq!(doc_precalculated(&remote_target), local);
}

/// Adds the repository `source` as the submodule `path` of `dir`, with the
/// file protocol that git refuses by default.
fn add_submodule(dir: &Path, source: &Path, path: &str) {
    let source = source.to_str().expect("UTF-8 temp path");
    git(
        dir,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            source,
            path,
        ],
    );
    git(dir, &["commit", "-q", "-m", &format!("add {path}")]);
}

/// The paths and the object types of the entries of a snapshot tree.
fn snapshot_entries(repo: &Repository, objects: &[PathBuf], snapshot: &str) -> Vec<String> {
    let mut ls_tree = repo.tool_git(objects);
    ls_tree.args(["ls-tree", "-r", "--format=%(objecttype) %(path)", snapshot]);
    String::from_utf8(run(Step::Pack, ls_tree, None).expect("ls-tree"))
        .expect("UTF-8 names")
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A repository with an initialized submodule, which has a nested
/// submodule and uncommitted changes, and a submodule without a checkout.
/// The snapshot holds the files of both initialized repositories as
/// regular entries, with their uncommitted changes and their local times,
/// and the remote work tree gets them. The submodule without a checkout is
/// an empty folder locally and stays out of the snapshot.
#[test]
fn submodule_content_reaches_the_remote_work_tree() {
    let temp = TempDir::new().expect("temp dir");
    let inner = temp.path().join("inner");
    user_repo(&inner, &[("inner.txt", "inner 1\n")]);
    let sub = temp.path().join("sub");
    user_repo(
        &sub,
        &[(".gitignore", "*ledger-*/\n"), ("lib.rs", "committed\n")],
    );
    fs::create_dir_all(sub.join("node/ledger-service")).expect("ledger folder");
    write(&sub.join("node/ledger-service"), "lib.rs", "ledger 1\n");
    git(&sub, &["add", "-f", "node/ledger-service/lib.rs"]);
    git(&sub, &["commit", "-q", "-m", "track an ignored ledger"]);
    add_submodule(&sub, &inner, "inner");

    let dir = temp.path().join("user");
    user_repo(&dir, &[("main.rs", "main\n")]);
    add_submodule(&dir, &sub, "sub");
    git(
        &dir,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "-q",
            "--init",
            "--recursive",
        ],
    );
    add_submodule(&dir, &inner, "unused");
    git(&dir, &["submodule", "deinit", "-q", "-f", "unused"]);

    write(&dir.join("sub"), "lib.rs", "uncommitted\n");
    write(&dir.join("sub"), "new.rs", "untracked\n");
    write(&dir.join("sub/inner"), "inner.txt", "inner 2\n");
    set_mtime_nanos(&dir.join("sub/lib.rs"), LOCAL_TIME);
    let state = |dir: &Path| {
        (
            git(dir, &["ls-files", "-s"]),
            git(dir, &["status", "--porcelain"]),
        )
    };
    let before = (state(&dir), state(&dir.join("sub")));

    let repo = open(&dir);
    let snapshot = take(&repo, &[]);
    let entries = snapshot_entries(&repo, &snapshot.objects.0, snapshot.commit.as_str());
    for entry in [
        "blob sub/lib.rs",
        "blob sub/new.rs",
        "blob sub/node/ledger-service/lib.rs",
        "blob sub/inner/inner.txt",
    ] {
        assert!(
            entries.contains(&entry.to_owned()),
            "{entry} in {entries:#?}"
        );
    }
    assert!(
        entries
            .iter()
            .all(|entry| entry.starts_with("blob ") && !entry.contains("unused")),
        "no gitlink and no entry of the folder without a checkout: {entries:#?}"
    );

    let remote = Remote::new();
    println!("step: the first sync");
    remote.sync(&repo).expect("a pack");
    let src = remote.work_dir(&repo);
    let read = |name: &str| fs::read_to_string(src.join(name)).expect("synced file");
    assert_eq!(read("sub/lib.rs"), "uncommitted\n");
    assert_eq!(read("sub/new.rs"), "untracked\n");
    assert_eq!(read("sub/node/ledger-service/lib.rs"), "ledger 1\n");
    assert_eq!(read("sub/inner/inner.txt"), "inner 2\n");
    assert_eq!(mtime_nanos(&src.join("sub/lib.rs")), LOCAL_TIME);
    assert_eq!((state(&dir), state(&dir.join("sub"))), before);

    println!("step: edits in the nested submodule and its tracked ignored file");
    write(&dir.join("sub/inner"), "inner.txt", "inner 3\n");
    write(&dir.join("sub/node/ledger-service"), "lib.rs", "ledger 2\n");
    remote.sync(&repo).expect("a changed tree sends a pack");
    assert_eq!(read("sub/inner/inner.txt"), "inner 3\n");
    assert_eq!(read("sub/node/ledger-service/lib.rs"), "ledger 2\n");
    assert_eq!(remote.sync(&repo), None, "an unchanged tree sends no pack");
}

/// One path dependency outside the worktree `/worktree`, without touching
/// the filesystem or the environment of the test host.
fn outside_dependency(dependency: &Path) -> OutsideItems {
    let worktree = Path::new("/worktree");
    let mut paths = OutsidePaths::new(worktree);
    let metadata = format!(
        "{{\"workspace_root\":\"/worktree\",\"packages\":[{{\
         \"manifest_path\":\"/worktree/Cargo.toml\",\"dependencies\":[{{\"path\":\"{}\"}}]}}]}}",
        dependency.display()
    );
    paths
        .add_metadata(metadata.as_bytes())
        .expect("valid metadata");
    paths.finish()
}

fn assert_home_capture_rejected(dependency: &Path) {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(&dir, &[("main.rs", "main\n")]);
    let repo = open(&dir);
    let outside = outside_dependency(dependency);
    let error = repo
        .snapshot(&[], TimeScope::All, Some(Path::new("/home/me")), &outside)
        .expect_err("an outside home or its ancestor must not be snapshotted");
    assert!(
        matches!(&error, SnapshotError::OutsidePathContainsHome(path) if path == dependency),
        "{error:?}"
    );
    assert!(!repo.tool_objects().exists(), "no snapshot work started");
    let error = CargoError::from(error);
    assert_eq!(error.exit_code(), 1);
    let message = error.to_string();
    assert!(
        message.contains(&dependency.display().to_string()),
        "{message}"
    );
    assert!(message.contains("whole home"), "{message}");
}

#[test]
fn outside_dependency_equal_to_home_is_rejected() {
    assert_home_capture_rejected(Path::new("/home/me"));
}

#[test]
fn outside_dependency_ancestor_of_home_is_rejected() {
    assert_home_capture_rejected(Path::new("/home"));
}

#[test]
fn outside_dependency_below_home_is_allowed() {
    let outside = outside_dependency(Path::new("/home/me/project"));
    assert_eq!(outside.binds(), [PathBuf::from("/home/me/project")]);
    reject_home_capture(Some(Path::new("/home/me")), &outside)
        .expect("a descendant does not contain the home folder");
}

/// SHA-256 path dependencies outside the repository: a folder in no
/// repository, with a target folder, and a folder in another SHA-256
/// repository, with a file that it ignores. The complete sync, including
/// a changed second pack, uses SHA-256 for every remote git folder (D-057).
#[test]
fn sha256_repositories_and_plain_outside_paths_sync_end_to_end() {
    let temp = TempDir::new().expect("temp dir");
    let root = fs::canonicalize(temp.path()).expect("canonical temp dir");
    let dir = root.join("user");
    user_repo_format(&dir, &[("main.rs", "main\n")], "sha256");

    let plain = root.join("plain");
    fs::create_dir_all(plain.join("src")).expect("plain dep");
    write(&plain, "Cargo.toml", "[package]\n");
    write(&plain.join("src"), "lib.rs", "plain 1\n");
    set_mtime_nanos(&plain.join("src/lib.rs"), LOCAL_TIME);
    cargo_tag(&plain.join("target"));
    write(&plain.join("target"), "out.rlib", "build output\n");

    let other = root.join("other");
    user_repo_format(
        &other,
        &[
            (".gitignore", "*.secret\n*ledger-*/\n"),
            ("README", "other\n"),
        ],
        "sha256",
    );
    fs::create_dir_all(other.join("crates/dep/ledger-service")).expect("dep in a repository");
    write(&other.join("crates/dep"), "Cargo.toml", "[package]\n");
    write(&other.join("crates/dep"), "token.secret", "never leaves\n");
    write(
        &other.join("crates/dep/ledger-service"),
        "lib.rs",
        "outside 1\n",
    );
    git(&other, &["add", "-f", "crates/dep/ledger-service/lib.rs"]);

    let mut paths = OutsidePaths::new(&dir);
    let json = |root: &Path, folder: &Path, deps: &[&Path]| {
        let deps: Vec<String> = deps
            .iter()
            .map(|dep| format!("{{\"path\":\"{}\"}}", dep.display()))
            .collect();
        format!(
            "{{\"workspace_root\":\"{}\",\"packages\":[{{\"manifest_path\":\"{}/Cargo.toml\",\
             \"dependencies\":[{}]}}]}}",
            root.display(),
            folder.display(),
            deps.join(",")
        )
    };
    let dep = other.join("crates/dep");
    let first = json(&dir, &dir, &[&plain, &dep]);
    paths.add_metadata(first.as_bytes()).expect("valid output");
    // The questions come in the order of the folders.
    for folder in [&dep, &plain] {
        assert_eq!(paths.next_manifest(), Some(folder.join("Cargo.toml")));
        let output = json(folder, folder, &[]);
        paths.add_metadata(output.as_bytes()).expect("valid output");
    }
    assert_eq!(paths.next_manifest(), None);
    let outside = paths.finish();

    let repo = open(&dir);
    let remote = Remote::new();
    println!("step: the first sync");
    remote.sync_with(&repo, &outside).0.expect("a pack");
    assert_eq!(repo.object_format(), ObjectFormat::Sha256);
    let repository = RepositoryKey::new(CLIENT, repo.common_git_dir()).expect("repository key");
    let bare = remote
        .home
        .path()
        .join("repos/v1")
        .join(repository.as_str())
        .join("repo.git");
    assert_eq!(
        git(&bare, &["rev-parse", "--show-object-format"]),
        "sha256\n"
    );
    let tree_config =
        fs::read_to_string(remote.work_dir(&repo).with_file_name("git").join("config"))
            .expect("worktree git config");
    assert!(tree_config.contains("repositoryformatversion = 1\n"));
    assert!(tree_config.contains("[extensions]\n\tobjectFormat = sha256\n"));
    let plain_key = SourceKey::new(&plain, &[PathBuf::new()]).expect("plain source key");
    let plain_git = repo
        .common_git_dir()
        .join(TOOL_DIR)
        .join("sources")
        .join(plain_key.as_str())
        .join("git");
    assert_eq!(
        git(&plain_git, &["rev-parse", "--show-object-format"]),
        "sha256\n"
    );

    println!("step: the outside source content");
    let synced = |path: &Path| {
        let relative = path.strip_prefix("/").expect("absolute path");
        remote
            .work_dir(&repo)
            .with_file_name("outside")
            .join(relative)
    };
    let read = |path: &Path| fs::read_to_string(synced(path)).expect("synced file");
    assert_eq!(read(&plain.join("src/lib.rs")), "plain 1\n");
    assert_eq!(mtime_nanos(&synced(&plain.join("src/lib.rs"))), LOCAL_TIME);
    assert_eq!(read(&dep.join("Cargo.toml")), "[package]\n");
    assert_eq!(
        read(&dep.join("ledger-service/lib.rs")),
        "outside 1\n",
        "an outside repository uses its own index"
    );
    assert!(!synced(&plain.join("target")).exists(), "no target folder");
    assert!(
        !synced(&dep.join("token.secret")).exists(),
        "no ignored file"
    );
    assert!(
        !synced(&other.join("README")).exists(),
        "only the dependency"
    );
    assert_eq!(
        fs::read_to_string(remote.work_dir(&repo).join("main.rs")).expect("main"),
        "main\n"
    );

    println!("step: edits in the outside folders");
    write(&plain.join("src"), "lib.rs", "plain 2\n");
    write(&dep.join("ledger-service"), "lib.rs", "outside 2\n");
    remote
        .sync_with(&repo, &outside)
        .0
        .expect("a changed tree sends a pack");
    assert_eq!(read(&plain.join("src/lib.rs")), "plain 2\n");
    assert_eq!(read(&dep.join("ledger-service/lib.rs")), "outside 2\n");

    println!("step: a sync without outside paths removes them");
    remote.sync(&repo).expect("another snapshot");
    assert!(!remote.work_dir(&repo).with_file_name("outside").exists());
}

/// The snapshot and the remote checkout take the raw bytes: no clean
/// filter, no line-ending conversion of `text` and `eol`, and no `ident`
/// applies, on either side.
#[test]
fn the_snapshot_takes_the_raw_bytes_without_git_attributes() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("user");
    user_repo(
        &dir,
        &[(
            ".gitattributes",
            "* text eol=crlf\n*.sec filter=crypt\nid.txt ident\n",
        )],
    );
    git(
        &dir,
        &["config", "filter.crypt.clean", "sed s/secret/CLEAN/"],
    );
    git(&dir, &["config", "filter.crypt.required", "true"]);
    git(&dir, &["config", "core.autocrlf", "true"]);
    let files: [(&str, &[u8]); 4] = [
        ("crlf.txt", b"a\r\nb\r\n"),
        ("lf.txt", b"lone\nfeeds\n"),
        ("key.sec", b"secret\n"),
        ("id.txt", b"$Id$\n"),
    ];
    for (name, content) in files {
        fs::write(dir.join(name), content).expect("write fixture file");
    }

    let repo = open(&dir);
    let snapshot = take(&repo, &[]);
    for (name, content) in files {
        assert_eq!(
            snapshot_bytes(&repo, &[], snapshot.commit.as_str(), name),
            content,
            "{name} in the snapshot"
        );
    }
    let remote = Remote::new();
    remote.sync(&repo).expect("a pack");
    for (name, content) in files {
        let synced = fs::read(remote.work_dir(&repo).join(name)).expect("synced file");
        assert_eq!(synced, content, "{name} in the remote work tree");
    }
}
