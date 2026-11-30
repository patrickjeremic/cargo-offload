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
fn the_tail_keeps_the_last_lines_only() {
    let mut tail = OutputTail::default();
    for index in 0..OUTPUT_LINES_MAX + 5 {
        tail.push(OutputStream::Stdout, format!("line {index}\n").as_bytes());
    }
    let lines = tail.lines();
    assert_eq!(lines.len(), OUTPUT_LINES_MAX);
    assert_eq!(lines[0], "line 5");
    tail.push(OutputStream::Stdout, b"open");
    let lines = tail.lines();
    assert_eq!(lines.len(), OUTPUT_LINES_MAX);
    assert_eq!(lines[0], "line 6");
    assert_eq!(lines[OUTPUT_LINES_MAX - 1], "open");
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
