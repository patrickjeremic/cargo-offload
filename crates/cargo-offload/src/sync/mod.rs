//! Source sync on the client: git snapshots of the working tree, the packs
//! that carry them, and the record of confirmed snapshots
//! (`docs/sync.md`). `offload_core::SourceSync` generates the remote steps.

pub mod confirmed;
pub mod snapshot;
