//! Snapshots of a local user repository, synced through the real runner into
//! a local remote home with `sh`. git runs without the configuration of the
//! host in both places.

use std::{
    collections::BTreeMap,
    fs::{self, Metadata},
    os::unix::{
        fs::{MetadataExt, symlink},
        process::CommandExt,
    },
    thread,
};

use offload_core::{
    BOOTSTRAP_COMMAND, ClientId, RemoteScript, Repair, RepositoryKey, ScriptCommand, ShellWord,
    SourceSync, WorktreeKey,
};
use tempfile::TempDir;

use super::*;
use crate::runner::{self, CallStop, RunOutcome};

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
    fs::create_dir_all(dir).expect("create user repo");
    git(dir, &["init", "-q"]);
    for (name, content) in files {
        write(dir, name, content);
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
}

fn open(dir: &Path) -> Repository {
    Repository::discover_with(dir, isolated_git).expect("discover")
}

fn host() -> Host {
    Host::parse("test-host".to_owned()).expect("valid host")
}

/// Files of a snapshot, as `git ls-tree -r` names them.
fn snapshot_files(repo: &Repository, snapshot: &CommitId) -> String {
    let mut ls_tree = repo.tool_git();
    ls_tree.args(["ls-tree", "-r", "--name-only", snapshot.as_str()]);
    String::from_utf8(run(Step::Pack, ls_tree, None).expect("ls-tree")).expect("UTF-8 names")
}

fn snapshot_file(repo: &Repository, snapshot: &CommitId, name: &str) -> String {
    let mut show = repo.tool_git();
    show.args(["cat-file", "blob", &format!("{snapshot}:{name}")]);
    String::from_utf8(run(Step::Pack, show, None).expect("cat-file")).expect("UTF-8 content")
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
    let snapshot = repo.snapshot(&[]).expect("snapshot");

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
        repo.snapshot(&[]).expect("second snapshot"),
        snapshot,
        "an unchanged tree gives the same snapshot"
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
    let snapshot = repo.snapshot(&[]).expect("snapshot");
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

    /// One call: the sync of `plan`, then `true` as the command.
    fn call(&self, repo: &Repository, plan: &SyncPlan) -> (RunOutcome, Option<Vec<u8>>) {
        let repository =
            RepositoryKey::new(CLIENT, repo.common_git_dir()).expect("absolute git dir");
        let worktree = WorktreeKey::new(CLIENT, repo.worktree()).expect("absolute worktree");
        let sync = SourceSync::new(self.root(), &repository, &worktree).expect("no NUL byte");
        let command = ScriptCommand::new(ShellWord::quote("true").expect("no NUL byte"));
        let builder = RemoteScript::builder(sync.workspace(), sync.work_dir(), command);
        let script = sync.apply_to(builder, plan).build();
        let pack = repo.pack(plan).expect("pack");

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
        let outcome =
            runner::run(transport, &script, pack.as_deref(), &mut output, &stop).expect("run");
        assert!(output.is_empty(), "`true` prints nothing");
        (outcome, pack)
    }

    /// A sync as the client does it: assume the confirmed snapshots; on
    /// `stale tree` forget them and send a full pack once; record the
    /// snapshot after `ready`. Returns the bytes of the pack that applied.
    fn sync(&self, repo: &Repository) -> Option<usize> {
        let confirmed = repo.confirmed(&host());
        let snapshot = repo.snapshot(&[]).expect("snapshot");
        let plan = SyncPlan::new(snapshot.clone(), confirmed.load().expect("load"));
        let (outcome, pack) = match self.call(repo, &plan) {
            (RunOutcome::Repair(Repair::StaleTree), _) => {
                confirmed.forget_all().expect("forget");
                self.call(repo, &SyncPlan::new(snapshot.clone(), []))
            }
            other => other,
        };
        assert_finished(outcome);
        let worktree = WorktreeKey::new(CLIENT, repo.worktree()).expect("absolute worktree");
        confirmed.confirm(&worktree, &snapshot).expect("confirm");
        pack.map(|pack| pack.len())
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
    let snapshot = repo.snapshot(&[]).expect("snapshot");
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
    let snapshot = linked.snapshot(&[]).expect("snapshot");
    let plan = SyncPlan::new(snapshot.clone(), confirmed);
    let full_of_linked = linked
        .pack(&SyncPlan::new(snapshot, []))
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
    let snapshot = repo.snapshot(&[]).expect("snapshot");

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
    let snapshot = repo.snapshot(&[]).expect("snapshot");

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
        snapshot_files(&repo, &repo.snapshot(&[]).expect("snapshot")),
        "Cargo.toml\nout/debug/app\nsub/target\n",
        "unknown and untagged, both look like sources"
    );

    println!("step: a report named `out`, and mbx names `sub/target`");
    let known = [PathBuf::from("out"), PathBuf::from("sub/target")];
    let snapshot = repo.snapshot(&known).expect("snapshot");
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
    let snapshot = repo.snapshot(&[]).expect("snapshot");

    assert_eq!(
        snapshot_files(&repo, &snapshot),
        "Cargo.toml\ncrates/new/Cargo.toml\ncrates/new/src/lib.rs\n"
    );
}
