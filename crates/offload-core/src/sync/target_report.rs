//! The target report of a Cargo call (`docs/transport.md`, section "Target
//! report"): after Cargo exits, the remote script appends the state of the
//! remote target to standard output, behind a marker that holds a random
//! value of the client. The client strips it from the output of Cargo.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    str,
};

use super::{
    call_times::{CallMarker, CallTime, RemoteTime, WrittenUnit, unit_call_times},
    file_times::touch_stamp,
    target_args::TargetArgs,
    target_units::{DocFolder, ProfileDir, TargetUnit, push_report_units, push_settle_function},
};
use crate::{
    PathMethod, ScriptCommand, ShellWord,
    local_copy::{ManifestFile, ManifestScope, push_manifest},
};

/// Bytes of the random value in a [`ReportMarker`].
pub const MARKER_NONCE_LEN: usize = 16;

/// The first bytes of the target report: an ASCII record separator, a fixed
/// text, the random value of the call in hexadecimal, and a newline. The
/// random value keeps output of Cargo that copies the fixed text, for
/// example a test of this tool, from looking like a report.
///
/// ```
/// use offload_core::ReportMarker;
///
/// let marker = ReportMarker::new([0xab; 16]);
/// assert!(marker.as_bytes().starts_with(b"\x1ecargo-offload target abab"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportMarker {
    /// The random value in hexadecimal.
    nonce: String,
    /// The whole marker line.
    line: Vec<u8>,
}

impl ReportMarker {
    const PREFIX: &str = "\x1ecargo-offload target ";

    /// The marker of one call. `nonce` comes from a random source.
    #[must_use]
    pub fn new(nonce: [u8; MARKER_NONCE_LEN]) -> Self {
        let nonce: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
        let line = format!("{}{nonce}\n", Self::PREFIX).into_bytes();
        Self { nonce, line }
    }

    /// The marker line as it appears on standard output.
    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.line
    }
}

/// The report step of a Cargo call: it leaves the call marker before Cargo
/// runs, asks Cargo for its target folder after Cargo exits, and prints the
/// target report (D-039, D-040).
#[derive(Clone, Debug)]
pub struct TargetReportStep {
    marker: ReportMarker,
    tree: ShellWord,
    call: CallTime,
    synced_through: Option<CallTime>,
    args: TargetArgs,
    manifest: ManifestScope,
}

impl TargetReportStep {
    /// The step of the call at local time `call` in the remote work tree
    /// `tree`, with `marker`. `synced_through` is the local time of the last
    /// call whose sync finished: the script removes the call markers up to
    /// it. `args` are the arguments of the command that decide its target
    /// folder. `manifest` says which files the manifest lists (D-019);
    /// [`ManifestScope::None`] makes a manifest-free report, which lists and
    /// hashes no file (D-060).
    #[must_use]
    pub const fn new(
        marker: ReportMarker,
        tree: ShellWord,
        call: CallTime,
        synced_through: Option<CallTime>,
        args: TargetArgs,
        manifest: ManifestScope,
    ) -> Self {
        Self {
            marker,
            tree,
            call,
            synced_through,
            args,
            manifest,
        }
    }

    pub(crate) const fn marker(&self) -> &ReportMarker {
        &self.marker
    }

    /// The command that the script runs. Without `--target-dir`, it is
    /// `command` inside [`metadata_wrapper`]: it runs in the environment,
    /// the namespace, and the folder of the command, so `cargo metadata`
    /// sees what the command saw. With `--target-dir`, the command names
    /// the folder itself and runs as it is.
    pub(crate) fn command(&self, command: &ScriptCommand) -> ScriptCommand {
        if self.args.target_dir().is_some() {
            return command.clone();
        }
        let word = |text: &str| {
            ShellWord::quote(text).expect("the wrapper and the checked arguments hold no NUL byte")
        };
        ScriptCommand::new(word("sh"))
            .arg(word("-c"))
            .arg(word(&metadata_wrapper(self.args.metadata_args())))
            .arg(word("sh"))
            .args(command.words().iter().cloned())
    }

