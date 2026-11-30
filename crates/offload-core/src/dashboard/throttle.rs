//! When a call writes its state file (D-050).

use std::time::Duration;

use crate::limits::PUBLISH_INTERVAL;

/// How soon a change must reach the state file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    /// New bytes or output: at most every [`PUBLISH_INTERVAL`].
    Routine,
    /// A phase change or the end: at once.
    Immediate,
}

/// When to write the pending change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishAt {
    /// Write now.
    Now,
    /// Write after this wait.
    After(Duration),
}

/// Spaces the writes of routine changes by [`PUBLISH_INTERVAL`]. Times are
/// durations on a monotonic clock that the caller reads, so tests drive
/// the throttle with any clock.
#[derive(Debug, Default)]
pub struct Throttle {
    last: Option<Duration>,
}

impl Throttle {
    /// Decides for a pending change at `now`. [`PublishAt::Now`] counts as
    /// a write at `now`.
    pub fn decide(&mut self, now: Duration, urgency: Urgency) -> PublishAt {
        let due = match (urgency, self.last) {
            (Urgency::Immediate, _) | (Urgency::Routine, None) => now,
            (Urgency::Routine, Some(last)) => last + PUBLISH_INTERVAL,
        };
        if now < due {
            return PublishAt::After(due - now);
        }
        self.last = Some(now);
        PublishAt::Now
    }
}

#[cfg(test)]
#[path = "throttle_tests.rs"]
mod tests;
