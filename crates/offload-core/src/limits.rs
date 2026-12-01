//! Agreed limits of the transport, of the dashboard, of the rustup
//! download of plain mode, and of the housekeeping of the remote host
//! (`cargo offload gc` and the free-space floor).
//!
//! Each value cites its entry in `docs/decisions.md`. A new limit needs an
//! agreed ledger entry before it goes in here.

use std::time::Duration;

/// The shared SSH connection closes after this time without a call
/// (`ControlPersist`, D-013).
pub const CONTROL_PERSIST: Duration = Duration::from_secs(60 * 60);

/// `cargo offload gc` deletes a remote workspace, and a dev shell profile,
/// whose last use is longer ago than this (D-014).
pub const GC_UNUSED_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// `ssh` gives up a new connection after this time (`ConnectTimeout`, D-029).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Interval of the SSH keepalive probes (`ServerAliveInterval`, D-028).
pub const SERVER_ALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Unanswered keepalive probes before `ssh` closes a dead connection
/// (`ServerAliveCountMax`, D-028).
pub const SERVER_ALIVE_COUNT_MAX: u32 = 4;

/// The client writes one heartbeat line this often after `ready` (D-027).
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

/// The remote watchdog compares the heartbeat count this often (D-027).
pub const WATCHDOG_TICK: Duration = Duration::from_secs(15);

/// The remote watchdog stops the call after this time without a heartbeat
/// (D-027).
pub const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(60);

/// Watchdog ticks in a row without a new heartbeat before the stop:
/// [`WATCHDOG_TIMEOUT`] in units of [`WATCHDOG_TICK`] (D-027).
pub const WATCHDOG_QUIET_TICKS: u64 = WATCHDOG_TIMEOUT.as_secs() / WATCHDOG_TICK.as_secs();

const _: () = assert!(
    WATCHDOG_TIMEOUT
        .as_secs()
        .is_multiple_of(WATCHDOG_TICK.as_secs()),
    "D-027: the watchdog timeout is a whole number of ticks"
);

/// In plain mode, the download of `rustup-init` on the remote host gives up
/// a connection after this time (D-049).
pub const RUSTUP_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// In plain mode, the download of `rustup-init` on the remote host stops
/// after this time without progress (D-049). It has no total time limit.
pub const RUSTUP_STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// A call publishes its state for the dashboard at most this often; a
/// phase change and the end publish at once (D-050).
pub const PUBLISH_INTERVAL: Duration = Duration::from_millis(250);

/// `cargo offload tui` reads the state files and redraws this often
/// (D-050).
pub const REDRAW_INTERVAL: Duration = Duration::from_millis(250);

/// A call keeps this many of its last lines of Cargo output for the
/// dashboard (D-050).
pub const OUTPUT_LINES_MAX: usize = 1000;

/// The dashboard copy of the output keeps at most this many bytes of one
/// line; the rest of the line is dropped, and the kept part ends with a
/// mark. The output of the call stays whole. Agreed with the user (D-051).
pub const OUTPUT_LINE_BYTES_MAX: usize = 4096;

/// One `touch` call takes at most this many bytes of quoted path arguments,
/// including their leading spaces. Agreed with the user (D-056).
pub const TOUCH_PATH_BYTES_MAX: usize = 128 * 1024;

/// The plain output of a call that goes to no terminal holds back at most
/// this many bytes of its unfinished line, because a carriage return can
/// still overwrite it. A longer line goes out at once, and a later
/// carriage return no longer removes it. Cargo's progress line is at most
/// the progress width, so it stays below the limit. Agreed with the user
/// (D-053).
pub const PLAIN_LINE_HOLD_MAX: usize = 4096;

/// The dashboard shows a finished call this long after its end, then
/// removes its state file (D-050).
pub const FINISHED_VISIBLE: Duration = Duration::from_secs(10 * 60);

/// `cargo offload tui` draws the total upload and download speed over this
/// last time, one sample at each redraw. Agreed with the user (D-052).
pub const SPEED_HISTORY: Duration = Duration::from_secs(5 * 60);

/// The remote host keeps this share of the capacity of its disk free, in
/// percent (D-048).
pub const FREE_FLOOR_PERCENT: u64 = 10;

/// The free-space floor is at least this many bytes: 5 GiB (D-048
/// amendment).
pub const FREE_FLOOR_MIN: u64 = 5 << 30;

/// The free-space floor is at most this many bytes: 50 GiB (D-048
/// amendment).
pub const FREE_FLOOR_MAX: u64 = 50 << 30;

/// The free-space floor of a disk of `capacity` bytes: [`FREE_FLOOR_PERCENT`]
/// of the capacity, at least [`FREE_FLOOR_MIN`] and at most
/// [`FREE_FLOOR_MAX`] (D-048).
#[must_use]
pub const fn free_floor(capacity: u64) -> u64 {
    let share = capacity / 100 * FREE_FLOOR_PERCENT;
    if share < FREE_FLOOR_MIN {
        FREE_FLOOR_MIN
    } else if share > FREE_FLOOR_MAX {
        FREE_FLOOR_MAX
    } else {
        share
    }
}