    /// Removes the markers of the calls whose sync finished, creates the
    /// marker of this call in `$ws/calls/` as a new file, so its file time
    /// is the remote start of this call, and then gives the units of each
    /// earlier call that ended before it could (an interrupted call) their
    /// T. The marker holds T in the form of `touch -d`. Without
    /// `--target-dir`, it then opens descriptor 4 on `$ws/metadata` for
    /// [`metadata_wrapper`]. It runs before Cargo starts.
    ///
    /// `$ws/settled` lists the calls whose units have their T, and
    /// `$ws/target` names the target folder of the last report. The earlier
    /// calls get their units from the newest to the oldest, so the units of
    /// a newer call are recorded before an older call looks for its units
    /// (see [`push_settle_function`]). The records, not the order of the
    /// clock, keep these units out of this call.
    pub(crate) fn push_call_start(&self, text: &mut String) {
        // `calls`, because the script keeps the process ID of Cargo in `c`.
        text.push_str("calls=\"$ws/calls\"\nmkdir -p -- \"$calls\"\n");
        if let Some(synced) = self.synced_through {
            // A name that is not a call time stays; the guard keeps `[`
            // from failing on it.
            text.push_str(
                "for f in \"$calls\"/*; do\n  n=${f##*/}\n  case $n in ''|*[!0-9]*) continue ;; esac\n  \
                 if [ \"$n\" -le ",
            );
            text.push_str(&synced.to_string());
            text.push_str(" ]; then rm -f -- \"$f\"; fi\ndone\n");
        }
        text.push_str(
            "if [ -f \"$ws/settled\" ]; then\n  \
             while read -r n; do if [ -f \"$calls/$n\" ]; then printf '%s\\n' \"$n\"; fi; done \
             <\"$ws/settled\" >\"$ws/settled.new\"\n  \
             mv -f -- \"$ws/settled.new\" \"$ws/settled\"\n\
             fi\n",
        );
        push_settle_function(text);
        let call = self.call.to_string();
        push_words(
            text,
            &[
                "rm -f -- \"$calls/",
                &call,
                "\"\nprintf '%s\\n' ",
                &touch_stamp(self.call.as_nanos()),
                " >\"$calls/",
                &call,
                "\"\nif st=$(cat -- \"$ws/target\" 2>/dev/null) && [ -d \"$st\" ]; then\n  \
                 for l in $(ls -t -- \"$calls\"); do\n    \
                 if [ \"$l\" != ",
                &call,
                " ] && ! grep -qx -- \"$l\" \"$ws/settled\" 2>/dev/null; then\n      \
                 settle_units \"$l\" \"$st\"\n      \
                 printf '%s\\n' \"$l\" >>\"$ws/settled\"\n    \
                 fi\n  \
                 done\n\
                 fi\n",
            ],
        );
        if self.args.target_dir().is_none() {
            text.push_str("exec 4>\"$ws/metadata\"\n");
        }
    }

