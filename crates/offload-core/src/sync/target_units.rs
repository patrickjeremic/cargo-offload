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
    collections::BTreeSet,
    fmt::{self, Display, Formatter},
};

/// The folders of a profile folder that sync. Everything else in it stays
/// local: `incremental/`, Cargo's lock files, and other hidden files.
const SYNCED_FOLDERS: [&str; 5] = [
    ".fingerprint",
    "build",
    "deps",
    "examples",
    ".mbx-build-script-shims",
];

/// The hidden file of a profile folder that syncs: mbx finds the remote
/// shims through it.
const SYNCED_HIDDEN_FILE: &str = ".mbx-launcher-root";

/// The folder at the top of a target that holds the output of `cargo doc`.
/// It syncs whole when [`DocFolder::Sync`], without its hidden files, the
/// lock of rustdoc among them, because its pages belong to crates and not
/// to units.
const DOC_FOLDER: &str = "doc";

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
const CACHE_TAG: &str = "CACHEDIR.TAG";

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
/// let old = TargetUnit::parse("debug/.fingerprint/anyhow-de03debe275e1025").expect("unit");
/// assert_eq!(old.fingerprint_dir(), "debug/.fingerprint/anyhow-de03debe275e1025");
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

    /// The fingerprint folder of the unit, relative to the target. Cargo
    /// compares the times of the sources with the times of its files.
    #[must_use]
    pub fn fingerprint_dir(&self) -> String {
        match &self.kind {
            UnitKind::Folder { package, hash } => {
                format!("{}/build/{package}/{hash}/fingerprint", self.profile)
            }
            UnitKind::Hashed { name, hash } => {
                format!("{}/.fingerprint/{name}-{hash}", self.profile)
            }
        }
    }

    /// The rsync rules that keep every file of the unit out of the copy.
    fn push_exclude_rules(&self, rules: &mut String) {
        let profile = &self.profile;
        match &self.kind {
            UnitKind::Folder { package, hash } => {
                push_rule(rules, &format!("- /{profile}/build/{package}/{hash}/"));
            }
            UnitKind::Hashed { name, hash } => {
                push_rule(rules, &format!("- /{profile}/.fingerprint/{name}-{hash}/"));
                for folder in ["deps", "build", "examples"] {
                    push_rule(rules, &format!("- /{profile}/{folder}/*-{hash}"));
                    push_rule(rules, &format!("- /{profile}/{folder}/*-{hash}.*"));
                }
            }
        }
    }
}

/// The rsync filter rules of one copy, in the merge-file syntax that
/// `rsync --filter='. -'` reads from standard input (D-039).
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
/// use offload_core::{DocFolder, ProfileDir, TargetUnit, copy_rules};
///
/// let debug = ProfileDir::parse("debug").expect("profile");
/// let kept = TargetUnit::parse("debug/build/anyhow/de03debe275e1025").expect("unit");
/// let rules = copy_rules(&[debug], &[kept], DocFolder::Keep);
/// assert!(rules.starts_with("- /debug/build/anyhow/de03debe275e1025/\n"));
/// assert!(rules.ends_with("- *\n"));
/// ```
#[must_use]
pub fn copy_rules(profiles: &[ProfileDir], kept: &[TargetUnit], docs: DocFolder) -> String {
    let mut rules = String::new();
    for unit in kept {
        debug_assert!(
            profiles.contains(&unit.profile),
            "the client keeps only units of the profile folders it copies"
        );
        unit.push_exclude_rules(&mut rules);
    }
    let parents: BTreeSet<&str> = profiles.iter().filter_map(ProfileDir::parent).collect();
    for parent in parents {
        push_rule(&mut rules, &format!("+ /{parent}/"));
    }
    for profile in profiles {
        push_rule(&mut rules, &format!("+ /{profile}/"));
        for folder in SYNCED_FOLDERS {
            push_rule(&mut rules, &format!("+ /{profile}/{folder}/***"));
        }
        push_rule(&mut rules, &format!("+ /{profile}/{SYNCED_HIDDEN_FILE}"));
        push_rule(&mut rules, &format!("- /{profile}/.*"));
        push_rule(&mut rules, &format!("- /{profile}/*/"));
        push_rule(&mut rules, &format!("+ /{profile}/*"));
    }
    match docs {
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

fn push_rule(rules: &mut String, rule: &str) {
    rules.push_str(rule);
    rules.push('\n');
}

#[cfg(test)]
#[path = "target_units_tests.rs"]
mod tests;
