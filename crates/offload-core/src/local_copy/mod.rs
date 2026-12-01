//! Target content shared across the local worktrees of one repository
//! (D-019, `docs/target-sync.md`, section "Content shared across
//! worktrees").
//!
//! - The manifest: after Cargo, the remote script lists the files of the
//!   target that the copy takes, each with its size, its file time, and
//!   the SHA-256 of its content ([`ManifestFile`]).
//! - The index: the client keeps, for each local worktree, the files that
//!   earlier syncs wrote there, with their hashes ([`WorktreeIndex`]).
//! - The decision: before rsync, a file that the worktree lacks and whose
//!   hash the index of a sibling worktree knows is copied from that
//!   sibling ([`CopyDecision`], [`SiblingSources`]).

mod index;
mod manifest;
mod plan;

pub use index::{IndexEntry, IndexError, WorktreeIndex};
pub(crate) use manifest::push_manifest;
pub use manifest::{ContentHash, FileStamp, ManifestFile, ManifestScope, UnixNanos};
pub use plan::{CopyDecision, SiblingSources, SourceFile};
