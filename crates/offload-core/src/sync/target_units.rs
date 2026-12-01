//! The profile folders and Cargo units of a target, and the rsync filter
//! rules of the copy from the remote target into the local target
//! (`docs/target-sync.md`, sections "What syncs" and "Timestamps").
//!
//! Cargo writes a target in one of two layouts:
//!
//! - Build-dir layout (Cargo 1.100 and later): each unit has one folder
//!   `<profile>/build/<package>/<hash>/` with `fingerprint/`, `out/`, and
//!   `run/`.
//! - Older layout: the fingerprint of a unit is `<profile>/.fingerprint/
//!   <name>-<hash>/`, and its outputs are the files and folders named
//!   `*-<hash>` in `deps/`, `build/`, and `examples/`.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::{self, Display, Formatter},
};

/// The folders of a profile folder that sync. Everything else in it stays
/// local: `incremental/`, Cargo's lock files, and other hidden files. The
/// remote mbx pins its binary in `.mbx-build-script-shims/` for the
/// build-script launchers of any target, also a plain one (D-045), and a
/// synced launcher runs that binary.
pub(crate) const SYNCED_FOLDERS: [&str; 5] = [
    ".fingerprint",
    "build",
    "deps",
    "examples",
    ".mbx-build-script-shims",
];

/// The hidden file of a profile folder that syncs: it names the profile
/// that the launchers name, so local mbx points the synced launchers at
/// its own profile when that differs.
pub(crate) const SYNCED_HIDDEN_FILE: &str = ".mbx-launcher-root";

/// The folder at the top of a target that holds the output of `cargo doc`.
/// It syncs whole when [`DocFolder::Sync`], without its hidden files, the
/// lock of rustdoc among them, because its pages belong to crates and not
/// to units.
pub(crate) const DOC_FOLDER: &str = "doc";

/// Whether a copy takes the `doc/` folder of the target (D-040).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocFolder {
    /// A call since the last finished sync wrote a doc unit: `doc/` syncs.
    Sync,
    /// No such call wrote a doc unit: the local `doc/` stays as it is, so
    /// a remote call without docs never replaces newer local pages.
    Keep,
}

/// The file that Cargo writes at the top of every target folder, after the
/// Cache Directory Tagging Specification. It syncs, so the local folder is
/// marked as a target folder as well, and the snapshot leaves it out.
pub(crate) const CACHE_TAG: &str = "CACHEDIR.TAG";