    /// Prints the report: the marker, whether the host has rsync, the
    /// target folder that `--target-dir` or `cargo metadata` named, each
    /// call marker with its file time, each profile folder of the target
    /// folder (a folder one or two levels below it that holds Cargo's
    /// `.cargo-lock`), and the units since the oldest call marker (see
    /// [`push_report_units`]): a unit that the script gave the T of a call
    /// as `settled <unit> <T>`, any other unit with one line for each
    /// fingerprint file whose ctime is not before the oldest marker, as its
    /// unit folder and its ctime, marked `doc` for a doc unit. Then the
    /// manifest of the files that the copy takes (see [`push_manifest`]): a
    /// [`ManifestScope::None`] adds no `file` line and does no hashing
    /// (D-060). `end` closes the report, so the client can tell a complete
    /// report from a cut one. A failure here does not change the exit code
    /// of the script.
    ///
    /// Before the listing, the units of this call get its T on the remote
    /// host as well, so the next remote Cargo sees an edit made during this
    /// build as newer than its unit (D-043). The script then adds this call
    /// to `$ws/settled` and records the target folder in `$ws/target`.
    ///
    /// Cargo names its folder as it sees it: in the namespace below the
    /// local worktree `namespace_worktree`, else below the remote work
    /// tree. The report gives the folder relative to that tree, and the
    /// script lists the same folder below the remote work tree. The markers
    /// and the listing use the folders of the script shell, outside the
    /// namespace.
    pub(crate) fn push_report(&self, text: &mut String, namespace_worktree: Option<&ShellWord>) {
        let nonce = ShellWord::quote(&self.marker.nonce).expect("hexadecimal holds no NUL byte");
        push_words(
            text,
            &[
                "printf '\\036cargo-offload target %s\\n' ",
                nonce.as_str(),
                "\nif command -v rsync >/dev/null 2>&1; then echo 'rsync yes'; else echo 'rsync no'; fi\n",
                "rt=$(CDPATH= cd -- ",
                self.tree.as_str(),
                " && pwd -P)\nwt=$rt\n",
            ],
        );
        if let Some(worktree) = namespace_worktree {
            push_words(
                text,
                &[
                    "if [ \"${paths_method:-}\" = ",
                    PathMethod::NAMESPACE,
                    " ]; then wt=",
                    worktree.as_str(),
                    "; fi\n",
                ],
            );
        }
        match self.args.target_dir() {
            None => text.push_str(REPORT_METADATA_FOLDER),
            Some(dir) => {
                // Cargo resolves a relative folder from the folder of the
                // call, which is below `$wt` as Cargo sees it.
                let quoted = ShellWord::quote(dir).expect("TargetArgs checked the folder");
                let tree = if dir.starts_with('/') { "" } else { "\"$wt\"/" };
                push_words(text, &["td=", tree, quoted.as_str(), "\n"]);
            }
        }
        text.push_str(REPORT_TARGET);
        let call = self.call.to_string();
        push_words(
            text,
            &[
                "if [ -n \"$t\" ]; then\n  \
                 printf '%s\\n' \"$t\" >\"$ws/target\"\n  \
                 if settle_units ",
                &call,
                " \"$t\"; then printf '%s\\n' ",
                &call,
                " >>\"$ws/settled\"; fi\nfi\n",
                REPORT_UNITS_HEAD,
            ],
        );
        push_report_units(text);
        text.push_str("  done\n");
        push_manifest(text, self.manifest);
        text.push_str(REPORT_UNITS_TAIL);
    }
}

fn push_words(text: &mut String, words: &[&str]) {
    for word in words {
        text.push_str(word);
    }
}

