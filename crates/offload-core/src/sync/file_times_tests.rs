use super::*;

fn one_group_script(paths: &[&str]) -> String {
    let mut times = FileTimes::new(TimeScope::All);
    for path in paths {
        times
            .insert(OsStr::new(path), 1)
            .expect("UTF-8 without NUL");
    }
    let mut text = String::new();
    times.push_touches(&mut text, &ShellWord::quote("src").expect("no NUL"));
    text
}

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
fn touch_combines_paths_exactly_at_the_byte_limit() {
    let first = "a".repeat(TOUCH_PATH_BYTES_MAX - 8);
    let arguments = format!(" '{first}' 'é'");
    assert_eq!(arguments.len(), TOUCH_PATH_BYTES_MAX);

    let script = one_group_script(&[&first, "é"]);
    let touches: Vec<_> = script
        .lines()
        .filter(|line| line.starts_with("  touch "))
        .collect();
    assert_eq!(touches.len(), 1);
    assert!(touches[0].ends_with(&arguments));
}

#[test]
fn touch_splits_paths_one_byte_over_the_byte_limit() {
    let first = "a".repeat(TOUCH_PATH_BYTES_MAX - 7);
    let arguments = format!(" '{first}' 'é'");
    assert_eq!(arguments.len(), TOUCH_PATH_BYTES_MAX + 1);

    let script = one_group_script(&[&first, "é"]);
    let touches: Vec<_> = script
        .lines()
        .filter(|line| line.starts_with("  touch "))
        .collect();
    assert_eq!(touches.len(), 2);
    assert!(touches[0].ends_with(&format!(" -- '{first}'")));
    assert!(touches[1].ends_with(" -- 'é'"));
}

#[test]
fn touch_puts_an_oversized_path_in_its_own_batch() {
    let oversized = "x".repeat(TOUCH_PATH_BYTES_MAX);
    let script = one_group_script(&["a", &oversized, "b"]);
    let touches: Vec<_> = script
        .lines()
        .filter(|line| line.starts_with("  touch "))
        .collect();
    assert_eq!(touches.len(), 3);
    assert!(touches[0].ends_with(" -- 'a'"));
    assert!(touches[1].ends_with(&format!(" -- '{oversized}'")));
    assert!(touches[2].ends_with(" -- 'b'"));
}

#[test]
fn no_files_give_no_step_text() {
    let mut text = String::new();
    FileTimes::new(TimeScope::Changed)
        .push_touches(&mut text, &ShellWord::quote("src").expect("no NUL"));
    assert!(text.is_empty());
}
