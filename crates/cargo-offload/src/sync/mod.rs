//! Source sync on the client: git snapshots of the working tree, of its
//! nested repositories, and of the path dependencies outside it, the packs
//! that carry them, and the record of confirmed snapshots
//! (`docs/sync.md`). `offload_core::SourceSync` generates the remote steps.

pub mod confirmed;
pub mod outside;
pub mod snapshot;
mod source;