/// Runs the command (`"$@"`), then `cargo metadata --no-deps
/// --format-version 1` with `args` in the same environment and folder, with
/// both of its outputs on descriptor 4, and exits with the exit code of the
/// command. Only the wrapper holds descriptor 4. `tee` streams Cargo's
/// standard error unchanged and captures it for an exact comparison with
/// the metadata output; descriptor 3 keeps Cargo's standard output out of
/// that pipeline. `cargo metadata` runs without colors, so its error reaches
/// the report as plain text, although the command runs with
/// `CARGO_TERM_COLOR=always`.
fn metadata_wrapper(args: &[String]) -> String {
    let mut text = String::from(
        r#"ws=$(readlink /proc/self/fd/4)
ws=${ws%/*}
{ { "$@" 4>&- 2>&1 1>&3; printf '%s\n' "$?" >"$ws/cargo-status"; } | tee "$ws/cargo-stderr" 4>&- >&2
rc=$(cat "$ws/cargo-status")
CARGO_TERM_COLOR=never cargo metadata --no-deps --format-version 1"#,
    );
    for arg in args {
        let arg = ShellWord::quote(arg).expect("TargetArgs checked each argument for a NUL byte");
        text.push(' ');
        text.push_str(arg.as_str());
    }
    text.push_str(
        r#" >&4 2>&4 4>&-
if [ "$rc" -ne 0 ] && cmp -s "$ws/cargo-stderr" "$ws/metadata"; then
  : >"$ws/metadata-repeated"
else
  rm -f -- "$ws/metadata-repeated"
fi
rm -f -- "$ws/cargo-status"
exit "$rc"
} 3>&1"#,
    );
    text
}

/// The target folder `td` from the output of `cargo metadata`: the
/// `target_directory` right after `"resolve":null`, the top-level key that
/// Cargo writes before it, so a key of the same name in user metadata
/// cannot match.
const REPORT_METADATA_FOLDER: &str = r#"exec 4>&-
td=$(sed -n 's/.*"resolve":null,"target_directory":"\([^"]*\)".*/\1/p' "$ws/metadata")
"#;

/// The target folder `td` as Cargo named it. A folder below the tree `$wt`
/// of Cargo is reported relative to it and listed below the remote work
/// tree `$rt`; any other folder is reported as it is and not listed.
/// Without a folder, the report holds the output of `cargo metadata`, its
/// error, or `metadata-repeated` when Cargo already printed the same error
/// and failed. The temporary output captures are removed.
const REPORT_TARGET: &str = r#"t=
if [ -z "$td" ]; then
  if [ -f "$ws/metadata-repeated" ]; then
    echo metadata-repeated
  else
    sed 's/^/metadata-error /' "$ws/metadata"
  fi
elif [ -n "$wt" ] && [ "${td#"$wt"/}" != "$td" ]; then
  printf 'target %s\n' "${td#"$wt"/}"
  # A call that builds nothing, such as `cargo metadata`, leaves no folder.
  if [ -d "$rt/${td#"$wt"/}" ]; then t=$rt/${td#"$wt"/}; fi
else
  printf 'target-outside %s\n' "$td"
fi
rm -f -- "$ws/metadata" "$ws/cargo-stderr" "$ws/metadata-repeated"
"#;

/// The call markers, then each profile folder of `$t` with its units since
/// the oldest marker, whose file time is `om`. `ls -tr` sorts the markers
/// by file time, oldest first. [`push_report_units`] prints the units of
/// each profile folder.
const REPORT_UNITS_HEAD: &str = r#"find "$calls" -mindepth 1 -maxdepth 1 -type f -printf 'call %f %T@\n'
o=$(ls -tr -- "$calls" | head -n 1)
if [ -n "$t" ]; then
  om=$(find "$calls/$o" -prune -printf '%T@')
  for f in "$t"/*/.cargo-lock "$t"/*/*/.cargo-lock; do
    [ -f "$f" ] || continue
    p=${f%/.cargo-lock}
    p=${p#"$t"/}
    printf 'profile %s\n' "$p"
"#;

/// The end of the listing.
const REPORT_UNITS_TAIL: &str = "fi\necho end\n";

/// Whether the remote host has rsync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteRsync {
    Present,
    Missing,
}

/// The target folder that `cargo metadata` named after the Cargo call
/// (D-040).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CargoTarget {
    /// The folder lies in the worktree, at this path relative to it, with
    /// no empty part, no `.`, and no `..`.
    Worktree(String),
    /// The folder lies outside the worktree: the path as Cargo named it,
    /// or the path relative to the worktree when `..` leads out of it.
    Outside(String),
    /// `cargo metadata` named no folder; its output, which holds the error.
    Unknown(String),
    /// Cargo and `cargo metadata` failed with identical standard error.
    Repeated,
}

impl CargoTarget {
    /// The folder of a `target` line: `rel` relative to the worktree, with
    /// `.`, `..`, and empty parts resolved by their names, as Cargo writes
    /// the path without resolving them.
    fn below_worktree(rel: &str) -> Self {
        let mut parts = Vec::new();
        for part in rel.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if parts.pop().is_none() {
                        return Self::Outside(rel.to_owned());
                    }
                }
                part => parts.push(part),
            }
        }
        if parts.is_empty() {
            // The worktree itself holds the sources, so it is no target
            // folder to sync.
            return Self::Outside(rel.to_owned());
        }
        Self::Worktree(parts.join("/"))
    }
}

