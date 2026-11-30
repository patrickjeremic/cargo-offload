//! The repairs of a Cargo command: the bookkeeping of the repairs that the
//! remote host asks for, and the recovery of the snapshot after `git gc`
//! removed an object of the snapshot state.

use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use offload_core::{CallTime, CommitId, FileTimes, Repair, StoreDerivation, SyncPlan, TimeScope};

use super::{CargoCommand, CargoError, RemoteHost};
use crate::sync::snapshot::SnapshotError;

/// A snapshot, the pack that carries it if the plan needs one, and the
/// local times of its files.
pub(super) struct PreparedSync {
    pub(super) plan: SyncPlan,
    pub(super) pack: Option<Vec<u8>>,
    pub(super) times: FileTimes,
    /// The local time right before the snapshot read the work tree: T of
    /// the timestamp rule (D-039), and the name of the call marker. A file
    /// changed after it has a newer time, so local Cargo builds its unit
    /// again.
    pub(super) call: CallTime,
}

impl CargoCommand {
    /// Runs the repair that the remote host answered, so the call can run
    /// again: a full pack for `stale tree`, a copy of `drv` for
    /// `stale env`, the times of all files for `stale times`.
    /// [`Repairs::record`] accepted `repair` before.
    pub(super) fn repair(
        &self,
        repair: Repair,
        remote: &impl RemoteHost,
        drv: &StoreDerivation,
        sync: &mut PreparedSync,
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
                eprintln!(
                    "cargo-offload: {} does not have this dev shell yet; sending its recipe",
                    self.host.as_str()
                );
                remote.copy_derivation(drv)?;
            }
            Repair::StaleTimes => {
                eprintln!(
                    "cargo-offload: the remote work tree lacks the local file times; \
                     sending the times of all files"
                );
                *sync = self.prepare_sync(TimeScope::All)?;
            }
            Repair::MissingRustup => {
                debug_assert!(false, "Repairs::record rejects missing rustup");
                unreachable!("Repairs::record rejects missing rustup");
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
    /// target folder that the last target report named (D-040).
    ///
    /// When git fails because the user's `git gc` removed an object that
    /// the tool index or a confirmed snapshot names, the tool index and the
    /// confirmed record of the host go, and one full snapshot and pack
    /// follow, with the times of all files. A second failure is an error.
    pub(super) fn prepare_sync(&self, scope: TimeScope) -> Result<PreparedSync, CargoError> {
        let assumed = self.confirmed.load()?;
        let known_targets = self.local_target.known_folders()?;
        let error = match self.snapshot_and_pack(assumed.clone(), &known_targets, scope) {
            Ok(prepared) => return Ok(prepared),
            Err(error) => error,
        };
        if !self.repository.lost_object(&error, &assumed)? {
            return Err(CargoError::Snapshot(error));
        }
        eprintln!(
            "cargo-offload: an object of the snapshot state is gone, probably after `git gc`; \
             taking a full snapshot"
        );
        self.repository.reset_index()?;
        self.confirmed.forget_all()?;
        self.snapshot_and_pack(Vec::new(), &known_targets, TimeScope::All)
            .map_err(CargoError::SnapshotAfterReset)
    }

    fn snapshot_and_pack(
        &self,
        assumed: Vec<CommitId>,
        known_targets: &[PathBuf],
        scope: TimeScope,
    ) -> Result<PreparedSync, SnapshotError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let call = CallTime::from_nanos(nanos);
        let snapshot = self.repository.snapshot(known_targets, scope)?;
        let plan = SyncPlan::new(snapshot.commit, assumed);
        let pack = self.repository.pack(&plan)?;
        Ok(PreparedSync {
            plan,
            pack,
            times: snapshot.times,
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
}

impl Repairs {
    pub(super) fn record(&mut self, repair: Repair) -> Result<(), CargoError> {
        let done = match repair {
            Repair::StaleTree => &mut self.stale_tree,
            Repair::StaleEnv => &mut self.stale_env,
            Repair::StaleTimes => &mut self.stale_times,
            // The Nix mode script has no rustup guard.
            Repair::MissingRustup => return Err(CargoError::UnexpectedRepair(repair)),
        };
        if *done {
            return Err(CargoError::RepeatedRepair(repair));
        }
        *done = true;
        Ok(())
    }
}
