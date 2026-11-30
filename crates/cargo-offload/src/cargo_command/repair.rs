//! The repairs of a Cargo command: the bookkeeping of the repairs that the
//! remote host asks for, and the recovery of the snapshot after `git gc`
//! removed an object of the snapshot state.

use std::{
    io::{BufRead, Write},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use offload_core::{
    CallTime, CommitId, FileTimes, OutsideItems, OutsideTree, Repair, RustupInstall, SamePaths,
    SyncPlan, TimeScope,
};

use super::{CargoCommand, CargoError, REMOTE_ROOT, RemoteHost, dev_shell::CallEnv};
use crate::{
    plain::RustupPrompt,
    sync::{
        outside::outside_items,
        snapshot::{Repository, SnapshotError},
    },
};

/// A snapshot, the pack that carries it if the plan needs one, the local
/// times of its files, and the paths that remote Cargo sees.
pub(super) struct PreparedSync {
    pub(super) plan: SyncPlan,
    pub(super) pack: Option<Vec<u8>>,
    pub(super) times: FileTimes,
    /// The tree of the path dependencies outside the worktree, the parent
    /// of the snapshot, when the call has any.
    pub(super) outside: Option<OutsideTree>,
    /// The folders of the outside paths, which only the namespace shows.
    pub(super) outside_folders: Vec<PathBuf>,
    /// The local `CARGO_HOME`, the worktree, and the outside folders for
    /// the remote Cargo (D-026).
    pub(super) same_paths: SamePaths,
    /// The local time right before the snapshot read the work tree: T of
    /// the timestamp rule (D-039), and the name of the call marker. A file
    /// changed after it has a newer time, so local Cargo builds its unit
    /// again.
    pub(super) call: CallTime,
}

impl CargoCommand {
    /// Runs the repair that the remote host answered, so the call can run
    /// again: a full pack for `stale tree`, a copy of the dev shell
    /// derivation of `env` for `stale env`, the times of all files for
    /// `stale times`, and the `[y/N]` prompt of `prompt` for `missing
    /// rustup` (D-012), after which the calls install rustup.
    /// [`Repairs::record`] accepted `repair` before.
    pub(super) fn repair(
        &self,
        repair: Repair,
        remote: &impl RemoteHost,
        env: &mut CallEnv,
        sync: &mut PreparedSync,
        prompt: &mut RustupPrompt<impl BufRead, impl Write>,
    ) -> Result<(), CargoError> {
        match repair {
            Repair::StaleTree => {
                eprintln!(
                    "cargo-offload: the remote host lacks a confirmed snapshot; \
                     sending a full pack"
                );
                self.confirmed.forget_all()?;
                *sync = self.prepare_sync(TimeScope::All)?;
            }
            Repair::StaleEnv => {
                let CallEnv::Nix(dev_shell) = env else {
                    return Err(CargoError::UnexpectedRepair(repair));
                };
                eprintln!(
                    "cargo-offload: {} does not have this dev shell yet; sending its recipe",
                    self.host.as_str()
                );
                remote.copy_derivation(dev_shell.drv())?;
            }
            Repair::StaleTimes => {
                eprintln!(
                    "cargo-offload: the remote work tree lacks the local file times; \
                     sending the times of all files"
                );
                *sync = self.prepare_sync(TimeScope::All)?;
            }
            Repair::MissingRustup => {
                let CallEnv::Plain { install, .. } = env else {
                    return Err(CargoError::UnexpectedRepair(repair));
                };
                prompt.ask(&self.host)?;
                *install = RustupInstall::Approved;
            }
        }
        Ok(())
    }

    /// The file times that the first call sends: all, when the host has
    /// confirmed no snapshot of this worktree, so its work tree is new or
    /// unknown; else the changed ones (D-043).
    pub(super) fn time_scope(&self) -> Result<TimeScope, CargoError> {
        Ok(if self.confirmed.holds(&self.worktree)? {
            TimeScope::Changed
        } else {
            TimeScope::All
        })
    }

    /// Takes the snapshot with the file times of `scope` and builds its
    /// pack against the confirmed snapshots. The snapshot leaves out the
    /// target folder that the last target report named (D-040), and holds
    /// the path dependencies outside the worktree that the local
    /// `cargo metadata` names.
    ///
    /// When git fails because the user's `git gc` removed an object that
    /// a tool index or a confirmed snapshot names, the tool indexes and
    /// the confirmed record of the host go, and one full snapshot and pack
    /// follow, with the times of all files. A second failure is an error.
    pub(super) fn prepare_sync(&self, scope: TimeScope) -> Result<PreparedSync, CargoError> {
        let assumed = self.confirmed.load()?;
        let known_targets = self.local_target.known_folders()?;
        let outside = outside_items(
            &self.local_cargo,
            &self.current_dir,
            self.repository.worktree(),
            &self.cargo_home,
            &self.target_args,
        )?;
        let same_paths = SamePaths::new(
            &self.cargo_home,
            self.repository.worktree(),
            outside.binds(),
            &self.relative,
            REMOTE_ROOT,
            &self.worktree,
        )?;
        let error =
            match self.snapshot_and_pack(assumed, &known_targets, scope, &outside, &same_paths) {
                Ok(prepared) => return Ok(prepared),
                Err(error) => error,
            };
        if !Repository::lost_object(&error) {
            return Err(CargoError::Snapshot(error));
        }
        eprintln!(
            "cargo-offload: an object of the snapshot state is gone, probably after `git gc`; \
             taking a full snapshot"
        );
        self.repository.reset_index()?;
        self.confirmed.forget_all()?;
        self.snapshot_and_pack(
            Vec::new(),
            &known_targets,
            TimeScope::All,
            &outside,
            &same_paths,
        )
        .map_err(CargoError::SnapshotAfterReset)
    }

    fn snapshot_and_pack(
        &self,
        assumed: Vec<CommitId>,
        known_targets: &[PathBuf],
        scope: TimeScope,
        outside: &OutsideItems,
        same_paths: &SamePaths,
    ) -> Result<PreparedSync, SnapshotError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let call = CallTime::from_nanos(nanos);
        let snapshot = self.repository.snapshot(known_targets, scope, outside)?;
        let plan = SyncPlan::new(snapshot.commit, assumed);
        let pack = self.repository.pack(&plan, &snapshot.objects)?;
        Ok(PreparedSync {
            plan,
            pack,
            times: snapshot.times,
            outside: snapshot.outside,
            outside_folders: outside.binds().to_vec(),
            same_paths: same_paths.clone(),
            call,
        })
    }
}

/// The repairs of one command. Each repair runs at most once: after it,
/// the remote host has no reason to answer it again.
#[derive(Debug, Default)]
pub(super) struct Repairs {
    stale_tree: bool,
    stale_env: bool,
    stale_times: bool,
    missing_rustup: bool,
}

impl Repairs {
    pub(super) fn record(&mut self, repair: Repair) -> Result<(), CargoError> {
        let done = match repair {
            Repair::StaleTree => &mut self.stale_tree,
            Repair::StaleEnv => &mut self.stale_env,
            Repair::StaleTimes => &mut self.stale_times,
            Repair::MissingRustup => &mut self.missing_rustup,
        };
        if *done {
            return Err(CargoError::RepeatedRepair(repair));
        }
        *done = true;
        Ok(())
    }
}
