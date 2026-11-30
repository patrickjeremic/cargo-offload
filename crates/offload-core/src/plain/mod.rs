//! Plain mode on the remote host (`docs/environment.md`, section "Plain
//! mode"): Cargo runs through rustup when the project has no flake.
//!
//! - [`PlainSteps`] gives the rustup guard, the rustup installation, and
//!   the toolchain step of the remote script.
//! - [`RustupDecision`] decides the `[y/N]` prompt before the installation
//!   (D-012).
//! - [`PhaseLines`] finds the phase lines of the steps in the standard
//!   error of a call, for the dashboard.

mod phase_lines;
mod steps;

pub use phase_lines::PhaseLines;
pub use steps::{
    PlainSteps, RUSTUP_PHASE_LINE, RustupDecision, RustupInstall, TOOLCHAIN_PHASE_LINE, Terminal,
    ToolchainSource,
};