/// The state of the remote target after a Cargo call.
///
/// ```
/// use offload_core::{CallTime, CargoTarget, DocFolder, RemoteRsync, TargetReport};
///
/// let report = TargetReport::parse(
///     b"rsync yes\ntarget crates/../target\ncall 1000 100.5\nprofile debug\n\
///       unit debug/build/anyhow/de03debe275e1025 101.25\nend\n",
/// )?;
/// assert_eq!(report.rsync(), RemoteRsync::Present);
/// assert_eq!(report.target(), &CargoTarget::Worktree("target".to_owned()));
/// assert_eq!(report.profiles().len(), 1);
/// assert_eq!(report.written()[0].call(), CallTime::from_nanos(1000));
/// assert_eq!(report.docs(), DocFolder::Keep);
/// # Ok::<(), offload_core::TargetReportError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetReport {
    rsync: RemoteRsync,
    target: CargoTarget,
    profiles: Vec<ProfileDir>,
    written: Vec<WrittenUnit>,
    docs: DocFolder,
    manifest: Vec<ManifestFile>,
}

impl TargetReport {
    /// Parses the report lines after the marker, and gives each reported
    /// unit the local time of its call with [`unit_call_times`]. `doc/`
    /// syncs when one of the units with a call is a doc unit (D-040).
    ///
    /// # Errors
    ///
    /// [`TargetReportError`] when a line is not valid, when a unit lies
    /// outside the reported profile folders, when the report names its
    /// target folder twice or both a folder and an error, when the folder
    /// in the worktree holds an escape of the JSON of `cargo metadata`, or
    /// when `end` does not close the report.
    pub fn parse(bytes: &[u8]) -> Result<Self, TargetReportError> {
        let text = str::from_utf8(bytes).map_err(|_| TargetReportError::NotUtf8)?;
        let body = text
            .strip_suffix("end\n")
            .ok_or(TargetReportError::Incomplete)?;
        let mut lines = body.lines();
        let rsync = match lines.next() {
            Some("rsync yes") => RemoteRsync::Present,
            Some("rsync no") => RemoteRsync::Missing,
            other => return Err(TargetReportError::line(other.unwrap_or(""))),
        };

        let mut target = None;
        let mut metadata_error = String::new();
        let mut markers = Vec::new();
        let mut profiles = Vec::new();
        let mut fingerprints = Vec::new();
        let mut settled = Vec::new();
        let mut doc_units = Vec::new();
        let mut manifest = Vec::new();

        for line in lines {
            let invalid = || TargetReportError::line(line);
            if line == "metadata-repeated" {
                if target.is_some() || !metadata_error.is_empty() {
                    return Err(invalid());
                }
                target = Some(CargoTarget::Repeated);
                continue;
            }
            let (kind, rest) = line.split_once(' ').ok_or_else(invalid)?;
            match kind {
                "target" | "target-outside" => {
                    if target.is_some() || !metadata_error.is_empty() {
                        return Err(invalid());
                    }
                    target = Some(if kind == "target-outside" {
                        CargoTarget::Outside(rest.to_owned())
                    } else if rest.contains('\\') {
                        return Err(TargetReportError::EscapedPath(rest.to_owned()));
                    } else {
                        CargoTarget::below_worktree(rest)
                    });
                }
                "metadata-error" => {
                    if target.is_some() {
                        return Err(invalid());
                    }
                    metadata_error.push_str(rest);
                    metadata_error.push('\n');
                }
                "call" => {
                    let (call, started) = rest.split_once(' ').ok_or_else(invalid)?;
                    let call = CallTime::parse(call).ok_or_else(invalid)?;
                    let started = RemoteTime::parse(started).ok_or_else(invalid)?;
                    markers.push(CallMarker::new(call, started));
                }
                "profile" => profiles.push(ProfileDir::parse(rest).ok_or_else(invalid)?),
                "unit" | "doc" => {
                    let (unit, time) = rest.split_once(' ').ok_or_else(invalid)?;
                    let unit = TargetUnit::parse(unit).ok_or_else(invalid)?;
                    let time = RemoteTime::parse(time).ok_or_else(invalid)?;
                    if !profiles.contains(unit.profile()) {
                        return Err(invalid());
                    }
                    if kind == "doc" {
                        doc_units.push(unit.clone());
                    }
                    fingerprints.push((unit, time));
                }
                "settled" | "settled-doc" => {
                    let (unit, call) = rest.split_once(' ').ok_or_else(invalid)?;
                    let unit = TargetUnit::parse(unit).ok_or_else(invalid)?;
                    let call = CallTime::parse(call).ok_or_else(invalid)?;
                    let known = markers.iter().any(|marker| marker.call() == call);
                    if !known || !profiles.contains(unit.profile()) {
                        return Err(invalid());
                    }
                    if kind == "settled-doc" {
                        doc_units.push(unit.clone());
                    }
                    settled.push(WrittenUnit::new(unit, call));
                }
                "file" => manifest.push(ManifestFile::parse(rest).ok_or_else(invalid)?),
                _ => return Err(invalid()),
            }
        }

        let mut written = unit_call_times(&markers, &fingerprints);
        written.extend(settled);
        written.sort_by(|a, b| a.unit().cmp(b.unit()));
        let docs = if written
            .iter()
            .any(|written| doc_units.contains(written.unit()))
        {
            DocFolder::Sync
        } else {
            DocFolder::Keep
        };
        Ok(Self {
            rsync,
            target: target.unwrap_or(CargoTarget::Unknown(metadata_error)),
            written,
            docs,
            profiles,
            manifest,
        })
    }

