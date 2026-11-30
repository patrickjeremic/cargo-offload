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
fn each_column_holds_the_highest_sample_of_its_part_of_the_window() {
    let mut history = SpeedHistory::default();
    // Four columns of 75 s each; the newest column ends at `now`.
    let now = 1_000_000;
    for (age, up) in [
        (299_999, 1),
        (200_000, 7),
        (160_000, 5),
        (10_000, 3),
        (0, 2),
    ] {
        history.record(at(now - age), (up, up * 10));
    }
    assert_eq!(
        history.columns(at(now), 4, Direction::Up),
        [Some(1), Some(7), None, Some(3)]
    );
    assert_eq!(
        history.columns(at(now), 4, Direction::Down),
        [Some(10), Some(70), None, Some(30)]
    );
    assert!(history.columns(at(now), 0, Direction::Up).is_empty());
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
