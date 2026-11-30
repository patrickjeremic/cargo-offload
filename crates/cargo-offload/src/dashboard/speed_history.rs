//! The total upload and download speed of the last
//! [`SPEED_HISTORY`] (D-052), for the curves of the header. The dashboard
//! takes one sample at each read of the state files, every
//! [`REDRAW_INTERVAL`] (D-050).

use std::collections::VecDeque;

use offload_core::{
    dashboard::{Direction, UnixMillis},
    limits::{REDRAW_INTERVAL, SPEED_HISTORY},
};

/// The samples of a full window: one at each redraw.
const SAMPLES_MAX: usize = (SPEED_HISTORY.as_millis() / REDRAW_INTERVAL.as_millis()) as usize;

const _: () = assert!(
    SPEED_HISTORY
        .as_millis()
        .is_multiple_of(REDRAW_INTERVAL.as_millis()),
    "D-050, D-052: the speed history is a whole number of redraws"
);

#[derive(Clone, Copy, Debug)]
struct Sample {
    at: UnixMillis,
    up: u64,
    down: u64,
}

impl Sample {
    fn speed(&self, direction: Direction) -> u64 {
        match direction {
            Direction::Up => self.up,
            Direction::Down => self.down,
        }
    }
}

/// The speed samples of the last [`SPEED_HISTORY`], oldest first.
#[derive(Debug, Default)]
pub(super) struct SpeedHistory {
    samples: VecDeque<Sample>,
}

impl SpeedHistory {
    /// Adds the total speeds `(up, down)` in bytes per second at `now`,
    /// and drops the samples that are [`SPEED_HISTORY`] or more older. When
    /// the wall clock went back, the samples after `now` go too, as their
    /// times no longer fit the window.
    pub(super) fn record(&mut self, now: UnixMillis, (up, down): (u64, u64)) {
        while self.samples.back().is_some_and(|sample| sample.at > now) {
            self.samples.pop_back();
        }
        while self
            .samples
            .front()
            .is_some_and(|sample| now.since(sample.at) >= SPEED_HISTORY)
        {
            self.samples.pop_front();
        }
        // Reads closer than a redraw apart would otherwise pass the bound.
        if self.samples.len() == SAMPLES_MAX {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample { at: now, up, down });
        debug_assert!(
            self.samples.len() <= SAMPLES_MAX,
            "record drops the oldest sample before it adds one (D-052)"
        );
    }

    /// The speeds of `direction` in `columns` columns that end with the
    /// column of `now`, oldest first: the mean of the samples of each
    /// column, or `None` for a column without a sample.
    ///
    /// Each column covers a fixed span of the wall clock, a whole multiple
    /// of the span since the epoch, of [`SPEED_HISTORY`] divided by
    /// `columns`. A completed column therefore keeps its samples and its
    /// value from one redraw to the next, and the curve moves one column to
    /// the left only when a new span starts. The column of `now` shows the
    /// mean of the samples it has so far.
    pub(super) fn columns(
        &self,
        now: UnixMillis,
        columns: usize,
        direction: Direction,
    ) -> Vec<Option<u64>> {
        if columns == 0 {
            return Vec::new();
        }
        let window = u64::try_from(SPEED_HISTORY.as_millis()).expect("D-052: 5 minutes");
        let count = u64::try_from(columns).unwrap_or(u64::MAX);
        let span = (window / count).max(1);
        let current = now.get() / span;
        // The sum and the number of the samples of each column.
        let mut sums = vec![(0_u128, 0_u64); columns];
        for sample in &self.samples {
            let Some(back) = current.checked_sub(sample.at.get() / span) else {
                continue;
            };
            if back >= count {
                continue;
            }
            // `back < columns`, so the index lies in `0..columns` and the
            // cast keeps its value.
            let (sum, samples) = &mut sums[columns - 1 - back as usize];
            *sum += u128::from(sample.speed(direction));
            *samples += 1;
        }
        sums.into_iter()
            .map(|(sum, samples)| {
                // The mean of `u64` values fits a `u64`.
                (samples > 0).then(|| (sum / u128::from(samples)) as u64)
            })
            .collect()
    }

    /// The highest speed of `direction` in the window.
    pub(super) fn peak(&self, direction: Direction) -> u64 {
        self.samples
            .iter()
            .map(|sample| sample.speed(direction))
            .max()
            .unwrap_or(0)
    }
}

#[cfg(test)]
#[path = "speed_history_tests.rs"]
mod tests;
