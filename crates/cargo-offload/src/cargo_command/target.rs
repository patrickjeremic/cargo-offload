//! The target sync on the client (`docs/target-sync.md`): the copy of the
//! remote target folder that Cargo names (D-040) into the local worktree
//! after a Cargo call, under the build locks of local Cargo, with the
//! timestamp rule of D-039, after the local copy of the content that
//! sibling worktrees hold (D-019).

use std::{
    collections::{BTreeMap, HashMap},
    error::Error,
    ffi::OsString,
    fmt::{self, Display, Formatter},
    fs::{self, DirEntry, File, OpenOptions},
    io::{self, BufRead, BufReader, ErrorKind, Write},
    path::{Component, Path, PathBuf},
    process::{ChildStdout, Command, ExitStatus, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use offload_core::{
    BuildScriptEnv, CallTime, CargoBuildEnv, CargoTarget, CopySet, EnvDifference,
    FingerprintJsonError, HASHED_OUTPUT_FOLDERS, ManifestScope, ProfileDir, RemoteRsync,
    RepositoryKey, TargetReport, TargetReportError, TargetUnit, WorktreeKey, WrittenUnit,
    dashboard::{RsyncProgress, RsyncRecord},
    output_name_hashes,
};
use rustix::{
    fs::{FlockOperation, flock},
    io::Errno,
};

use super::local_copy::{
    CopyFile, TargetIndexes, copy_from_siblings, record_files, reflink_or_copy,
};
use crate::{
    local_state::{read_versioned_state_file, write_versioned_state_file},
    sync::snapshot::{CACHE_TAG, CACHE_TAG_SIGNATURE, is_tagged},
};

/// The oldest rsync that takes `--modify-window=-1`, which the receiving
/// side of the target sync needs (D-058).
const RSYNC_MODIFY_WINDOW: (u32, u32, u32) = (3, 1, 3);

/// The lock files of a profile folder, in the order in which Cargo 1.100
/// takes them, with the mode Cargo takes each in. Observed with `strace`
/// on `cargo build`: `.cargo-build-lock` exclusive, `.cargo-lock` shared,
/// `.cargo-artifact-lock` exclusive. Cargo before the build-dir layout
/// takes only `.cargo-lock`, exclusive, which the shared lock excludes as
/// well. The same order makes a local Cargo that waits for the copy never
/// hold a lock that the copy waits for.
const CARGO_LOCKS: [(&str, LockMode); 3] = [
    (".cargo-build-lock", LockMode::Exclusive),
    (".cargo-lock", LockMode::Shared),
    (".cargo-artifact-lock", LockMode::Exclusive),
];

/// Folder of the sync records in the local state folder: one file for each
/// worktree, with the local time of the last call whose sync finished. The
/// next call removes the remote call markers up to it (D-039).
const RECORD_DIR: &str = "target-sync";
const RECORD_HEADER: &str = "cargo-offload target sync 1";

/// Folder of the folder records in the local state folder: one file for
/// each worktree, with the target folder that the last target report named
/// in the worktree, relative to it. The snapshot leaves it out (D-040).
const FOLDER_RECORD_DIR: &str = "target-folder";
const FOLDER_RECORD_HEADER: &str = "cargo-offload target folder 1";

#[derive(Clone, Copy, Debug)]
pub(super) enum LockMode {
    Shared,
    Exclusive,
}

impl LockMode {
    const fn operations(self) -> (FlockOperation, FlockOperation) {
        match self {
            Self::Shared => (
                FlockOperation::NonBlockingLockShared,
                FlockOperation::LockShared,
            ),
            Self::Exclusive => (
                FlockOperation::NonBlockingLockExclusive,
                FlockOperation::LockExclusive,
            ),
        }
    }
}

/// How the client creates a missing local target folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetCreation {
    /// mbx runs the Cargo of this call: it sets `MBX_TARGET_DIR` for the
    /// subcommands that its Cargo starts, to `target` of the workspace of
    /// the call. For the folder `target` of a Cargo workspace, the client
    /// creates it empty and lets `mbx adopt` move it under mbx management.
    Mbx {
        /// The value of `MBX_TARGET_DIR`.
        target_dir: PathBuf,
        /// The program of local mbx: `mbx` from `PATH`.
        mbx: OsString,
    },
    /// A plain folder.
    Plain,
}

impl TargetCreation {
    /// The creation that the environment of this process asks for, from
    /// the value of `MBX_TARGET_DIR`.
    pub fn from_mbx_target_dir(value: Option<OsString>) -> Self {
        match value {
            Some(target_dir) => Self::Mbx {
                target_dir: PathBuf::from(target_dir),
                mbx: OsString::from("mbx"),
            },
            None => Self::Plain,
        }
    }
}

/// Where the target of a call ended up after its report.
#[derive(Debug, PartialEq, Eq)]
pub enum TargetSync {
    /// The target folder in the worktree holds the remote state now.
    Copied,
    /// Cargo's target folder lies outside the worktree, at this path, so
    /// nothing synced (D-040).
    Outside(PathBuf),
}

/// What a target sync tells its caller while it runs.
#[derive(Debug, PartialEq, Eq)]
pub enum SyncEvent<'a> {
    /// Another process holds this lock of local Cargo; the sync waits for
    /// it.
    LockWait(&'a Path),
    /// Another sync holds the lock of the target indexes, at this path;
    /// the sync waits for it. The holder updates one index and lets go.
    IndexWait(&'a Path),
    /// The local copy from sibling worktrees starts; it copies at most
    /// `bytes` (D-019).
    LocalCopy { bytes: u64 },
    /// The local copy copied a file of this many bytes.
    Copied(u64),
    /// The local copy ended after `bytes` from sibling worktrees.
    LocalCopyDone { bytes: u64 },
    /// rsync has copied this many bytes so far.
    Transferred(u64),
}

/// The local side of the target sync of one worktree.
#[derive(Clone, Debug)]
pub struct LocalTarget {
    worktree: PathBuf,
    /// The sync record of the worktree.
    record: PathBuf,
    /// The folder record of the worktree.
    folder_record: PathBuf,
    creation: TargetCreation,
    /// The indexes of the worktrees of the repository (D-019).
    indexes: TargetIndexes,
    /// The copy of a file from a sibling worktree.
    copy_file: CopyFile,
}

impl LocalTarget {
    /// The target of `worktree`, a worktree of the repository
    /// `repository`, with its records in `state_dir`.
    pub fn new(
        worktree: &Path,
        key: &WorktreeKey,
        repository: &RepositoryKey,
        state_dir: &Path,
        creation: TargetCreation,
    ) -> Self {
        Self {
            worktree: worktree.to_path_buf(),
            record: state_dir.join(RECORD_DIR).join(key.as_str()),
            folder_record: state_dir.join(FOLDER_RECORD_DIR).join(key.as_str()),
            creation,
            indexes: TargetIndexes::new(state_dir, repository, key, worktree),
            copy_file: reflink_or_copy,
        }
    }

    /// Which files the manifest of the next report lists (D-019).
    pub fn manifest_scope(&self) -> ManifestScope {
        self.indexes.manifest_scope()
    }

    /// The local time of the last call whose sync finished, if any. A
    /// record that holds no call time counts as none: the next call then
    /// removes no marker.
    pub fn synced_through(&self) -> Result<Option<CallTime>, TargetSyncError> {
        let text = read_versioned_state_file(&self.record, RECORD_HEADER).map_err(
            TargetSyncError::record("read the sync record", &self.record),
        )?;
        Ok(text.as_deref().and_then(CallTime::parse))
    }

    /// The folders in the worktree, relative to it, that the client knows
    /// as target folders, so the snapshot leaves them out: the folder that
    /// the last target report named (D-040), and the target folder that
    /// mbx names for the workspace of this call, which can still be an
    /// empty link without a tag. A record that holds no relative path of
    /// plain names counts as none.
    pub fn known_folders(&self) -> Result<Vec<PathBuf>, TargetSyncError> {
        let text = read_versioned_state_file(&self.folder_record, FOLDER_RECORD_HEADER).map_err(
            TargetSyncError::record("read the folder record", &self.folder_record),
        )?;
        let mbx = match &self.creation {
            TargetCreation::Mbx { target_dir, .. } => target_dir
                .strip_prefix(&self.worktree)
                .ok()
                .map(Path::to_path_buf),
            TargetCreation::Plain => None,
        };
        let plain_names = |folder: &PathBuf| {
            folder.components().next().is_some()
                && folder
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
        };
        Ok(text
            .map(PathBuf::from)
            .into_iter()
            .chain(mbx)
            .filter(plain_names)
            .collect())
    }

    /// Records that the sync of the call at `call` finished.
    fn record_synced(&self, call: CallTime) -> Result<(), TargetSyncError> {
        write_versioned_state_file(&self.record, RECORD_HEADER, &call.to_string()).map_err(
            TargetSyncError::record("write the sync record", &self.record),
        )
    }

    /// Records `folder`, relative to the worktree, as the target folder of
    /// the last report.
    fn record_folder(&self, folder: &str) -> Result<(), TargetSyncError> {
        if read_versioned_state_file(&self.folder_record, FOLDER_RECORD_HEADER)
            .ok()
            .flatten()
            .is_some_and(|recorded| recorded == folder)
        {
            return Ok(());
        }
        write_versioned_state_file(&self.folder_record, FOLDER_RECORD_HEADER, folder).map_err(
            TargetSyncError::record("write the folder record", &self.folder_record),
        )
    }

    /// Creates the target folder `dir` when it is missing: with mbx, as
    /// the folder `target` of a Cargo workspace, through `mbx adopt`; else
    /// as a plain folder. With mbx, a folder right below a missing `target`
    /// of a Cargo workspace, such as the check lane `target/check`, gets
    /// that `target` through `mbx adopt` first, so local mbx keeps placing
    /// it. Then it writes a `CACHEDIR.TAG` into it when it has none, as
    /// Cargo does into a folder that it creates: mbx creates its folders
    /// without one, and the snapshot finds a target folder by its tag.
    fn ensure(&self, dir: &Path) -> Result<(), TargetSyncError> {
        let io_error = |action| {
            let path = dir.to_path_buf();
            move |source| TargetSyncError::Io {
                action,
                path,
                source,
            }
        };
        match fs::metadata(dir) {
            Ok(metadata) if metadata.is_dir() => return tag(dir),
            Ok(_) => {
                return Err(io_error("use the target folder")(io::Error::new(
                    ErrorKind::NotADirectory,
                    "not a folder",
                )));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("read the target folder")(error)),
        }
        let shown = dir.strip_prefix(&self.worktree).unwrap_or(dir).display();
        match (&self.creation, workspace_of_target(dir)) {
            (TargetCreation::Mbx { mbx, .. }, Some(workspace)) => {
                fs::create_dir(dir).map_err(io_error("create the target folder"))?;
                let status = Command::new(mbx)
                    .arg("adopt")
                    .arg(workspace)
                    .current_dir(workspace)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .status()
                    .map_err(TargetSyncError::MbxSpawn)?;
                if !status.success() {
                    return Err(TargetSyncError::MbxAdopt(status));
                }
                eprintln!("cargo-offload: created {shown}/ under mbx management (`mbx adopt`)");
            }
            (TargetCreation::Mbx { .. }, None) => {
                if let Some(target) = dir.parent().filter(|parent| {
                    workspace_of_target(parent).is_some()
                        && fs::symlink_metadata(parent)
                            .is_err_and(|error| error.kind() == ErrorKind::NotFound)
                }) {
                    self.ensure(target)?;
                }
                fs::create_dir_all(dir).map_err(io_error("create the target folder"))?;
                eprintln!("cargo-offload: created {shown}/ as a plain folder");
            }
            (TargetCreation::Plain, _) => {
                fs::create_dir_all(dir).map_err(io_error("create the target folder"))?;
                eprintln!("cargo-offload: created {shown}/ as a plain folder");
            }
        }
        tag(dir)
    }
}

/// The Cargo workspace whose folder `target` is `dir`: mbx adopts the
/// folder `target` of a Cargo checkout.
fn workspace_of_target(dir: &Path) -> Option<&Path> {
    dir.parent()
        .filter(|parent| dir.ends_with("target") && parent.join("Cargo.toml").is_file())
}

/// Writes a `CACHEDIR.TAG` with the signature into the target folder `dir`
/// when it holds none.
fn tag(dir: &Path) -> Result<(), TargetSyncError> {
    if is_tagged(dir) {
        return Ok(());
    }
    let mut text = CACHE_TAG_SIGNATURE.to_vec();
    text.extend_from_slice(
        b"\n# This file is a cache directory tag created by cargo-offload for a Cargo \
          target folder.\n# For information about cache directory tags see \
          https://bford.info/cachedir/\n",
    );
    let path = dir.join(CACHE_TAG);
    fs::write(&path, text).map_err(|source| TargetSyncError::Io {
        action: "write the cache tag",
        path,
        source,
    })
}

/// A transfer of the remote target: rsync with its transport, and the
/// source argument of the remote target folder.
pub struct TargetTransfer {
    pub rsync: Command,
    pub source: OsString,
}

/// Parses the complete report of a call, whether its target syncs or only
/// its units are tracked for a later sync (D-060).
pub(super) fn parse_target_report(report: Option<&[u8]>) -> Result<TargetReport, TargetSyncError> {
    let report = report.ok_or(TargetSyncError::NoReport)?;
    TargetReport::parse(report).map_err(TargetSyncError::Report)
}

/// Validates the target metadata without doing any local target work.
pub(super) fn validate_target_metadata(report: &TargetReport) -> Result<(), TargetSyncError> {
    match report.target() {
        CargoTarget::Unknown(error) => Err(TargetSyncError::Metadata(error.clone())),
        CargoTarget::Repeated => Err(TargetSyncError::RepeatedMetadata),
        CargoTarget::Worktree(_) | CargoTarget::Outside(_) => Ok(()),
    }
}

/// Copies the remote target folder into the local target folder, as
/// `report` describes them, and sets every file of each unit that remote
/// Cargo wrote since the last finished sync to the local time of its call
/// (D-039). `call` is the local time of this call; the record keeps it
/// when the sync finished. `transfer` gives the transfer of the target
/// folder, relative to the work tree.
///
/// - The target folder is the one that `cargo metadata` named (D-040). A
///   folder outside the worktree does not sync; the call then counts as
///   synced, because it built nothing in the worktree. A failed `cargo
///   metadata` fails the sync.
/// - The client holds the Cargo locks of each local profile folder of the
///   copy, so local Cargo and the copy never overlap. `on_event` hears of
///   each lock that another process holds, before the wait.
/// - A unit that no reported call wrote and that exists locally stays as
///   it is, with its files and times.
/// - A unit that no reported call wrote and that does not exist locally
///   arrives with the remote times.
/// - `doc/` syncs only when a reported call wrote a doc unit; otherwise the
///   local `doc/` stays as it is.
/// - Before rsync, the files of the manifest whose content a sibling
///   worktree holds are copied from there (D-019); after the time step,
///   the index of the worktree records the files of the manifest.
/// - `on_event` hears the progress of the local copy and the bytes that
///   rsync has copied so far.
pub fn sync_target(
    report: &TargetReport,
    local: &LocalTarget,
    call: CallTime,
    transfer: impl FnOnce(&str) -> TargetTransfer,
    mut on_event: impl FnMut(SyncEvent<'_>),
) -> Result<TargetSync, TargetSyncError> {
    validate_target_metadata(report)?;
    let folder = match report.target() {
        CargoTarget::Worktree(folder) => folder,
        CargoTarget::Outside(path) => {
            local.record_synced(call)?;
            return Ok(TargetSync::Outside(local.worktree.join(path)));
        }
        CargoTarget::Unknown(_) | CargoTarget::Repeated => {
            debug_assert!(false, "target metadata was validated above");
            unreachable!("target metadata was validated above");
        }
    };
    let profiles = report.profiles();
    if report.rsync() == RemoteRsync::Missing || profiles.is_empty() {
        local.record_folder(folder)?;
        if report.rsync() == RemoteRsync::Missing {
            return Err(TargetSyncError::RemoteRsyncMissing);
        }
        local.record_synced(call)?;
        return Ok(TargetSync::Copied);
    }

    // Outside, profile-free, and remote-rsync-error returns run no local
    // target sync, so D-058 probes rsync only on this copying path. Probe
    // once, before recording the folder or doing any other local work.
    let transfer = transfer(folder);
    check_rsync_version(&transfer.rsync)?;
    local.record_folder(folder)?;

    let dir = local.worktree.join(folder);
    local.ensure(&dir)?;
    let locks = ProfileLocks::acquire(&dir, profiles, |lock| {
        on_event(SyncEvent::LockWait(lock));
    })?;
    let kept = kept_units(&dir, profiles, report.written())?;
    let copy_set = CopySet::new(profiles, &kept, report.docs());

    copy_from_siblings(
        &local.indexes,
        &dir,
        folder,
        &copy_set,
        report.manifest(),
        local.copy_file,
        &mut on_event,
    )?;
    copy(transfer, &dir, &copy_set.rules(), |done| {
        on_event(SyncEvent::Transferred(done));
    })?;

    set_unit_times(&dir, report.written())?;
    record_files(
        &local.indexes,
        &dir,
        folder,
        &copy_set,
        report.manifest(),
        &mut on_event,
    )?;
    local.record_synced(call)?;
    drop(locks);
    Ok(TargetSync::Copied)
}

/// Checks the local rsync once for this target sync (D-058), using the
/// program, arguments, environment, and folder of the transfer command.
fn check_rsync_version(rsync: &Command) -> Result<(), TargetSyncError> {
    // A Command cannot be cloned or have an argument removed. Build the
    // probe from the transfer command so `--version` does not remain on
    // the later transfer, and fake rsync commands keep their injected PATH.
    let mut probe = Command::new(rsync.get_program());
    probe.args(rsync.get_args());
    for (name, value) in rsync.get_envs() {
        match value {
            Some(value) => {
                probe.env(name, value);
            }
            None => {
                probe.env_remove(name);
            }
        }
    }
    if let Some(dir) = rsync.get_current_dir() {
        probe.current_dir(dir);
    }
    let output = probe
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .map_err(TargetSyncError::RsyncVersionProbe)?;
    if !output.status.success() {
        return Err(TargetSyncError::RsyncVersionFailed(output.status));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().next().unwrap_or_default();
    let Some(found) = rsync_version(line) else {
        return Err(TargetSyncError::RsyncVersionUnparseable(line.to_owned()));
    };
    if found < RSYNC_MODIFY_WINDOW {
        return Err(TargetSyncError::RsyncTooOld { found });
    }
    Ok(())
}

/// The version of the first line of `rsync --version`, for example
/// `rsync  version 3.2.7  protocol version 31`.
fn rsync_version(line: &str) -> Option<(u32, u32, u32)> {
    let mut words = line.split_whitespace();
    words.find(|word| *word == "version")?;
    let mut parts = words.next()?.split('.').map(|part| {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    Some((
        parts.next()??,
        parts.next().flatten()?,
        parts.next().flatten().unwrap_or(0),
    ))
}

/// The local units of `profiles` that no reported call wrote.
fn kept_units(
    target: &Path,
    profiles: &[ProfileDir],
    written: &[WrittenUnit],
) -> Result<Vec<TargetUnit>, TargetSyncError> {
    let mut kept = Vec::new();
    for profile in profiles {
        let build = format!("{profile}/build");
        for package in child_dir_names(&target.join(&build))? {
            let folder = format!("{build}/{package}");
            for hash in child_dir_names(&target.join(&folder))? {
                kept.extend(TargetUnit::parse(&format!("{folder}/{hash}")));
            }
        }
        let fingerprints = format!("{profile}/.fingerprint");
        for unit in child_dir_names(&target.join(&fingerprints))? {
            kept.extend(TargetUnit::parse(&format!("{fingerprints}/{unit}")));
        }
    }
    kept.retain(|unit| !written.iter().any(|written| written.unit() == unit));
    Ok(kept)
}

/// The entries in `dir`; none when it does not exist.
fn child_entries(dir: &Path) -> Result<Vec<DirEntry>, TargetSyncError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(TargetSyncError::Io {
                action: "read the local target",
                path: dir.to_path_buf(),
                source,
            });
        }
    };
    entries
        .map(|entry| {
            entry.map_err(|source| TargetSyncError::Io {
                action: "read the local target",
                path: dir.to_path_buf(),
                source,
            })
        })
        .collect()
}

/// The UTF-8 names in `dir`. A name that is not UTF-8 is no unit name of
/// Cargo.
fn child_names(dir: &Path) -> Result<Vec<String>, TargetSyncError> {
    Ok(child_entries(dir)?
        .into_iter()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect())
}

/// The UTF-8 names of actual directories in `dir`. Other entries and
/// symbolic links are not units, and symbolic links are not followed.
fn child_dir_names(dir: &Path) -> Result<Vec<String>, TargetSyncError> {
    let mut names = Vec::new();
    for entry in child_entries(dir)? {
        let file_type = entry.file_type().map_err(|source| TargetSyncError::Io {
            action: "read the local target",
            path: dir.to_path_buf(),
            source,
        })?;
        if file_type.is_dir()
            && let Ok(name) = entry.file_name().into_string()
        {
            names.push(name);
        }
    }
    Ok(names)
}

/// Runs the transfer: `rsync -a -H -z --modify-window=-1` with the filter
/// `rules` on standard input, from the remote target into `target`.
///
/// rsync skips a file whose size and time match the local one, and by
/// default it compares whole seconds only. The remote units carry the T of
/// their call (D-043), so a unit that two calls within one second wrote
/// would look unchanged, and a rebuilt output of the same size would keep
/// its old local content under the new time. `--modify-window=-1` compares
/// the nanoseconds too (rsync 3.1.3 or later on the receiving side).
///
/// `--info=progress2` (rsync 3.1.0 or later on this machine) reports the
/// bytes copied so far on standard output; they go to `on_progress`, a
/// progress drawing that cannot be read goes nowhere, and any other text
/// of standard output reaches the local standard output.
fn copy(
    transfer: TargetTransfer,
    target: &Path,
    rules: &str,
    mut on_progress: impl FnMut(u64),
) -> Result<(), TargetSyncError> {
    let TargetTransfer { mut rsync, source } = transfer;
    let mut destination = target.as_os_str().to_owned();
    destination.push("/");
    let mut child = rsync
        .args([
            "-a",
            "-H",
            "-z",
            "--modify-window=-1",
            "--info=progress2",
            "--filter=. -",
        ])
        .arg(source)
        .arg(destination)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(TargetSyncError::RsyncSpawn)?;
    // rsync reads all rules before it writes any progress, so the rules
    // and the progress need no second thread.
    let written = child
        .stdin
        .take()
        .expect("stdin is piped above")
        .write_all(rules.as_bytes());
    let read = read_progress(
        child.stdout.take().expect("stdout is piped above"),
        &mut on_progress,
    );
    let status = child.wait().map_err(TargetSyncError::RsyncSpawn)?;
    if !status.success() {
        return Err(TargetSyncError::Rsync(status));
    }
    // rsync reads all rules before it starts, so a write error with a
    // successful rsync cannot happen; report it anyway.
    written.and(read).map_err(TargetSyncError::RsyncSpawn)
}

/// Reads the standard output of rsync until its end: each progress record
/// goes to `on_progress`, each other record to the local standard output.
/// [`RsyncProgress`] drops the progress drawings that it cannot read.
fn read_progress(stdout: ChildStdout, on_progress: &mut impl FnMut(u64)) -> io::Result<()> {
    let mut stdout = BufReader::new(stdout);
    let mut records = RsyncProgress::default();
    let mut local = io::stdout().lock();
    let mut on_record = |record: RsyncRecord<'_>| match record {
        RsyncRecord::Progress(bytes) => on_progress(bytes),
        RsyncRecord::Other(text) => {
            let _ = local.write_all(text).and_then(|()| local.write_all(b"\n"));
        }
    };
    loop {
        let chunk = stdout.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        records.push(chunk, &mut on_record);
        let len = chunk.len();
        stdout.consume(len);
    }
    records.finish(&mut on_record);
    local.flush()
}

/// Sets the modification time of every file of each `written` unit in the
/// target `dir` to the local time of its call (D-039): Cargo compares the
/// sources with the dep-info file, and the files that a build script
/// generated in `OUT_DIR` and `run/stdout` with the dep-info file as well,
/// so all files of a unit move together. In the older layout, the outputs
/// of a unit lie in the [`HASHED_OUTPUT_FOLDERS`]; each of them is read
/// once for each profile folder.
fn set_unit_times(dir: &Path, written: &[WrittenUnit]) -> Result<(), TargetSyncError> {
    let mut hashed: BTreeMap<&ProfileDir, HashMap<&str, SystemTime>> = BTreeMap::new();
    for unit in written {
        let time = UNIX_EPOCH + Duration::from_nanos(unit.call().as_nanos());
        set_tree_times(&dir.join(unit.unit().folder()), time)?;
        if let Some(hash) = unit.unit().output_hash() {
            hashed
                .entry(unit.unit().profile())
                .or_default()
                .insert(hash, time);
        }
    }
    for (profile, hashes) in hashed {
        for folder in HASHED_OUTPUT_FOLDERS {
            let outputs = dir.join(profile.as_str()).join(folder);
            let names = child_names(&outputs)?;
            let owned = names.iter().filter_map(|name| {
                let time = output_name_hashes(name).find_map(|hash| hashes.get(hash))?;
                Some((name, *time))
            });
            for (name, time) in owned {
                set_tree_times(&outputs.join(name), time)?;
            }
        }
    }
    Ok(())
}

/// Sets the modification time of the file `root`, or of every file below
/// the folder `root`, to `time`. It follows no symbolic link, so it never
/// changes a file outside the target.
fn set_tree_times(root: &Path, time: SystemTime) -> Result<(), TargetSyncError> {
    let io_error = |path: &Path| {
        let path = path.to_path_buf();
        move |source| TargetSyncError::Io {
            action: "set the time of a unit file",
            path,
            source,
        }
    };
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let file_type = fs::symlink_metadata(&path)
            .map_err(io_error(&path))?
            .file_type();
        if file_type.is_dir() {
            for entry in fs::read_dir(&path).map_err(io_error(&path))? {
                pending.push(entry.map_err(io_error(&path))?.path());
            }
        } else if file_type.is_file() {
            File::open(&path)
                .and_then(|file| file.set_modified(time))
                .map_err(io_error(&path))?;
        }
    }
    Ok(())
}

/// The Cargo locks of the local profile folders of one copy. Dropping it
/// closes the files, which releases the locks.
#[must_use = "the locks hold only while this value lives"]
pub struct ProfileLocks {
    _files: Vec<File>,
}

impl ProfileLocks {
    /// Takes the locks of each profile folder in `target`, in the order of
    /// `profiles` sorted, and in Cargo's order within a folder. It creates
    /// a missing folder and lock file, as Cargo does.
    pub fn acquire(
        target: &Path,
        profiles: &[ProfileDir],
        mut on_wait: impl FnMut(&Path),
    ) -> Result<Self, TargetSyncError> {
        let mut sorted: Vec<&ProfileDir> = profiles.iter().collect();
        sorted.sort();
        let mut files = Vec::with_capacity(sorted.len() * CARGO_LOCKS.len());
        for profile in sorted {
            let dir = target.join(profile.as_str());
            fs::create_dir_all(&dir).map_err(|source| TargetSyncError::Io {
                action: "create a profile folder",
                path: dir.clone(),
                source,
            })?;
            for (name, mode) in CARGO_LOCKS {
                files.push(lock(&dir.join(name), mode, &mut on_wait)?);
            }
        }
        Ok(Self { _files: files })
    }
}

/// Opens or creates the lock file `path` and locks it in `mode`. When
/// another process holds it, `on_wait` hears of it before the wait.
pub(super) fn lock(
    path: &Path,
    mode: LockMode,
    on_wait: &mut impl FnMut(&Path),
) -> Result<File, TargetSyncError> {
    let lock_error = |source| TargetSyncError::Lock {
        path: path.to_path_buf(),
        source,
    };
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(lock_error)?;
    let (try_lock, wait_lock) = mode.operations();
    match flock(&file, try_lock) {
        Ok(()) => return Ok(file),
        Err(Errno::WOULDBLOCK) => {}
        Err(error) => return Err(lock_error(error.into())),
    }
    on_wait(path);
    flock(&file, wait_lock).map_err(|error| lock_error(error.into()))?;
    Ok(file)
}

/// A target sync that failed. The command then exits with
/// [`TargetSyncError::EXIT_CODE`].
#[derive(Debug)]
pub enum TargetSyncError {
    /// The call ended without a complete target report.
    Report(TargetReportError),
    /// The call ended without a target report.
    NoReport,
    /// `cargo metadata` on the remote host named no target folder; its
    /// output, which holds the error.
    Metadata(String),
    /// Both Cargo and `cargo metadata` failed with the same error, which
    /// the output of Cargo already showed.
    RepeatedMetadata,
    /// The remote host has no rsync.
    RemoteRsyncMissing,
    /// A file system step failed.
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    /// A lock file cannot be opened or locked.
    Lock { path: PathBuf, source: io::Error },
    /// `mbx` did not start.
    MbxSpawn(io::Error),
    /// `mbx adopt` failed.
    MbxAdopt(ExitStatus),
    /// The local `rsync --version` probe did not start or could not be read.
    RsyncVersionProbe(io::Error),
    /// The local `rsync --version` probe failed; it printed the reason on
    /// standard error.
    RsyncVersionFailed(ExitStatus),
    /// The local `rsync --version` output has no recognizable version.
    RsyncVersionUnparseable(String),
    /// The local rsync cannot compare file times with nanoseconds.
    RsyncTooOld { found: (u32, u32, u32) },
    /// rsync did not start, or the client could not talk to it.
    RsyncSpawn(io::Error),
    /// rsync failed; it printed the reason on standard error.
    Rsync(ExitStatus),
}

impl TargetSyncError {
    /// The exit code of `cargo offload` after a failed target sync. It
    /// differs from Cargo's 101 and from `ssh`'s 255, and from the codes of
    /// cargo-nextest; 74 is `EX_IOERR` of `sysexits.h`.
    pub const EXIT_CODE: u8 = 74;

    fn record(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> Self {
        let path = path.to_path_buf();
        move |source| Self::Io {
            action,
            path,
            source,
        }
    }
}

impl Display for TargetSyncError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("the target did not sync: ")?;
        match self {
            Self::Report(error) => error.fmt(f),
            Self::NoReport => f.write_str("the remote call ended without a target report"),
            Self::Metadata(output) => write!(
                f,
                "`cargo metadata` on the remote host named no target folder:\n{}",
                output.trim_end()
            ),
            Self::RepeatedMetadata => f.write_str(
                "`cargo metadata` failed on the remote host with the same error as Cargo",
            ),
            Self::RemoteRsyncMissing => {
                f.write_str("the remote host has no rsync; install rsync on the remote host")
            }
            Self::Io { action, path, .. } => write!(f, "cannot {action} at {}", path.display()),
            Self::Lock { path, .. } => write!(f, "cannot lock {}", path.display()),
            Self::MbxSpawn(_) => f.write_str("cannot run `mbx adopt`"),
            Self::MbxAdopt(status) => write!(f, "`mbx adopt` failed ({status})"),
            Self::RsyncVersionProbe(error) if error.kind() == ErrorKind::NotFound => {
                f.write_str("rsync is not installed on this machine; install rsync 3.1.3 or later")
            }
            Self::RsyncVersionProbe(_) => {
                f.write_str("cannot run `rsync --version` to check the local rsync version")
            }
            Self::RsyncVersionFailed(status) => write!(
                f,
                "`rsync --version` failed ({status}); install a working rsync 3.1.3 or later on \
                 this machine"
            ),
            Self::RsyncVersionUnparseable(output) => write!(
                f,
                "cannot parse the local rsync version from `rsync --version` output \
                 {output:?}; install rsync 3.1.3 or later on this machine"
            ),
            Self::RsyncTooOld { found } => write!(
                f,
                "found local rsync {}.{}.{}; the target sync needs rsync {}.{}.{} or later on \
                 this machine for --modify-window=-1",
                found.0,
                found.1,
                found.2,
                RSYNC_MODIFY_WINDOW.0,
                RSYNC_MODIFY_WINDOW.1,
                RSYNC_MODIFY_WINDOW.2
            ),
            Self::RsyncSpawn(error) if error.kind() == ErrorKind::NotFound => {
                f.write_str("rsync is not installed on this machine")
            }
            Self::RsyncSpawn(_) => f.write_str("cannot run rsync"),
            Self::Rsync(status) => write!(f, "rsync failed ({status})"),
        }
    }
}

