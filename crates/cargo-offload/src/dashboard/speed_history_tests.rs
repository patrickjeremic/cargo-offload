use super::*;

const STEP: u64 = 250;
const WINDOW: u64 = 300_000;

fn at(millis: u64) -> UnixMillis {
    UnixMillis::new(millis)
}

#[test]
fn the_limits_give_one_sample_for_each_redraw_of_five_minutes() {
    assert_eq!(u128::from(STEP), REDRAW_INTERVAL.as_millis());
    assert_eq!(u128::from(WINDOW), SPEED_HISTORY.as_millis());
    assert_eq!(SAMPLES_MAX, 1_200);
}

#[test]
fn a_sample_leaves_the_window_after_five_minutes() {
    let mut history = SpeedHistory::default();
    let peaks =
        |history: &SpeedHistory| (history.peak(Direction::Up), history.peak(Direction::Down));
    history.record(at(0), (900, 40));
    history.record(at(WINDOW - 1), (0, 0));
    assert_eq!(peaks(&history), (900, 40));
    history.record(at(WINDOW), (0, 0));
    assert_eq!(peaks(&history), (0, 0));
    assert_eq!(history.samples.len(), 2);
}

#[test]
fn one_sample_for_each_redraw_fills_each_redraw_column_of_the_window() {
    let mut history = SpeedHistory::default();
    let mut now = 0;
    while now <= 2 * WINDOW {
        history.record(at(now), (now, 0));
        now += STEP;
    }
    let now = at(now - STEP);
    assert_eq!(history.samples.len(), SAMPLES_MAX);
    let columns = history.columns(now, SAMPLES_MAX, Direction::Up);
    // The newest sample is at `2 * WINDOW`; one exactly a window older left.
    let oldest = WINDOW + STEP;
    assert_eq!(columns.first(), Some(&Some(oldest)));
    assert_eq!(columns.last(), Some(&Some(2 * WINDOW)));
    assert!(columns.iter().all(Option::is_some));
}

#[test]
fn each_column_holds_the_mean_of_its_span_of_the_clock() {
    let mut history = SpeedHistory::default();
    // Four columns of 75 s each, from a multiple of 75 s; `now` lies in
    // the span from 975 s to 1050 s.
    let now = 1_000_000;
    for (time, up) in [
        (760_000, 1),
        (800_000, 3),
        (850_000, 7),
        (980_000, 4),
        (1_000_000, 6),
    ] {
        history.record(at(time), (up, up * 10));
    }
    assert_eq!(
        history.columns(at(now), 4, Direction::Up),
        [Some(2), Some(7), None, Some(5)]
    );
    assert_eq!(
        history.columns(at(now), 4, Direction::Down),
        [Some(20), Some(70), None, Some(50)]
    );
    assert!(history.columns(at(now), 0, Direction::Up).is_empty());
}

/// Columns of 7.5 s for a curve 40 columns wide.
const COLUMNS: usize = 40;
const SPAN: u64 = WINDOW / COLUMNS as u64;

/// Records one sample each redraw from `from` through `to`, with a speed
/// that changes at each sample.
fn record_varying(history: &mut SpeedHistory, from: u64, to: u64) {
    let mut now = from;
    while now <= to {
        history.record(at(now), (now / STEP * 37 % 1_000, 0));
        now += STEP;
    }
}

#[test]
fn redraws_inside_one_span_leave_the_completed_columns_unchanged() {
    let mut history = SpeedHistory::default();
    let span_start = 100 * SPAN;
    record_varying(&mut history, 0, span_start + 1_000);
    let early = history.columns(at(span_start + 1_000), COLUMNS, Direction::Up);
    record_varying(&mut history, span_start + 1_000 + STEP, span_start + 6_000);
    let late = history.columns(at(span_start + 6_000), COLUMNS, Direction::Up);
    assert_eq!(early[..COLUMNS - 1], late[..COLUMNS - 1]);
    assert!(early.iter().all(Option::is_some));

    // At the next span, the curve moves one column to the left.
    let next = span_start + SPAN;
    record_varying(&mut history, span_start + 6_000 + STEP, next);
    let moved = history.columns(at(next), COLUMNS, Direction::Up);
    assert_eq!(moved[..COLUMNS - 2], late[1..COLUMNS - 1]);
}

#[test]
fn a_constant_speed_gives_a_flat_curve_also_in_the_current_column() {
    let mut history = SpeedHistory::default();
    let mut now = 0;
    while now <= 2 * WINDOW + 3_000 {
        history.record(at(now), (500, 0));
        now += STEP;
    }
    let columns = history.columns(at(now - STEP), COLUMNS, Direction::Up);
    assert_eq!(columns, vec![Some(500); COLUMNS]);
}

#[test]
fn a_clock_that_went_back_drops_the_later_samples() {
    let mut history = SpeedHistory::default();
    history.record(at(10_000), (5, 0));
    history.record(at(20_000), (9, 0));
    history.record(at(15_000), (1, 0));
    assert_eq!(history.peak(Direction::Up), 5);
    assert_eq!(history.samples.len(), 2);
}

#[test]
fn reads_closer_than_a_redraw_stay_in_the_bound() {
    let mut history = SpeedHistory::default();
    for _ in 0..=SAMPLES_MAX {
        history.record(at(7), (1, 1));
    }
    assert_eq!(history.samples.len(), SAMPLES_MAX);
}
