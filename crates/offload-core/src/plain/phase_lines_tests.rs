use super::*;

fn phases(chunks: &[&[u8]]) -> Vec<Phase> {
    let mut lines = PhaseLines::default();
    let mut found = Vec::new();
    for chunk in chunks {
        lines.push(chunk, |phase| found.push(phase));
    }
    found
}

#[test]
fn whole_phase_lines_give_their_phases_across_chunks() {
    let stream =
        format!("info: downloading\n{RUSTUP_PHASE_LINE}\nwarning: x\n{TOOLCHAIN_PHASE_LINE}\n");
    let bytes = stream.as_bytes();
    let expected = [Phase::Rustup, Phase::Toolchain];
    assert_eq!(phases(&[bytes]), expected);
    for split in 1..bytes.len() {
        let (head, tail) = bytes.split_at(split);
        assert_eq!(phases(&[head, tail]), expected, "split at {split}");
    }
}

#[test]
fn other_lines_and_longer_lines_give_no_phase() {
    let longer = format!("{RUSTUP_PHASE_LINE} now\n");
    let prefixed = format!("x{TOOLCHAIN_PHASE_LINE}\n");
    let long = "x".repeat(4 * LINE_MAX);
    for stream in [
        longer.as_str(),
        prefixed.as_str(),
        &format!("{RUSTUP_PHASE_LINE}\r\n"),
        &format!("{long}{RUSTUP_PHASE_LINE}\n"),
        RUSTUP_PHASE_LINE,
    ] {
        assert!(phases(&[stream.as_bytes()]).is_empty(), "{stream:?}");
    }
    // After a long line, the next line counts again.
    assert_eq!(
        phases(&[long.as_bytes(), b"\n", RUSTUP_PHASE_LINE.as_bytes(), b"\n"]),
        [Phase::Rustup]
    );
}