impl Error for TargetSyncError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Report(error) => Some(error),
            Self::Io { source, .. } | Self::Lock { source, .. } => Some(source),
            Self::MbxSpawn(error) | Self::RsyncSpawn(error) => Some(error),
            Self::RsyncVersionProbe(error) => Some(error),
            Self::NoReport
            | Self::Metadata(_)
            | Self::RepeatedMetadata
            | Self::RemoteRsyncMissing
            | Self::MbxAdopt(_)
            | Self::RsyncVersionFailed(_)
            | Self::RsyncVersionUnparseable(_)
            | Self::RsyncTooOld { .. }
            | Self::Rsync(_) => None,
        }
    }
}

/// The variables that the build scripts of the units that `report` names
/// as written track, whose value that the remote Cargo recorded differs
/// from the value that `local_env` gives (D-046). It reads the JSON
/// fingerprints of the build-script runs among these units in the target
/// folder of the worktree of `local`, after their sync. A target folder
/// outside the worktree has nothing to compare. The variables of D-059 are
/// excluded: the client forwards them, so D-046 does not warn about them.
pub fn tracked_env_differences(
    report: &TargetReport,
    local: &LocalTarget,
    local_env: impl Fn(&str) -> Option<String>,
) -> Result<Vec<EnvDifference>, TrackedEnvError> {
    let CargoTarget::Worktree(folder) = report.target() else {
        return Ok(Vec::new());
    };
    let target = local.worktree.join(folder);
    let mut env = BuildScriptEnv::default();
    for written in report.written() {
        let fingerprints = target.join(written.unit().fingerprint_dir());
        let read_error = |path: &Path| {
            let path = path.to_path_buf();
            move |source| TrackedEnvError::Read { path, source }
        };
        for entry in fs::read_dir(&fingerprints).map_err(read_error(&fingerprints))? {
            let name = entry.map_err(read_error(&fingerprints))?.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !BuildScriptEnv::is_fingerprint_file(name) {
                continue;
            }
            let path = fingerprints.join(name);
            let json = fs::read_to_string(&path).map_err(read_error(&path))?;
            env.add_fingerprint(written.unit(), &json)
                .map_err(|source| TrackedEnvError::Fingerprint { path, source })?;
        }
    }
    Ok(env
        .differences(local_env)
        .into_iter()
        .filter(|difference| !CargoBuildEnv::forwards(difference.var()))
        .collect())
}

/// A synced fingerprint that the comparison of the tracked environment
/// cannot read. The comparison only warns, so the sync stays valid.
#[derive(Debug)]
pub enum TrackedEnvError {
    /// The fingerprint folder or file cannot be read.
    Read { path: PathBuf, source: io::Error },
    /// The file is not a fingerprint in the shape of Cargo's.
    Fingerprint {
        path: PathBuf,
        source: FingerprintJsonError,
    },
}

impl Display for TrackedEnvError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, .. } | Self::Fingerprint { path, .. } => {
                write!(f, "cannot read {}", path.display())
            }
        }
    }
}

impl Error for TrackedEnvError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Fingerprint { source, .. } => Some(source),
        }
    }
}

#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;