/// Whether `part` is a name that Cargo gives a folder or file of a target:
/// ASCII letters, digits, `.`, `_`, `-`, and `+`, not starting with `.`.
/// Such a name is never `.` or `..`, holds no `/`, and is no rsync
/// wildcard.
fn is_name(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('.')
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

/// Whether `part` is a unit hash: lowercase hexadecimal digits.
fn is_hash(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A profile folder of a target, relative to the target: `<profile>`,
/// `<triple>/<profile>`, or the mbx check lane `check/<profile>`.
///
/// ```
/// use offload_core::ProfileDir;
///
/// assert!(ProfileDir::parse("check/debug").is_some());
/// assert!(ProfileDir::parse("../debug").is_none());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProfileDir(String);

impl ProfileDir {
    /// Checks a profile folder: one or two names of a target joined by `/`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let parts: Vec<&str> = text.split('/').collect();
        let valid = (1..=2).contains(&parts.len()) && parts.iter().all(|part| is_name(part));
        valid.then(|| Self(text.to_owned()))
    }

    /// The folder, relative to the target.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The folder that holds a nested profile folder: `check` or a target
    /// triple.
    fn parent(&self) -> Option<&str> {
        self.0.split_once('/').map(|(parent, _)| parent)
    }
}

impl Display for ProfileDir {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One Cargo unit of a profile folder: its fingerprint and its outputs.
///
/// ```
/// use offload_core::TargetUnit;
///
/// let unit = TargetUnit::parse("debug/build/anyhow/de03debe275e1025").expect("unit");
/// assert_eq!(unit.fingerprint_dir(), "debug/build/anyhow/de03debe275e1025/fingerprint");
/// assert_eq!(unit.folder(), "debug/build/anyhow/de03debe275e1025");
/// assert_eq!(unit.output_hash(), None);
/// let old = TargetUnit::parse("debug/.fingerprint/anyhow-de03debe275e1025").expect("unit");
/// assert_eq!(old.fingerprint_dir(), "debug/.fingerprint/anyhow-de03debe275e1025");
/// assert_eq!(old.output_hash(), Some("de03debe275e1025"));
/// assert_eq!(old.package(), "anyhow");
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TargetUnit {
    profile: ProfileDir,
    kind: UnitKind,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum UnitKind {
    /// `build/<package>/<hash>/`, the build-dir layout.
    Folder { package: String, hash: String },
    /// `.fingerprint/<name>-<hash>/` and the outputs named `*-<hash>`, the
    /// older layout.
    Hashed { name: String, hash: String },
}

impl TargetUnit {
    /// Parses the folder of a unit, relative to the target:
    /// `<profile>/build/<package>/<hash>` or
    /// `<profile>/.fingerprint/<name>-<hash>`.
    #[must_use]
    pub fn parse(path: &str) -> Option<Self> {
        let parts: Vec<&str> = path.split('/').collect();
        let profile_of = |len: usize| ProfileDir::parse(&parts[..len].join("/"));
        match parts.as_slice() {
            [.., "build", package, hash] if is_name(package) && is_hash(hash) => Some(Self {
                profile: profile_of(parts.len() - 3)?,
                kind: UnitKind::Folder {
                    package: (*package).to_owned(),
                    hash: (*hash).to_owned(),
                },
            }),
            [.., ".fingerprint", unit] if is_name(unit) => {
                let (name, hash) = unit.rsplit_once('-')?;
                if name.is_empty() || !is_hash(hash) {
                    return None;
                }
                Some(Self {
                    profile: profile_of(parts.len() - 2)?,
                    kind: UnitKind::Hashed {
                        name: name.to_owned(),
                        hash: hash.to_owned(),
                    },
                })
            }
            _ => None,
        }
    }

    /// The profile folder of the unit.
    #[inline]
    #[must_use]
    pub const fn profile(&self) -> &ProfileDir {
        &self.profile
    }

    /// The package of the unit: Cargo names the unit folders after it in
    /// both layouts.
    #[must_use]
    pub fn package(&self) -> &str {
        match &self.kind {
            UnitKind::Folder { package, .. } => package,
            UnitKind::Hashed { name, .. } => name,
        }
    }

    /// The folder of the unit, relative to the target. Every file below it
    /// belongs to the unit: `<profile>/build/<package>/<hash>` in the
    /// build-dir layout, the fingerprint folder in the older layout, whose
    /// other files carry [`TargetUnit::output_hash`].
    #[must_use]
    pub fn folder(&self) -> String {
        match &self.kind {
            UnitKind::Folder { package, hash } => {
                format!("{}/build/{package}/{hash}", self.profile)
            }
            UnitKind::Hashed { name, hash } => {
                format!("{}/.fingerprint/{name}-{hash}", self.profile)
            }
        }
    }

    /// The fingerprint folder of the unit, relative to the target. Cargo
    /// compares the times of the sources with the times of its files.
    #[must_use]
    pub fn fingerprint_dir(&self) -> String {
        match &self.kind {
            UnitKind::Folder { .. } => format!("{}/fingerprint", self.folder()),
            UnitKind::Hashed { .. } => self.folder(),
        }
    }

    /// The hash that names the outputs of the unit in the
    /// [`HASHED_OUTPUT_FOLDERS`] of its profile folder, in the older layout.
    /// None in the build-dir layout, where every output lies in
    /// [`TargetUnit::folder`].
    #[must_use]
    pub fn output_hash(&self) -> Option<&str> {
        match &self.kind {
            UnitKind::Folder { .. } => None,
            UnitKind::Hashed { hash, .. } => Some(hash),
        }
    }

    /// The rsync rules that keep every file of the unit out of the copy.
    fn push_exclude_rules(&self, rules: &mut String) {
        push_rule(rules, &format!("- /{}/", self.folder()));
        if let Some(hash) = self.output_hash() {
            let profile = &self.profile;
            for folder in HASHED_OUTPUT_FOLDERS {
                for pattern in hashed_output_patterns(hash) {
                    push_rule(rules, &format!("- /{profile}/{folder}/{pattern}"));
                }
            }
        }
    }
}

/// The folders of a profile folder that hold the outputs of the units in
/// the older layout, as files and folders named `*-<hash>` or
/// `*-<hash>.*` after the unit.
pub const HASHED_OUTPUT_FOLDERS: [&str; 3] = ["deps", "build", "examples"];

/// The name patterns of the outputs of the unit with `hash` in the
/// [`HASHED_OUTPUT_FOLDERS`], in the glob syntax that rsync and `find
/// -name` share.
fn hashed_output_patterns(hash: &str) -> [String; 2] {
    [format!("*-{hash}"), format!("*-{hash}.*")]
}

/// An `awk` program that groups the fingerprint files of a profile folder
/// into units (D-039, D-043). Its input lines:
///
/// - `M <T>`: a call marker that exists.
/// - `S <T> <unit>`: an entry of `settled-units`: the script set every file
///   of `<unit>` to the time T of the call `<T>`. The last entry of a unit
///   counts.
/// - `F <ctime> <mtime> <path>`: a fingerprint file with its change time
///   and its modification time, as `find -printf '%C@ %T@'` prints them.
///
/// It keeps the files whose ctime is not before the file time `m` of a
/// marker. A unit is new when it has no entry, or when the modification
/// time of one of its kept files is no longer the T of its entry: Cargo
/// wrote it again, with a time of the remote clock. A unit whose kept files
/// all still hold the T of its entry belongs to the call of that entry,
/// whatever its ctime. With `mode=settle`, it prints each new unit as
/// `<unit> <profile> <hash>`, the last two only in the older layout. With
/// `mode=report`, it prints the report lines of each new unit, one for each
/// kept file with its ctime, and `settled <unit> <T>` or `settled-doc <unit>
/// <T>` for each other unit whose call still has its marker.
///
/// A fingerprint file whose name starts with `doc-` marks a doc unit: Cargo
/// names the files of a unit `<flavor><kind>-<target>` with the flavor
/// `doc-` for `cargo doc`, in both layouts
/// (`CompilationFiles::fingerprint_file_path` in Cargo 1.97, seen with
/// Cargo 1.97 as `debug/.fingerprint/dl-<hash>/doc-lib-dl` and with Cargo
/// 1.100 as `debug/build/dl/<hash>/fingerprint/doc-lib-dl`).
///
/// Times are compared with [`AWK_TIME_KEY`].
const UNITS_AWK: &str = r#"function nanos(t, n) { parts(t); n = sec frac; sub(/^0+/, "", n); return n == "" ? "0" : n }
BEGIN { b = key(m) }
$1 == "M" { marker[$2] = 1; next }
$1 == "S" { rec[$3] = $2; next }
$1 != "F" || key($2) < b { next }
{
  u = $4; name = u; sub(/.*\//, "", name); h = ""; o = ""
  if (u ~ /\/build\/[^\/]+\/[^\/]+\/fingerprint\/[^\/]+$/) sub(/\/fingerprint\/[^\/]+$/, "", u)
  else if (u ~ /\/\.fingerprint\/[^\/]+-[0-9a-f]+\/[^\/]+$/) { sub(/\/[^\/]+$/, "", u); h = u; sub(/.*-/, "", h); o = u; sub(/\/\.fingerprint\/[^\/]+$/, "", o) }
  else next
  if (!(u in seen)) { seen[u] = 1; units[++count] = u; hash[u] = h; profile[u] = o }
  if (!(u in rec) || nanos($3) != rec[u]) fresh[u] = 1
  doc_file = name ~ /^doc-/
  if (doc_file) doc[u] = 1
  lines[u] = lines[u] (doc_file ? "doc" : "unit") " " u " " $2 "\n"
}
END {
  for (i = 1; i <= count; i++) {
    u = units[i]
    if (mode == "settle") { if (u in fresh) print u, profile[u], hash[u] }
    else if (u in fresh) printf "%s", lines[u]
    else if (rec[u] in marker) print (u in doc ? "settled-doc" : "settled"), u, rec[u]
  }
}"#;

/// The `awk` functions that compare remote file times as `find -printf
/// '%T@'` prints them: `key(t)` is text of fixed width, seconds and then
/// nine digits of the fraction, so two keys compare as the times do. A
/// number of `awk` holds only about 16 digits.
pub(crate) const AWK_TIME_KEY: &str = r#"
function parts(t, i) { i = index(t, "."); sec = i ? substr(t, 1, i - 1) : t; frac = substr((i ? substr(t, i + 1) : "") "000000000", 1, 9) }
function key(t) { parts(t); return sprintf("%20s", sec) frac }
"#;

/// Pushes the `awk` program `program` after [`AWK_TIME_KEY`], quoted for
/// the shell. Neither holds a `'`.
pub(crate) fn push_awk(text: &mut String, program: &str) {
    text.push('\'');
    text.push_str(AWK_TIME_KEY);
    text.push_str(program);
    text.push('\'');
}

/// The lines `S <T> <unit>` of `$ws/settled-units` and `F <ctime> <mtime>
/// <path>` of the fingerprint files of the profile folder `$p`, for
/// [`UNITS_AWK`]. It runs in the target folder.
const UNIT_LISTING: &str = "sed 's/^/S /' \"$ws/settled-units\" 2>/dev/null\n\
     find \"$p/build\" \"$p/.fingerprint\" -mindepth 2 -maxdepth 4 -type f \
     -printf 'F %C@ %T@ %p\\n' 2>/dev/null\n";

/// The shell function `settle_units <marker> <target>`, which gives every
/// file of each unit that the call of the marker wrote the local time T of
/// that call on the remote host (D-039, D-043), and records each such unit
/// with T in `$ws/settled-units`. It uses the variables `ws` and `calls`.
///
/// The units of the call are the new units of [`UNITS_AWK`] for the file
/// time of the marker. T comes from the marker file, in the form of `touch
/// -d`. The files of a unit are the same as on the client: every file
/// below `build/<package>/<hash>/` in the build-dir layout; in the older
/// layout every file below `.fingerprint/<name>-<hash>/` and every file
/// below the entries of the [`HASHED_OUTPUT_FOLDERS`] whose names match
/// [`hashed_output_patterns`]. Setting the times moves the ctime of the
/// files to now; the record keeps them with their call, so no order of the
/// clock between these writes and any marker matters. A marker without a
/// time, from a call before this rule, sets nothing. The record keeps the
/// last entry of each unit, so it holds at most one line for each unit of
/// the target.
///
/// The paths of the units are relative to `<target>` and consist of names
/// that Cargo gives (see `is_name`), so `xargs` reads them as they are.
pub(crate) fn push_settle_function(text: &mut String) {
    let folders = HASHED_OUTPUT_FOLDERS.join(" ");
    let [ends_with_hash, hash_then_dot] = hashed_output_patterns("$h");
    text.push_str(
        "settle_units() {\n  \
         s=$(cat -- \"$calls/$1\")\n  \
         [ -n \"$s\" ] || return 0\n  \
         m=$(find \"$calls/$1\" -prune -printf '%T@')\n  \
         for f in \"$2\"/*/.cargo-lock \"$2\"/*/*/.cargo-lock; do\n    \
         [ -f \"$f\" ] || continue\n    \
         p=${f%/.cargo-lock}\n    \
         p=${p#\"$2\"/}\n    \
         (\n      \
         cd -- \"$2\" || exit 1\n      \
         {\n",
    );
    text.push_str(UNIT_LISTING);
    text.push_str("} | awk -v mode=settle -v m=\"$m\" ");
    push_awk(text, UNITS_AWK);
    text.push_str(
        " >\"$ws/settle-units\"\n      \
         while read -r u o h; do\n        \
         printf '%s\\n' \"$u\"\n        \
         [ -n \"$h\" ] || continue\n        \
         for d in ",
    );
    text.push_str(&folders);
    text.push_str(
        "; do\n          \
         [ ! -d \"$o/$d\" ] || find \"$o/$d\" -mindepth 1 -maxdepth 1 \\( -name \"",
    );
    text.push_str(&ends_with_hash);
    text.push_str("\" -o -name \"");
    text.push_str(&hash_then_dot);
    text.push_str(
        "\" \\) -print\n        \
         done\n      \
         done <\"$ws/settle-units\" |\n        \
         xargs sh -c '[ \"$#\" -eq 0 ] || exec find \"$@\" -type f -exec touch -c -m -d \"$0\" {} +' \"$s\"\n      \
         awk -v t=\"$1\" '{ print t, $1 }' \"$ws/settle-units\" >>\"$ws/settled-units\"\n    \
         ) || return 1\n  \
         done\n  \
         rm -f -- \"$ws/settle-units\"\n  \
         [ ! -f \"$ws/settled-units\" ] || \
         { awk '{ last[$2] = $1 } END { for (u in last) print last[u], u }' \"$ws/settled-units\" \
         >\"$ws/settled-units.new\" && mv -f -- \"$ws/settled-units.new\" \"$ws/settled-units\"; }\n\
         }\n",
    );
}

/// The report lines of the units of the profile folder `$p` of the target
/// `$t` since the oldest marker, whose file time is `$om` (see
/// [`UNITS_AWK`]). It runs in the script shell.
pub(crate) fn push_report_units(text: &mut String) {
    text.push_str(
        "    (\n      cd -- \"$t\" && {\n        \
         for n in \"$calls\"/*; do printf 'M %s\\n' \"${n##*/}\"; done\n",
    );
    text.push_str(UNIT_LISTING);
    text.push_str("} | awk -v mode=report -v m=\"$om\" ");
    push_awk(text, UNITS_AWK);
    text.push_str("\n    )\n");
}

/// The unit hashes that the name of an entry in a
/// [`HASHED_OUTPUT_FOLDERS`] folder can carry: the part after each `-`, up
/// to the next `.` or the end. A name belongs to the unit with the hash
/// [`TargetUnit::output_hash`] exactly when one of them is that hash, as
/// the rsync patterns `*-<hash>` and `*-<hash>.*` of the copy match it.
///
/// ```
/// use offload_core::output_name_hashes;
///
/// let hashes: Vec<&str> = output_name_hashes("libapp-de03debe275e1025.rlib").collect();
/// assert_eq!(hashes, ["de03debe275e1025"]);
/// ```
pub fn output_name_hashes(name: &str) -> impl Iterator<Item = &str> {
    name.match_indices('-').map(|(index, _)| {
        let rest = &name[index + 1..];
        rest.split('.').next().unwrap_or(rest)
    })
}

/// The files of one copy from the remote target into the local target
/// (D-039, D-040): the rsync filter rules of the copy, and the same
/// decision for one path, which the local copy from sibling worktrees
/// takes (D-019).
///
/// - `kept`: the units that stay as they are locally. Their rules come
///   first, so they win over the includes.
/// - Each profile folder of `profiles` syncs its folders of
///   [`SYNCED_FOLDERS`], `.mbx-launcher-root`, and its files that are not
///   hidden: the uplifted outputs. Its other folders and hidden files stay
///   out, which keeps `incremental/` and the lock files local.
/// - At the top of the target, `CACHEDIR.TAG` syncs, and `doc/` without its
///   hidden files when `docs` is [`DocFolder::Sync`].
/// - Everything else in the target stays out, and out of `--delete` too.
///
/// ```
/// use offload_core::{CopySet, DocFolder, ProfileDir, TargetUnit};
///
/// let profiles = [ProfileDir::parse("debug").expect("profile")];
/// let kept = [TargetUnit::parse("debug/build/anyhow/de03debe275e1025").expect("unit")];
/// let copy = CopySet::new(&profiles, &kept, DocFolder::Keep);
/// assert!(copy.rules().starts_with("- /debug/build/anyhow/de03debe275e1025/\n"));
/// assert!(copy.rules().ends_with("- *\n"));
/// assert!(copy.includes("debug/deps/libapp-1111111111111111.rlib"));
/// assert!(!copy.includes("debug/build/anyhow/de03debe275e1025/out/lib.rs"));
/// assert!(!copy.includes("debug/incremental/app/query"));
/// ```
#[derive(Debug)]
pub struct CopySet<'a> {
    profiles: &'a [ProfileDir],
    kept: &'a [TargetUnit],
    docs: DocFolder,
    /// The folders of the kept units, relative to the target.
    kept_folders: HashSet<String>,
    /// The output hashes of the kept units of the older layout, for each
    /// profile folder.
    kept_hashes: HashMap<&'a ProfileDir, HashSet<&'a str>>,
}

impl<'a> CopySet<'a> {
    /// The copy of `profiles` that keeps the local units `kept` and syncs
    /// `doc/` as `docs` says.
    #[must_use]
    pub fn new(profiles: &'a [ProfileDir], kept: &'a [TargetUnit], docs: DocFolder) -> Self {
        let mut kept_hashes: HashMap<&ProfileDir, HashSet<&str>> = HashMap::new();
        for unit in kept {
            debug_assert!(
                profiles.contains(&unit.profile),
                "the client keeps only units of the profile folders it copies"
            );
            if let Some(hash) = unit.output_hash() {
                kept_hashes.entry(&unit.profile).or_default().insert(hash);
            }
        }
        Self {
            profiles,
            kept,
            docs,
            kept_folders: kept.iter().map(TargetUnit::folder).collect(),
            kept_hashes,
        }
    }

    /// The rsync filter rules, in the merge-file syntax that `rsync
    /// --filter='. -'` reads from standard input.
    #[must_use]
    pub fn rules(&self) -> String {
        let mut rules = String::new();
        for unit in self.kept {
            unit.push_exclude_rules(&mut rules);
        }
        let parents: BTreeSet<&str> = self
            .profiles
            .iter()
            .filter_map(ProfileDir::parent)
            .collect();
        for parent in parents {
            push_rule(&mut rules, &format!("+ /{parent}/"));
        }
        for profile in self.profiles {
            push_rule(&mut rules, &format!("+ /{profile}/"));
            for folder in SYNCED_FOLDERS {
                push_rule(&mut rules, &format!("+ /{profile}/{folder}/***"));
            }
            push_rule(&mut rules, &format!("+ /{profile}/{SYNCED_HIDDEN_FILE}"));
            push_rule(&mut rules, &format!("- /{profile}/.*"));
            push_rule(&mut rules, &format!("- /{profile}/*/"));
            push_rule(&mut rules, &format!("+ /{profile}/*"));
        }
        match self.docs {
            DocFolder::Sync => {
                push_rule(&mut rules, &format!("- /{DOC_FOLDER}/.*"));
                push_rule(&mut rules, &format!("+ /{DOC_FOLDER}/***"));
            }
            DocFolder::Keep => {}
        }
        push_rule(&mut rules, &format!("+ /{CACHE_TAG}"));
        push_rule(&mut rules, "- *");
        rules
    }

    /// Whether the copy takes the file at `path`, relative to the target,
    /// as the [`rules`](Self::rules) decide it for a file: the rules of
    /// the kept units first, then the first rule that matches.
    #[must_use]
    pub fn includes(&self, path: &str) -> bool {
        let in_kept_folder = path
            .match_indices('/')
            .any(|(end, _)| self.kept_folders.contains(&path[..end]));
        if in_kept_folder {
            return false;
        }
        for profile in self.profiles {
            let Some(rest) = path
                .strip_prefix(profile.as_str())
                .and_then(|rest| rest.strip_prefix('/'))
            else {
                continue;
            };
            let Some((folder, below)) = rest.split_once('/') else {
                return SYNCED_FOLDERS.contains(&rest)
                    || rest == SYNCED_HIDDEN_FILE
                    || !rest.starts_with('.');
            };
            if !SYNCED_FOLDERS.contains(&folder) {
                return false;
            }
            let entry = below.split('/').next().unwrap_or(below);
            let kept_output = HASHED_OUTPUT_FOLDERS.contains(&folder)
                && self.kept_hashes.get(profile).is_some_and(|hashes| {
                    output_name_hashes(entry).any(|hash| hashes.contains(hash))
                });
            return !kept_output;
        }
        match path.split_once('/') {
            Some((DOC_FOLDER, below)) => self.docs == DocFolder::Sync && !below.starts_with('.'),
            Some(_) => false,
            None => path == CACHE_TAG,
        }
    }
}

fn push_rule(rules: &mut String, rule: &str) {
    rules.push_str(rule);
    rules.push('\n');
}

#[cfg(test)]
#[path = "target_units_tests.rs"]
mod tests;
