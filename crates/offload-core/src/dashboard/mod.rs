//! The dashboard of `cargo offload tui` (D-042): the state that each call
//! publishes in its state file, and the rules of the published state.
//!
//! - [`CallState`] is the content of a state file, and
//!   [`CallState::retention`] decides how long the dashboard keeps it.
//! - [`OutputTail`] keeps the last lines of Cargo output of a call.
//! - [`Throttle`] spaces the writes of a call (D-050).
//! - [`RsyncProgress`] reads the progress of the target sync.

mod call_state;
mod output_tail;
mod rsync_progress;
mod throttle;

pub use call_state::{
    BuildProgress, CallProcess, CallState, Direction, Finished, Phase, ProcessStart, Retention,
    STATE_VERSION, StateFileError, Transfer, UnixMillis,
};
pub use output_tail::{OutputStream, OutputTail};
pub use rsync_progress::{RsyncProgress, RsyncRecord};
pub use throttle::{PublishAt, Throttle, Urgency};
