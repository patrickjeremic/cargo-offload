//! Pure core of cargo-offload.
//!
//! This crate does no I/O. It reads no clock, no environment, and no file.
//! The `cargo-offload` binary does all process calls and passes the facts in
//! as values.
//!
//! - [`ShellWord`] quotes one argument for the remote POSIX `sh` script.
//! - [`RepositoryKey`] and [`WorktreeKey`] name the remote folders of a
//!   repository and of a worktree.
//! - [`RemoteScript`] generates the remote script from [`ScriptStep`]
//!   values, and [`BOOTSTRAP_COMMAND`] starts it under any login shell.
//! - [`SamePaths`] lets the remote Cargo see the local paths.
//! - [`Status`] parses the status line of the remote script.
//! - [`SshOptions`] gives the `ssh` arguments of each call kind, and
//!   [`RSYNC_SHELL`] runs rsync over them.
//! - [`TargetReport`] and [`copy_rules`] drive the target sync, and
//!   [`BuildScriptEnv`] compares the environment that build scripts track.
//! - [`limits`] holds the agreed time limits of the transport.

pub mod limits;
mod nix;
mod paths;
mod remote_script;
mod shell_word;
mod ssh_options;
mod status;
mod sync;
mod workspace_key;

pub use nix::{DerivationPathError, NixSteps, StoreDerivation};
pub use paths::{LocalPathError, LocalPathProblem, NamespaceRefusal, PathMethod, SamePaths};
pub use remote_script::{
    BOOTSTRAP_COMMAND, RemoteScript, ScriptBuilder, ScriptCleanup, ScriptCommand, ScriptStep,
    TerminalStyle,
};
pub use shell_word::{QuoteError, ShellWord};
pub use ssh_options::{
    ControlDir, ControlDirError, ControlDirProblem, RSYNC_SHELL, RSYNC_SHELL_HOST,
    RSYNC_SHELL_OPTIONS, SshCall, SshOptions,
};
pub use status::{Repair, Status, StatusError};
pub use sync::{
    BuildScriptEnv, CallMarker, CallTime, CargoRoots, CargoRootsError, CargoTarget, CheckLane,
    CommitId, CommitIdError, DocFolder, EnvDifference, FileTimes, FingerprintJsonError,
    HASHED_OUTPUT_FOLDERS, LaneCandidate, LaneEnv, MARKER_NONCE_LEN, MbxTargetSettings, ProfileDir,
    RemoteRsync, RemoteTime, ReportMarker, SourceSync, SyncPlan, TargetArgs, TargetReport,
    TargetReportError, TargetReportStep, TargetUnit, TimeScope, WrittenUnit, copy_rules,
    output_name_hashes, touch_stamp, unit_call_times,
};
pub use workspace_key::{ClientId, KeyError, RepositoryKey, WorktreeKey};
