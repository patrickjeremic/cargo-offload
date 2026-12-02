//! The manifest of the target report: the files of the remote target that
//! the copy takes, with their size, file time, and content hash (D-019).

use std::fmt::{self, Display, Formatter};

use crate::sync::{
    CACHE_TAG, DOC_FOLDER, RemoteTime, SYNCED_FOLDERS, SYNCED_HIDDEN_FILE, push_awk,
};

/// Bytes of a SHA-256 digest.
const HASH_LEN: usize = 32;

/// The SHA-256 of the content of a file, as `sha256sum` prints it: 64
/// lowercase hexadecimal digits.
///
/// ```
/// use offload_core::ContentHash;
///
/// let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
/// assert_eq!(ContentHash::parse(empty).map(|hash| hash.to_string()).as_deref(), Some(empty));
/// assert!(ContentHash::parse("E3B0").is_none());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash([u8; HASH_LEN]);

impl ContentHash {
    /// Parses 64 lowercase hexadecimal digits.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        let text = text.as_bytes();
        if text.len() != HASH_LEN * 2 {
            return None;
        }
        let mut bytes = [0; HASH_LEN];
        for (byte, [high, low]) in bytes.iter_mut().zip(text.as_chunks::<2>().0) {
            *byte = (digit(*high)? << 4) | digit(*low)?;
        }
        Some(Self(bytes))
    }
}

impl Display for ContentHash {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// A file time: nanoseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnixNanos(u64);

impl UnixNanos {
    #[inline]
    #[must_use]
    pub const fn new(nanos: u64) -> Self {
        Self(nanos)
    }

    #[inline]
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The size and the modification time of a file: what the quick check of
/// rsync compares, to the nanosecond with `--modify-window=-1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileStamp {
    pub size: u64,
    pub modified: UnixNanos,
}

/// One file of the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestFile {
    path: String,
    stamp: FileStamp,
    hash: ContentHash,
}

impl ManifestFile {
    /// Parses the part of a `file` line after `file `: `<hash> <size>
    /// <time> <path>`, with the time as `find -printf '%T@'` prints it and
    /// the path relative to the target folder, last, so it can hold
    /// spaces.
    pub(crate) fn parse(rest: &str) -> Option<Self> {
        let mut fields = rest.splitn(4, ' ');
        let hash = ContentHash::parse(fields.next()?)?;
        let size = fields.next()?;
        if size.is_empty() || !size.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let modified = RemoteTime::parse(fields.next()?)?.unix_nanos()?;
        let path = fields.next()?;
        if !is_relative_path(path) {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            stamp: FileStamp {
                size: size.parse().ok()?,
                modified,
            },
            hash,
        })
    }

    /// The path, relative to the target folder: plain names joined by
    /// `/`, none of them empty, `.`, or `..`.
    #[inline]
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The size and the remote file time.
    #[inline]
    #[must_use]
    pub const fn stamp(&self) -> FileStamp {
        self.stamp
    }

    #[inline]
    #[must_use]
    pub const fn hash(&self) -> ContentHash {
        self.hash
    }
}

/// Whether `path` is a relative path of plain names: no part is empty,
/// `.`, or `..`, so it stays below the folder it is relative to.
pub(crate) fn is_relative_path(path: &str) -> bool {
    path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// Which files of the target the manifest lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestScope {
    /// The files that changed since the last finished sync: those whose
    /// change time (ctime) is not before the oldest call marker, the rule
    /// of the units. The index of the worktree holds the files of the
    /// earlier syncs.
    Changed,
    /// Every file: the client keeps no index of the worktree yet, or it
    /// discarded one that did not parse.
    All,
    /// No file: a manifest-free report omits the `file` lines and hashes
    /// nothing, while it keeps every other part of the report (D-060).
    None,
}

/// The `find` action of the listing: `<inode> <size> <mtime> <ctime>
/// <path>`, the path relative to the target folder.
const LISTED: &str = r"-printf '%i %s %T@ %C@ %p\n'";

/// The names that the manifest leaves out, with everything below them: a
/// byte outside printable ASCII, among them a newline, which would break
/// the line of the file, and a `\`, which `sha256sum` escapes. With
/// `LC_ALL=C`, the range is a range of bytes. rsync still copies these
/// files.
const UNLISTED: &str = r"-name '*[! -~]*' -o -name '*\\*'";

/// The paths of `$ws/manifest-files` (`F` lines) that need a hash: in the
/// scope, and not in the hash cache (`H` lines) by inode, size, and file
/// time.
const SELECT_AWK: &str = r#"BEGIN { b = key(m) }
$1 == "H" { h[$2 " " $3 " " $4] = 1; next }
{ p = $0; sub(/^F [^ ]+ [^ ]+ [^ ]+ [^ ]+ /, "", p) }
(all || key($5) >= b) && !(($2 " " $3 " " $4) in h) { print p }"#;

