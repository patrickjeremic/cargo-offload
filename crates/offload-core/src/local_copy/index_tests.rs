use super::*;

const HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[test]
fn an_index_keeps_paths_with_spaces() {
    let text = format!("{HEADER}\n/home/me/my project\n{HASH} 4 1000 target/debug/out/a b\n");
    let index = WorktreeIndex::parse(&text).expect("valid index");
    assert_eq!(index.worktree(), "/home/me/my project");
    let entry = index.get("target/debug/out/a b").expect("entry");
    assert_eq!(entry.stamp.size, 4);
    assert_eq!(entry.stamp.modified, UnixNanos::new(1000));
    assert_eq!(index.to_text(), text);
}

/// A file of another version or a broken file is no index: the client
/// discards it (no migration).
#[test]
fn a_text_that_does_not_parse_names_its_first_bad_line() {
    for (text, line) in [
        (String::new(), 1),
        ("cargo-offload target index 2\n/w\n".to_owned(), 1),
        (format!("{HEADER}\nrelative/worktree\n"), 2),
        (format!("{HEADER}\n"), 2),
        (format!("{HEADER}\n/w\n{HASH} 4 1000 a\n{HASH} 4 1000\n"), 4),
        (format!("{HEADER}\n/w\n{HASH} 4 1000 ../a\n"), 3),
        (format!("{HEADER}\n/w\n{HASH} -4 1000 a\n"), 3),
        (format!("{HEADER}\n/w\n\n"), 3),
    ] {
        assert_eq!(
            WorktreeIndex::parse(&text),
            Err(IndexError { line }),
            "{text:?}"
        );
    }
}
