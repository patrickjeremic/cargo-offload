//! Nix mode on the remote host (`docs/environment.md`, section "Nix mode").
//!
//! - [`StoreDerivation`] is a checked store derivation path of a dev shell.
//! - [`NixSteps`] gives the guard, the realisation step, and the command
//!   prefix of the remote script for one derivation and one workspace.

mod steps;

pub use steps::{DerivationPathError, NixSteps, StoreDerivation};
