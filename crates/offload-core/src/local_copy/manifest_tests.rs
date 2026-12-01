use super::*;

const HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// The path comes last and keeps its spaces; the time keeps its
/// nanoseconds, as `find -printf '%T@'` prints ten digits of the fraction.
#[test]
fn a_file_line_parses_with_a_path_that_holds_spaces() {
    let file = ManifestFile::parse(&format!(
        "{HASH} 12 1796035627.1234567890 debug/build/a/1111/out/my file.txt"
    ))
    .expect("valid line");
    assert_eq!(file.path(), "debug/build/a/1111/out/my file.txt");
    assert_eq!(file.hash().to_string(), HASH);
    assert_eq!(
        file.stamp(),
        FileStamp {
            size: 12,
            modified: UnixNanos::new(1_796_035_627_123_456_789),
        }
    );
}

#[test]
fn invalid_file_lines_are_rejected() {
    for line in [
        format!("{HASH} 12 100"),
        format!("{} 12 100 a", &HASH[1..]),
        format!("{} 12 100 a", HASH.to_uppercase()),
        format!("{HASH} +12 100 a"),
        format!("{HASH} 12 -100 a"),
        format!("{HASH} 12 100 /debug/a"),
        format!("{HASH} 12 100 debug//a"),
        format!("{HASH} 12 100 debug/../a"),
        format!("{HASH} 12 100 ./a"),
        format!("{HASH} 12 100 debug/"),
        format!("{HASH} 12 100 "),
    ] {
        assert_eq!(ManifestFile::parse(&line), None, "{line:?}");
    }
}