/// Joins the hash cache (`H`), the new hashes of `sha256sum` (`N`), and
/// the listing (`F`): it writes the new cache to `cache`, one line for each
/// listed file with a hash, and prints the `file` lines of the scope.
const JOIN_AWK: &str = r#"BEGIN { b = key(m) }
$1 == "H" { h[$2 " " $3 " " $4] = $5; next }
$1 == "N" { p = $0; sub(/^N [0-9a-f]+ [ *]/, "", p); n[p] = $2; next }
{
  p = $0; sub(/^F [^ ]+ [^ ]+ [^ ]+ [^ ]+ /, "", p); k = $2 " " $3 " " $4
  x = (k in h) ? h[k] : ((p in n) ? n[p] : "")
  if (x == "") next
  print k, x > cache
  if (all || key($5) >= b) print "file", x, $3, $4, p
}"#;

/// Prints the `file` lines of the manifest of the target `$t` (see
/// `docs/transport.md`, section "Target report"): each regular file that
/// the copy takes, by the same folders as [`CopySet`](crate::CopySet),
/// with its SHA-256, size, and file time, in `scope`. Changed counts from
/// the oldest call marker, whose file time is `$om`.
///
/// The hash cache `$ws/hashes` holds `<inode> <size> <mtime> <hash>` for
/// each file of the last listing, so only new or changed files are hashed.
/// Each listing rewrites it with the files that it found: it grows with
/// the number of files of the target, not with the calls. The files are
/// those of the copy, whatever `doc/` does in this call; the client drops
/// what the copy does not take. A failed step prints fewer lines and does
/// not fail the report: rsync copies a file without a line. A scope of
/// [`ManifestScope::None`] prints nothing, so a manifest-free report lists
/// and hashes no file (D-060).
pub(crate) fn push_manifest(text: &mut String, scope: ManifestScope) {
    let all = match scope {
        ManifestScope::None => return,
        ManifestScope::Changed => "awk -v all=0",
        ManifestScope::All => "awk -v all=1",
    };
    text.push_str("  (\n    cd -- \"$t\" || exit 0\n    LC_ALL=C\n    export LC_ALL\n");
    push_listing(text);

    text.push_str(
        "    { sed 's/^/H /' \"$ws/hashes\" 2>/dev/null; sed 's/^/F /' \"$ws/manifest-files\"; } |\n      ",
    );
    push_scoped_awk(text, all, "", SELECT_AWK);
    text.push_str(
        " |\n      xargs -r -d '\\n' sha256sum -- 2>/dev/null >\"$ws/manifest-hashes\"\n",
    );

    text.push_str(
        "    : >\"$ws/hashes.new\"\n    \
         { sed 's/^/H /' \"$ws/hashes\" 2>/dev/null; sed 's/^/N /' \"$ws/manifest-hashes\"; \
         sed 's/^/F /' \"$ws/manifest-files\"; } |\n      ",
    );
    push_scoped_awk(text, all, " -v cache=\"$ws/hashes.new\"", JOIN_AWK);
    text.push_str(
        "\n    mv -f -- \"$ws/hashes.new\" \"$ws/hashes\"\n    \
         rm -f -- \"$ws/manifest-files\" \"$ws/manifest-hashes\"\n  )\n",
    );
}

/// `awk` with `program`, the `all` variable of the manifest scope, the
/// file time `m` of the oldest call marker, and the variables `vars`.
fn push_scoped_awk(text: &mut String, all: &str, vars: &str, program: &str) {
    text.push_str(all);
    text.push_str(" -v m=\"$om\"");
    text.push_str(vars);
    text.push(' ');
    push_awk(text, program);
}

/// Writes `<inode> <size> <mtime> <ctime> <path>` of each regular file of
/// the copy below the current folder, the target, to
/// `$ws/manifest-files`: in each profile folder its synced folders, its
/// files that are not hidden, and `.mbx-launcher-root`; at the top
/// `CACHEDIR.TAG` and `doc/` without its hidden entries.
fn push_listing(text: &mut String) {
    let find = |text: &mut String, args: &str| {
        text.push_str(args);
        text.push(' ');
        text.push_str(LISTED);
        text.push('\n');
    };
    text.push_str(
        "    {\n      for f in */.cargo-lock */*/.cargo-lock; do\n        \
         [ -f \"$f\" ] || continue\n        \
         p=${f%/.cargo-lock}\n        \
         for d in ",
    );
    text.push_str(&SYNCED_FOLDERS.join(" "));
    text.push_str("; do\n          ");
    find(
        text,
        &format!("[ ! -d \"$p/$d\" ] || find \"$p/$d\" \\( {UNLISTED} \\) -prune -o -type f"),
    );
    text.push_str("        done\n        ");
    find(
        text,
        &format!(
            "find \"$p\" -mindepth 1 -maxdepth 1 \\( {UNLISTED} \\) -prune -o -type f \
             \\( -name {SYNCED_HIDDEN_FILE} -o ! -name '.*' \\)"
        ),
    );
    text.push_str("      done\n      ");
    find(
        text,
        &format!("[ ! -f {CACHE_TAG} ] || find {CACHE_TAG} -type f"),
    );
    text.push_str("      ");
    find(
        text,
        &format!(
            "[ ! -d {DOC_FOLDER} ] || find {DOC_FOLDER} -mindepth 1 \\( -path '{DOC_FOLDER}/.*' \
             -o {UNLISTED} \\) -prune -o -type f"
        ),
    );
    text.push_str("    } 2>/dev/null >\"$ws/manifest-files\"\n");
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
