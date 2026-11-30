//! The same paths on the remote host (`docs/target-sync.md`, section "Same
//! paths", D-026).
//!
//! - [`SamePaths`] gives the script text that selects the path method on
//!   the host and starts Cargo in it.
//! - [`PathMethod`] is the method that the status line `ready` reports,
//!   with the [`NamespaceRefusal`] when the namespace did not work.

mod method;
mod script;

pub use method::{NamespaceRefusal, PathMethod};
pub use script::{LocalPathError, LocalPathProblem, SamePaths};
