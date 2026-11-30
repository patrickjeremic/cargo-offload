use super::*;

#[derive(Debug, PartialEq, Eq)]
enum Owned {
    Progress(u64),
    Other(String),
}

fn records(chunks: &[&[u8]]) -> Vec<Owned> {
    let mut progress = RsyncProgress::default();
    let mut seen = Vec::new();
    let mut keep = |record: RsyncRecord<'_>| {
        seen.push(match record {
            RsyncRecord::Progress(bytes) => Owned::Progress(bytes),
            RsyncRecord::Other(text) => Owned::Other(String::from_utf8_lossy(text).into_owned()),
        });
    };
    for chunk in chunks {
        progress.push(chunk, &mut keep);
    }
    progress.finish(&mut keep);
    seen
}

#[test]
fn reads_the_bytes_of_each_progress_record_across_chunks() {
    // As rsync 3.5.1 printed it for a 25 MB transfer.
    let output: &[u8] = b"\r         32,768   0%    0.00kB/s    0:00:00  \
        \r     20,000,002  80%  302.26MB/s    0:00:00 (xfr#1, to-chk=1/3)\
        \r     25,000,000 100%  317.47MB/s    0:00:00 (xfr#2, to-chk=0/3)\n";
    let expected = [32_768, 20_000_002, 25_000_000].map(Owned::Progress);
    assert_eq!(records(&[output]), expected);
    let (head, tail) = output.split_at(40);
    assert_eq!(records(&[head, tail]), expected);
}

#[test]
fn other_records_pass_through_and_change_no_count() {
    let seen = records(&[
        b"skipping non-regular file \"x\"\n",
        b"  12,0x4  5%  1MB/s\r",
        b"  99999999999999999999999 1%\r",
        b"  1,000 percent\r",
        b"\xff 1%\r  \r",
        b"  4,096  1%",
    ]);
    assert_eq!(
        seen,
        [
            Owned::Other("skipping non-regular file \"x\"".to_owned()),
            Owned::Other("  12,0x4  5%  1MB/s".to_owned()),
            Owned::Other("  99999999999999999999999 1%".to_owned()),
            Owned::Other("  1,000 percent".to_owned()),
            Owned::Other("\u{fffd} 1%".to_owned()),
            Owned::Progress(4_096),
        ]
    );
}
