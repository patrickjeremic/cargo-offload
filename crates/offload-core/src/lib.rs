#![forbid(unsafe_code)]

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
//! - [`Housekeeping`] gives the script of `cargo offload gc` and the
//!   free-space floor that each Cargo call checks.
//! - [`SamePaths`] lets the remote Cargo see the local paths, and
//!   [`OutsidePaths`] finds the path dependencies outside the worktree.
//! - [`NixSteps`] and [`PlainSteps`] enter the environment of the project
//!   on the remote host: its Nix dev shell, or rustup.
//! - [`Status`] parses the status line of the remote script.
//! - [`SshOptions`] gives the `ssh` arguments of each call kind, and
//!   [`RSYNC_SHELL`] runs rsync over them.
//! - [`TargetReport`] and [`CopySet`] drive the target sync, and
//!   [`BuildScriptEnv`] compares the environment that build scripts track.
//! - [`ManifestFile`], [`WorktreeIndex`], and [`CopyDecision`] drive the
//!   local copy of target content from sibling worktrees (D-019).
//! - [`run_program`] and [`ElfLayout`] find the program of
//!   `cargo offload run` and the ELF interpreter that it needs.
//! - [`DoctorProbe`] asks the host for all facts of `cargo offload doctor`
//!   in one call, and [`HostFacts`] reads its answer.
//! - [`dashboard`] holds the state that each call publishes for
//!   `cargo offload tui`.
//! - [`limits`] holds the agreed limits of the transport, the dashboard,
//!   and the rustup download.

pub mod dashboard;
pub mod limits;
mod local_copy;
mod nix;
mod outside;
mod paths;
mod plain;
mod program;
mod sync;
mod transport;
mod workspace_key;

pub use local_copy::{
    ContentHash, CopyDecision, FileStamp, IndexEntry, IndexError, ManifestFile, ManifestScope,
    SiblingSources, SourceFile, UnixNanos, WorktreeIndex,
};
pub use nix::{DerivationPathError, NixSteps, StoreDerivation};
pub use outside::{MetadataError, OutsideItems, OutsidePaths};
pub use paths::{LocalPathError, LocalPathProblem, NamespaceRefusal, PathMethod, SamePaths};
pub use plain::{
    PhaseLines, PlainSteps, RUSTUP_PHASE_LINE, RustupDecision, RustupInstall, TOOLCHAIN_PHASE_LINE,
    Terminal, ToolchainSource,
};
pub use program::{ElfLayout, FileRange, interpreter_path, is_stub_loader, run_program};
pub use sync::{
    BuildScriptEnv, CallMarker, CallTime, CargoRoots, CargoRootsError, CargoTarget, CheckLane,
    CommitId, CommitIdError, CopySet, DocFolder, EnvDifference, FileTimes, FingerprintJsonError,
    HASHED_OUTPUT_FOLDERS, LaneCandidate, LaneEnv, MARKER_NONCE_LEN, MbxTargetSettings,
    ObjectFormat, OutsideTree, ProfileDir, RemoteRsync, RemoteTime, ReportMarker, SourceSync,
    SyncPlan, TargetArgs, TargetReport, TargetReportError, TargetReportStep, TargetUnit, TimeScope,
    WrittenUnit, output_name_hashes, subcommand_at, touch_stamp, unit_call_times,
};
pub use transport::{
    AgentKeys, BOOTSTRAP_COMMAND, CargoBuildEnv, CargoBuildEnvError, ControlDir, ControlDirError,
    ControlDirProblem, DiskSpace, DoctorProbe, HostFacts, HostLoader, PlainOutput, ProbeError,
    ProgressWidth, QuoteError, RSYNC_SHELL, RSYNC_SHELL_HOST, RSYNC_SHELL_OPTIONS, RemoteScript,
    RemoteTool, Repair, ScriptBuilder, ScriptCleanup, ScriptCommand, ScriptStep, ShellWord,
    SshCall, SshOptions, Status, StatusError, ToolState,
};
pub use transport::{GcRun, HostClock, Housekeeping};
pub use workspace_key::{ClientId, KeyError, RepositoryKey, SourceKey, WorktreeKey};
