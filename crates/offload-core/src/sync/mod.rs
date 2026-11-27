//! The remote side of the source sync (`docs/sync.md`).
//!
//! The client sends a git snapshot as a thin pack. The remote script keeps
//! one bare repository for each repository and one work tree, index, and
//! ref for each worktree (D-019). This module only generates the script
//! steps; the `cargo-offload` binary takes the snapshot and builds the pack.

mod steps;

pub use steps::{CommitId, CommitIdError, SourceSync, SyncPlan};
