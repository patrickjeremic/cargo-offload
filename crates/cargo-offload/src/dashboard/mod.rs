//! The dashboard (D-042): each call publishes its state in a file of the
//! runtime folder, and `cargo offload tui` shows all calls of this machine
//! in a full-screen view with the keys of `mbx tui` and its own look
//! (D-052).
//!
//! See `docs/architecture.md`, section "Dashboard".

mod ansi;
mod app;
mod calls;
mod publisher;
mod speed_history;
mod terminal;
mod theme;
mod ui;

pub use publisher::{CallInfo, Publisher};
pub use terminal::show;
