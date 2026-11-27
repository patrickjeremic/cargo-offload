//! Pure core of cargo-offload.
//!
//! This crate does no I/O. It reads no clock, no environment, and no file.
//! The `cargo-offload` binary does all process calls and passes the facts in
//! as values.
//!
//! - [`ShellWord`] quotes one argument for the remote POSIX `sh` script.
//! - [`RepositoryKey`] and [`WorktreeKey`] name the remote folders of a
//!   repository and of a worktree.

mod shell_word;
mod workspace_key;

pub use shell_word::{QuoteError, ShellWord};
pub use workspace_key::{ClientId, KeyError, RepositoryKey, WorktreeKey};
