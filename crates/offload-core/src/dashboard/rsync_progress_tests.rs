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

/// Recorded on 2026-11-30 from `rsync -a --info=progress2` of a 3,000,000
/// and a 5,000 byte file, with rsync 3.4.1 and 3.5.2.
const RSYNC_3_4: &[u8] = b"\r         32,768   1%    0.00kB/s    0:00:00  \
    \r      3,000,000  99%   43.53MB/s    0:00:00 (xfr#1, to-chk=1/3)\
    \r      3,005,000 100%   43.61MB/s    0:00:00 (xfr#2, to-chk=0/3)\
    \r      3,005,000 100%   42.95MB/s    0:00:00 (xfr#2, to-chk=0/3)\n";
const RSYNC_3_5: &[u8] = b"\r         32,768B   1%       0B/s    0:00:00  \
    \r      3,000,000B  99%   67.4MB/s    0:00:00 (xfr#1, to-chk=1/3)\
    \r      3,005,000B 100%   66.0MB/s    0:00:00 (xfr#2, to-chk=0/3)\
    \r      3,005,000B 100%   66.0MB/s    0:00:00 (xfr#2, to-chk=0/3)\n";

#[test]
fn reads_the_bytes_of_both_rsync_formats_across_chunks() {
    let expected = [32_768, 3_000_000, 3_005_000, 3_005_000].map(Owned::Progress);
    for output in [RSYNC_3_4, RSYNC_3_5] {
        assert_eq!(records(&[output]), expected);
        for split in 1..output.len() {
            let (head, tail) = output.split_at(split);
            assert_eq!(records(&[head, tail]), expected, "split at {split}");
        }
    }
}

#[test]
fn progress_drawings_that_cannot_be_read_never_reach_the_output() {
    let seen = records(&[
        b"skipping non-regular file \"x\"\n",
        b"  12,0x4  5%  1MB/s\r",
        b"  99999999999999999999999 1%\r",
        b"  1,000 percent\r",
        b"\xff 1%\r  \r",
        b"  3,005,000KiB 100%   66.0MB/s    0:00:00 (xfr#2, to-chk=0/3)\n",
        b"  12 files to consider\n",
        b"  4,096B  1%",
    ]);
    assert_eq!(
        seen,
        [
            Owned::Other("skipping non-regular file \"x\"".to_owned()),
            Owned::Other("  12 files to consider".to_owned()),
            Owned::Progress(4_096),
        ]
    );
}
