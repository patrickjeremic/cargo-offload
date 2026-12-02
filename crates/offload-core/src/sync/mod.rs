//! The remote side of both syncs.
//!
//! - Source sync (`docs/sync.md`): the client sends a git snapshot as a
//!   thin pack. The remote script keeps one bare repository for each
//!   repository and one work tree, index, and ref for each worktree
//!   (D-019). This module only generates the script steps; the
//!   `cargo-offload` binary takes the snapshot and builds the pack.
//! - Target sync (`docs/target-sync.md`): after Cargo, the remote script
//!   reports the target folder that Cargo names, its profile folders, and
//!   the units that Cargo wrote, and the client copies the target with
//!   rsync and the filter rules of this module.

mod call_times;
mod file_times;
mod steps;
mod target_args;
mod target_report;
mod target_units;
mod tracked_env;

pub use call_times::{CallMarker, CallTime, RemoteTime, WrittenUnit, unit_call_times};
pub use file_times::{FileTimes, TimeScope, touch_stamp};
pub use steps::{CommitId, CommitIdError, ObjectFormat, OutsideTree, SourceSync, SyncPlan};
pub use target_args::{
    CargoRoots, CargoRootsError, CheckLane, LaneCandidate, LaneEnv, MbxTargetSettings, TargetArgs,
    subcommand_at,
};
pub use target_report::{
    CargoTarget, MARKER_NONCE_LEN, RemoteRsync, ReportMarker, TargetReport, TargetReportError,
    TargetReportStep,
};
pub(crate) use target_units::{
    CACHE_TAG, DOC_FOLDER, SYNCED_FOLDERS, SYNCED_HIDDEN_FILE, push_awk,
};
pub use target_units::{
    CopySet, DocFolder, HASHED_OUTPUT_FOLDERS, ProfileDir, TargetUnit, output_name_hashes,
};
pub use tracked_env::{BuildScriptEnv, EnvDifference, FingerprintJsonError};
