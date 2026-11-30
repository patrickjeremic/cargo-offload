use super::*;

/// A tail after the chunks of `pushes`, in order.
fn tail_of(pushes: &[(OutputStream, &[u8])]) -> OutputTail {
    let mut tail = OutputTail::default();
    for (stream, chunk) in pushes {
        tail.push(*stream, chunk);
    }
    tail
}

#[test]
fn a_carriage_return_replaces_the_unfinished_line() {
    let mut tail = tail_of(&[(
        OutputStream::Stderr,
        b"   Compiling a\n    Building [=> ] 1/2\r",
    )]);
    assert_eq!(tail.lines(), ["   Compiling a", "    Building [=> ] 1/2"]);
    tail.push(
        OutputStream::Stderr,
        b"    Building [==>] 2/2\r   Compiling b\n",
    );
    assert_eq!(tail.lines(), ["   Compiling a", "   Compiling b"]);
    // A CRLF line end keeps the line.
    tail.push(OutputStream::Stderr, b"crlf\r\n");
    assert_eq!(tail.lines().last().map(String::as_str), Some("crlf"));
}

#[test]
fn each_stream_keeps_its_own_unfinished_line() {
    let mut tail = tail_of(&[
        (OutputStream::Stdout, b"test a ... "),
        (OutputStream::Stderr, b"warn"),
        (OutputStream::Stdout, b"ok\n"),
        (OutputStream::Stderr, b"ing: x\n"),
    ]);
    assert_eq!(tail.lines(), ["test a ... ok", "warning: x"]);
    tail.push(OutputStream::Stderr, b"\xffbad");
    assert_eq!(tail.lines().last().map(String::as_str), Some("\u{fffd}bad"));
}

#[test]
fn the_tail_keeps_the_last_lines_only_and_numbers_its_first_line() {
    let mut tail = OutputTail::default();
    assert_eq!(tail.first_line(), 0);
    for index in 0..OUTPUT_LINES_MAX + 5 {
        tail.push(OutputStream::Stdout, format!("line {index}\n").as_bytes());
    }
    let lines = tail.lines();
    assert_eq!(lines.len(), OUTPUT_LINES_MAX);
    assert_eq!((lines[0].as_str(), tail.first_line()), ("line 5", 5));
    tail.push(OutputStream::Stdout, b"open");
    let lines = tail.lines();
    assert_eq!(lines.len(), OUTPUT_LINES_MAX);
    assert_eq!((lines[0].as_str(), tail.first_line()), ("line 6", 6));
    assert_eq!(lines[OUTPUT_LINES_MAX - 1], "open");
    // The unfinished line ends: the first line keeps its number.
    tail.push(OutputStream::Stdout, b"\n");
    assert_eq!((tail.lines()[0].as_str(), tail.first_line()), ("line 6", 6));
}

#[test]
fn a_long_line_is_cut_with_a_mark_and_the_next_line_is_whole() {
    let long = "x".repeat(OUTPUT_LINE_BYTES_MAX + 10);
    let exact = "y".repeat(OUTPUT_LINE_BYTES_MAX);
    let mut tail = tail_of(&[
        (OutputStream::Stdout, long.as_bytes()),
        (OutputStream::Stdout, b"\nnext\n"),
        (OutputStream::Stdout, exact.as_bytes()),
    ]);
    let kept = format!("{}{CUT_MARK}", "x".repeat(OUTPUT_LINE_BYTES_MAX));
    assert_eq!(tail.lines(), [kept.as_str(), "next", exact.as_str()]);
    // A carriage return ends the cut, as a newline does.
    tail.push(OutputStream::Stdout, b"z\rshort");
    assert_eq!(tail.lines().last().map(String::as_str), Some("short"));
}

#[test]
fn the_cut_never_splits_a_character() {
    // The two bytes of `é` straddle the cap.
    let line = format!("{}é tail\n", "a".repeat(OUTPUT_LINE_BYTES_MAX - 1));
    let tail = tail_of(&[(OutputStream::Stderr, line.as_bytes())]);
    let kept = format!("{}{CUT_MARK}", "a".repeat(OUTPUT_LINE_BYTES_MAX - 1));
    assert_eq!(tail.lines(), [kept]);
}

#[test]
fn the_counts_take_every_finished_crate_line_also_beyond_the_tail() {
    let mut tail = tail_of(&[(
        OutputStream::Stderr,
        // Cargo with colors, after its progress bar; then plain Cargo.
        b"    Building [=> ] 0/3\r\x1b[K\x1b[1m\x1b[32m   Compiling\x1b[0m a v0.1.0\n   Compiling b v0.1.0\n",
    )]);
    assert_eq!((tail.compiled(), tail.checked()), (2, 0));
    // Lines that only mention the word, and an unfinished line, do not count.
    tail.push(
        OutputStream::Stderr,
        b"warning: Compiling twice\n  Compiling\n  Checking\n   Compiling d",
    );
    assert_eq!((tail.compiled(), tail.checked()), (2, 0));
    tail.push(OutputStream::Stderr, b" v0.1.0\n");
    for _ in 0..OUTPUT_LINES_MAX {
        tail.push(OutputStream::Stderr, b"   Compiling e v0.1.0\n");
    }
    let expected = u64::try_from(OUTPUT_LINES_MAX).expect("line count") + 3;
    assert_eq!(tail.compiled(), expected);
}

#[test]
fn a_check_call_counts_its_checking_lines() {
    let tail = tail_of(&[(
        OutputStream::Stderr,
        b"   Compiling proc-macro2 v1.0.0\n\x1b[1m\x1b[32m    Checking\x1b[0m serde v1.0.0\n    Checking app v0.1.0\n    Finished `dev` profile\n",
    )]);
    assert_eq!((tail.compiled(), tail.checked()), (1, 2));
}

/// The colored recording of a build with a progress bar; see the tests of
/// `PlainOutput` for how it was recorded.
const COLORED: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/cargo-colored.stderr"
));

#[test]
fn the_live_progress_line_is_the_last_line_and_gives_the_unit_count() {
    let second_bar = COLORED
        .windows(4)
        .position(|window| window == b"2/5:")
        .expect("the recording draws 2/5");
    let bar_end = second_bar
        + COLORED[second_bar..]
            .iter()
            .position(|&byte| byte == b'\r')
            .expect("the bar ends with a carriage return");
    let mut tail = tail_of(&[(OutputStream::Stderr, &COLORED[..=bar_end])]);
    let last = tail.lines().pop().expect("a line");
    assert!(
        last.starts_with("\u{1b}[1m\u{1b}[96m    Building\u{1b}[0m [==========>"),
        "{last:?}"
    );
    assert_eq!(tail.progress(), Some(BuildProgress { done: 2, total: 5 }));
    assert_eq!(tail.compiled(), 1);

    // `ESC [ K` and the next message replace the bar in place.
    tail.push(OutputStream::Stderr, &COLORED[bar_end + 1..]);
    let lines = tail.lines();
    assert!(
        !lines.iter().any(|line| line.contains("Building")),
        "{lines:?}"
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some(
            "\u{1b}[K\u{1b}[1m\u{1b}[91merror\u{1b}[0m: could not compile `app` (bin \"app\") \
             due to 1 previous error"
        )
    );
    assert_eq!(tail.progress(), Some(BuildProgress { done: 4, total: 5 }));
    assert_eq!(tail.compiled(), 3);
}
