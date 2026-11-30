use super::*;

/// Standard error of `cargo build --offline -j1` (Cargo 1.100.0) in a
/// workspace of three crates: a build script that sleeps 1.5 s, so the
/// progress bar shows, a library with an unused variable, and a binary
/// with a type error. Recorded once with `CARGO_TERM_COLOR=always`,
/// `CARGO_TERM_PROGRESS_WHEN=always`, and `CARGO_TERM_PROGRESS_WIDTH=100`
/// after a `cargo clean`.
const COLORED: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/cargo-colored.stderr"
));

/// The same build after a `cargo clean`, with `CARGO_TERM_COLOR=never` and
/// `CARGO_TERM_PROGRESS_WHEN=never`.
const PLAIN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/cargo-plain.stderr"
));

/// Seeds of the chunk sizes, fixed so every run splits the same way.
const SEEDS: [u64; 6] = [1, 2, 3, 42, 1_234_567, 0x5eed_c0de];

fn plain_of(chunks: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Vec<u8> {
    let mut filter = PlainOutput::default();
    let mut plain = Vec::new();
    for chunk in chunks {
        filter.push(chunk.as_ref(), &mut plain);
    }
    filter.finish(&mut plain);
    plain
}

/// Splits `bytes` into chunks of 1 to 64 bytes, sized by a linear
/// congruential generator (Knuth's MMIX constants) from `seed`.
fn chunks_from_seed(bytes: &[u8], seed: u64) -> Vec<&[u8]> {
    let mut state = seed;
    let mut rest = bytes;
    let mut chunks = Vec::new();
    while !rest.is_empty() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let size = usize::try_from(state >> 58).expect("6 bits") + 1;
        let (chunk, tail) = rest.split_at(size.min(rest.len()));
        chunks.push(chunk);
        rest = tail;
    }
    chunks
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn recorded_cargo_output_becomes_its_plain_output() {
    assert!(COLORED.contains(&ESC) && COLORED.contains(&b'\r'));
    assert_eq!(text(&plain_of([COLORED])), text(PLAIN));
    for size in [1, 2, 3, 5, 7, 16, 100, 4096] {
        assert_eq!(
            text(&plain_of(COLORED.chunks(size))),
            text(PLAIN),
            "chunk size {size}"
        );
    }
    for seed in SEEDS {
        assert_eq!(
            text(&plain_of(chunks_from_seed(COLORED, seed))),
            text(PLAIN),
            "seed {seed}"
        );
    }
}

#[test]
fn control_sequences_are_removed() {
    let colored =
        b"\x1b[1m\x1b[92m   Compiling\x1b[0m app\n\x1b[38;5;9mred\x1b[39m \x1b[K\x1b[2Jdone\n";
    assert_eq!(text(&plain_of([colored])), "   Compiling app\nred done\n");
}

#[test]
fn other_escapes_and_commands_are_removed() {
    let colored = b"\x1b]8;;https://x.test\x07link\x1b]8;;\x1b\\ \x1b(Bascii \x1b7saved\n";
    assert_eq!(text(&plain_of([colored])), "link ascii saved\n");
}

#[test]
fn a_broken_sequence_keeps_the_newline() {
    assert_eq!(text(&plain_of([b"a\x1b[1\nb\n".as_slice()])), "a\nb\n");
}

#[test]
fn progress_lines_are_removed() {
    let colored = b"one\n    Building [==> ] 1/3: a\r    Building [====> ] 2/3: b\r\x1b[Ktwo\n    \
                    Building [======>] 2/3: c\r";
    assert_eq!(text(&plain_of([colored])), "one\ntwo\n");
}

#[test]
fn crlf_line_ends_stay() {
    assert_eq!(
        text(&plain_of([b"one\r\ntwo\r".as_slice(), b"\n"])),
        "one\r\ntwo\r\n"
    );
}

#[test]
fn an_unfinished_line_goes_out_at_the_end() {
    assert_eq!(
        text(&plain_of([b"done\nprompt> ".as_slice()])),
        "done\nprompt> "
    );
}

#[test]
fn a_held_line_at_the_limit_goes_out_and_stays() {
    let long = vec![b'x'; PLAIN_LINE_HOLD_MAX];
    let mut filter = PlainOutput::default();
    let mut plain = Vec::new();
    filter.push(&long, &mut plain);
    assert_eq!(
        plain, long,
        "D-053: the line goes out when it reaches the limit"
    );
    filter.push(b"\rnext\n", &mut plain);
    filter.finish(&mut plain);
    assert_eq!(plain, [long.as_slice(), b"\rnext\n"].concat());

    let short = vec![b'x'; PLAIN_LINE_HOLD_MAX - 1];
    assert_eq!(text(&plain_of([short.as_slice(), b"\rnext\n"])), "next\n");
}
