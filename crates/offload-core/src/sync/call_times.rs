//! The local time of each unit that remote Cargo wrote (D-039).
//!
//! Each Cargo call leaves a call marker on the remote host before Cargo
//! runs: an empty file named by the local time T of the call, whose remote
//! file time is the remote call start. A unit belongs to the newest call
//! that started before its newest fingerprint file, and gets the T of that
//! call. The markers stay until a sync has finished, so a call whose sync
//! never happened still gives its units their own T.

use std::{
    collections::BTreeMap,
    fmt::{self, Display, Formatter},
};

use super::target_units::TargetUnit;
use crate::local_copy::UnixNanos;

/// The local time of a call: nanoseconds since the Unix epoch on the clock
/// of the client, right before the snapshot of the call (T of D-039).
///
/// ```
/// use offload_core::CallTime;
///
/// let t = CallTime::from_nanos(1_796_035_627_836_491_871);
/// assert_eq!(t.to_string(), "1796035627836491871");
/// assert_eq!(CallTime::parse("1796035627836491871"), Some(t));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallTime(u64);

impl CallTime {
    /// The time `nanos` nanoseconds after the Unix epoch.
    #[inline]
    #[must_use]
    pub const fn from_nanos(nanos: u64) -> Self {
        Self(nanos)
    }

    /// Nanoseconds since the Unix epoch.
    #[inline]
    #[must_use]
    pub const fn as_nanos(self) -> u64 {
        self.0
    }

    /// Parses the decimal form of [`Display`]: ASCII digits only.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        text.parse().ok().map(Self)
    }
}

impl Display for CallTime {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A file time on the remote host, as `find -printf '%T@'` prints it:
/// seconds since the Unix epoch, then optionally a dot and a fraction.
/// Digits after the ninth of the fraction are below a nanosecond and
/// dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RemoteTime {
    secs: u64,
    nanos: u32,
}

impl RemoteTime {
    /// Parses `<seconds>[.<fraction>]`.
    ///
    /// ```
    /// use offload_core::RemoteTime;
    ///
    /// assert!(RemoteTime::parse("10.000000002") > RemoteTime::parse("10.0000000019"));
    /// assert_eq!(RemoteTime::parse("1796035627.5"), RemoteTime::parse("1796035627.500000000"));
    /// assert!(RemoteTime::parse("-1").is_none());
    /// ```
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (secs, fraction) = text.split_once('.').unwrap_or((text, ""));
        let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        if secs.is_empty() || !digits(secs) || !digits(fraction) {
            return None;
        }
        let mut nanos = 0_u32;
        for index in 0..9 {
            let digit = fraction.as_bytes().get(index).map_or(0, |b| b - b'0');
            nanos = nanos * 10 + u32::from(digit);
        }
        Some(Self {
            secs: secs.parse().ok()?,
            nanos,
        })
    }

    /// The time in nanoseconds since the Unix epoch; none beyond the
    /// range of [`UnixNanos`], past the year 2554.
    #[must_use]
    pub fn unix_nanos(self) -> Option<UnixNanos> {
        self.secs
            .checked_mul(1_000_000_000)
            .and_then(|nanos| nanos.checked_add(u64::from(self.nanos)))
            .map(UnixNanos::new)
    }
}

/// The marker of one call: the local time T of the call, and the remote
/// file time of its marker, which is the remote start of the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallMarker {
    call: CallTime,
    started: RemoteTime,
}

impl CallMarker {
    /// The marker of the call at local time `call` that started at the
    /// remote time `started`.
    #[must_use]
    pub const fn new(call: CallTime, started: RemoteTime) -> Self {
        Self { call, started }
    }

    /// The local time of the call.
    #[inline]
    #[must_use]
    pub const fn call(&self) -> CallTime {
        self.call
    }
}

/// A unit that remote Cargo wrote in a call since the last finished sync,
/// with the local time of that call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenUnit {
    unit: TargetUnit,
    call: CallTime,
}

impl WrittenUnit {
    /// The unit `unit` of the call at local time `call`.
    pub(crate) const fn new(unit: TargetUnit, call: CallTime) -> Self {
        Self { unit, call }
    }

    /// The unit.
    #[inline]
    #[must_use]
    pub const fn unit(&self) -> &TargetUnit {
        &self.unit
    }

    /// The local time of the call that wrote it.
    #[inline]
    #[must_use]
    pub const fn call(&self) -> CallTime {
        self.call
    }
}

/// Gives each unit of `fingerprints` the local time of the newest call in
/// `markers` that started at or before the newest fingerprint file of the
/// unit. `fingerprints` holds one remote file time for each fingerprint
/// file. A unit older than every marker belongs to no call here and is
/// left out. The result is sorted by unit.
///
/// ```
/// use offload_core::{CallMarker, CallTime, RemoteTime, TargetUnit, unit_call_times};
///
/// let time = |text| RemoteTime::parse(text).expect("time");
/// let markers = [
///     CallMarker::new(CallTime::from_nanos(1_000), time("100")),
///     CallMarker::new(CallTime::from_nanos(2_000), time("200")),
/// ];
/// let unit = TargetUnit::parse("debug/build/app/1111111111111111").expect("unit");
/// let written = unit_call_times(&markers, &[(unit, time("150"))]);
/// assert_eq!(written[0].call(), CallTime::from_nanos(1_000));
/// ```
#[must_use]
pub fn unit_call_times(
    markers: &[CallMarker],
    fingerprints: &[(TargetUnit, RemoteTime)],
) -> Vec<WrittenUnit> {
    let mut newest: BTreeMap<&TargetUnit, RemoteTime> = BTreeMap::new();
    for (unit, time) in fingerprints {
        newest
            .entry(unit)
            .and_modify(|newest| *newest = (*newest).max(*time))
            .or_insert(*time);
    }
    newest
        .into_iter()
        .filter_map(|(unit, time)| {
            let marker = markers
                .iter()
                .filter(|marker| marker.started <= time)
                .max_by_key(|marker| (marker.started, marker.call))?;
            Some(WrittenUnit {
                unit: unit.clone(),
                call: marker.call,
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "call_times_tests.rs"]
mod tests;
