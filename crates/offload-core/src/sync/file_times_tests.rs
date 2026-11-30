use super::*;

#[test]
fn touch_stamp_gives_the_utc_calendar_time_with_nanoseconds() {
    // Each expected value is what `date -u -d @<secs>` prints.
    for (nanos, stamp) in [
        (0, "1970-01-01T00:00:00.000000000Z"),
        (1, "1970-01-01T00:00:00.000000001Z"),
        (951_782_399_999_999_999, "2000-02-28T23:59:59.999999999Z"),
        (951_782_400_000_000_000, "2000-02-29T00:00:00.000000000Z"),
        (1_709_164_800_500_000_000, "2024-02-29T00:00:00.500000000Z"),
        (1_798_761_599_000_000_007, "2026-12-31T23:59:59.000000007Z"),
        (4_107_542_400_000_000_000, "2100-03-01T00:00:00.000000000Z"),
    ] {
        assert_eq!(touch_stamp(nanos), stamp, "{nanos}");
    }
}

#[test]
fn files_of_one_time_share_one_touch() {
    let mut times = FileTimes::new(TimeScope::All);
    for (path, nanos) in [("b", 2), ("a", 1), ("it's", 2)] {
        times
            .insert(OsStr::new(path), nanos)
            .expect("UTF-8 without NUL");
    }
    assert_eq!(times.len(), 3);
    let mut text = String::new();
    times.push_touches(&mut text, &ShellWord::quote("src").expect("no NUL"));
    assert_eq!(
        text,
        "(\n  cd -- 'src'\n\
         \x20 touch -c -m -d 1970-01-01T00:00:00.000000001Z -- 'a'\n\
         \x20 touch -c -m -d 1970-01-01T00:00:00.000000002Z -- 'b' 'it'\\''s'\n)\n"
    );
}

#[test]
fn no_files_give_no_step_text() {
    let mut text = String::new();
    FileTimes::new(TimeScope::Changed)
        .push_touches(&mut text, &ShellWord::quote("src").expect("no NUL"));
    assert!(text.is_empty());
}
