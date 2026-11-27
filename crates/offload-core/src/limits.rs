//! Agreed limits of the transport.
//!
//! Each value cites its entry in `docs/decisions.md`. A new limit needs an
//! agreed ledger entry before it goes in here.

use std::time::Duration;

/// The shared SSH connection closes after this time without a call
/// (`ControlPersist`, D-013).
pub const CONTROL_PERSIST: Duration = Duration::from_secs(60 * 60);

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