    /// Whether the remote host has rsync.
    #[inline]
    #[must_use]
    pub const fn rsync(&self) -> RemoteRsync {
        self.rsync
    }

    /// The target folder that `--target-dir` or `cargo metadata` named.
    #[inline]
    #[must_use]
    pub const fn target(&self) -> &CargoTarget {
        &self.target
    }

    /// The profile folders of the remote target folder.
    #[inline]
    #[must_use]
    pub fn profiles(&self) -> &[ProfileDir] {
        &self.profiles
    }

    /// The units that remote Cargo wrote since the last finished sync, each
    /// with the local time of its call, sorted by unit.
    #[inline]
    #[must_use]
    pub fn written(&self) -> &[WrittenUnit] {
        &self.written
    }

    /// Whether `doc/` syncs: only when a call since the last finished sync
    /// wrote a doc unit (D-040).
    #[inline]
    #[must_use]
    pub const fn docs(&self) -> DocFolder {
        self.docs
    }

    /// The manifest: each file that the copy takes, with its size, its
    /// remote file time, and its content hash, in the scope that the call
    /// asked for (D-019). Paths are relative to the target folder.
    #[inline]
    #[must_use]
    pub fn manifest(&self) -> &[ManifestFile] {
        &self.manifest
    }
}

/// A target report that the client cannot read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetReportError {
    /// The report is not UTF-8.
    NotUtf8,
    /// The report does not end with `end`.
    Incomplete,
    /// A line is not valid.
    Line(String),
    /// The target folder in the worktree holds a `\` or a `"`, which
    /// `cargo metadata` escapes in its JSON, so the script cannot list the
    /// folder.
    EscapedPath(String),
}

impl TargetReportError {
    fn line(line: &str) -> Self {
        Self::Line(line.to_owned())
    }
}

impl Display for TargetReportError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotUtf8 => f.write_str("the target report is not UTF-8"),
            Self::Incomplete => f.write_str("the target report is incomplete"),
            Self::Line(line) => write!(f, "the target report holds an invalid line {line:?}"),
            Self::EscapedPath(path) => write!(
                f,
                "the target folder {path:?} of Cargo holds a `\\` or a `\"`, which the target \
                 report cannot carry"
            ),
        }
    }
}

impl Error for TargetReportError {}

#[cfg(test)]
#[path = "target_report_tests.rs"]
mod tests;
