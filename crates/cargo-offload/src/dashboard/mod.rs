//! The dashboard (D-042): each call publishes its state in a file of the
//! runtime folder, and `cargo offload tui` shows all calls of this machine
//! in a full-screen view that looks and works like `mbx tui`.
//!
//! See `docs/architecture.md`, section "Dashboard".

mod ansi;
mod app;
mod calls;
mod publisher;
mod terminal;
mod theme;
mod ui;

pub use publisher::{CallInfo, Publisher};
pub use terminal::show;
