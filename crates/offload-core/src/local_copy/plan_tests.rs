use super::*;
use crate::local_copy::manifest::UnixNanos;

const HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const OTHER: &str = "4f8b42c22dd3729b519ba6f68d2da7cc5b2d606d05daed5ad5128cc03e6c6358";

fn hash(text: &str) -> ContentHash {
    ContentHash::parse(text).expect("hash")
}

fn stamp(size: u64, modified: u64) -> FileStamp {
    FileStamp {
        size,
        modified: UnixNanos::new(modified),
    }
}

/// A manifest file of 5 bytes with the remote time 7 s.
fn file(content: &str) -> ManifestFile {
    ManifestFile::parse(&format!(
        "{content} 5 7 debug/deps/libapp-1111111111111111.rlib"
    ))
    .expect("file line")
}

/// A sibling at `/w/one` that holds `HASH` at two paths, one of them with
/// another size, and a sibling at `/w/two` that holds it once.
fn siblings() -> Vec<WorktreeIndex> {
    let mut one = WorktreeIndex::new("/w/one").expect("absolute");
    let mut two = WorktreeIndex::new("/w/two").expect("absolute");
    let entry = |size| IndexEntry {
        stamp: stamp(size, 9),
        hash: hash(HASH),
    };
    one.insert("target/debug/app".to_owned(), entry(5));
    one.insert("target/debug/broken".to_owned(), entry(6));
    two.insert("target/debug/deps/app".to_owned(), entry(5));
    vec![one, two]
}

/// A known hash with a matching size is copied from every sibling file
/// that holds it, in the order of the siblings; another size is no source.
#[test]
fn a_known_hash_is_copied_from_the_siblings_that_hold_it() {
    let indexes = siblings();
    let sources = SiblingSources::new(&indexes, &HashSet::from([hash(HASH)]));
    let decision = CopyDecision::decide(&file(HASH), None, None, &sources);
    let expected = [
        ("/w/one", "target/debug/app"),
        ("/w/two", "target/debug/deps/app"),
    ]
    .map(|(worktree, path)| SourceFile {
        worktree,
        path,
        stamp: stamp(5, 9),
    });
    assert_eq!(decision, CopyDecision::Copy(expected.to_vec()));
}

#[test]
fn an_unknown_hash_or_an_empty_file_goes_to_rsync() {
    let indexes = siblings();
    let sources = SiblingSources::new(&indexes, &HashSet::from([hash(HASH)]));
    let unknown = CopyDecision::decide(&file(OTHER), None, None, &sources);
    assert_eq!(unknown, CopyDecision::Transfer);
    let empty = ManifestFile::parse(&format!("{HASH} 0 7 debug/app.d")).expect("file line");
    assert_eq!(
        CopyDecision::decide(&empty, None, None, &sources),
        CopyDecision::Transfer
    );
}

/// The destination already holds the file: with the stamp of the manifest,
/// or with the content that its own index records for the stamp it has.
/// A destination file that changed since its entry needs the content.
#[test]
fn a_destination_that_holds_the_content_copies_nothing() {
    let indexes = siblings();
    let sources = SiblingSources::new(&indexes, &HashSet::from([hash(HASH)]));
    let manifest = file(HASH);
    let current = CopyDecision::decide(&manifest, Some(stamp(5, 7_000_000_000)), None, &sources);
    assert_eq!(current, CopyDecision::Current);

    let own = IndexEntry {
        stamp: stamp(5, 3),
        hash: hash(HASH),
    };
    let present = CopyDecision::decide(&manifest, Some(stamp(5, 3)), Some(&own), &sources);
    assert_eq!(present, CopyDecision::Present);
    let changed = CopyDecision::decide(&manifest, Some(stamp(5, 4)), Some(&own), &sources);
    assert!(matches!(changed, CopyDecision::Copy(_)), "{changed:?}");
}
