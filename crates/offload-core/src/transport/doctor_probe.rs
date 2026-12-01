//! The remote probe of `cargo offload doctor`: one script that prints all
//! facts of the host in one call (D-011), and the parse of its answer.
//!
//! The probe changes nothing on the host that a Cargo call would not
//! change: it selects the path method of D-026 with the script text of a
//! real call, in a scratch folder `doctor/<key>` of the remote state folder
//! that its exit and signal traps remove.

use std::{
    collections::BTreeSet,
    error::Error,
    fmt::{self, Display, Formatter},
    path::Path,
};

use crate::{
    LocalPathError, PathMethod, SamePaths, ShellWord, WorktreeKey, limits, program::INTERP_MAX,
};

/// The tools whose presence and version the probe reports, with their
/// word in the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RemoteTool {
    Git,
    Rsync,
    Nix,
    /// `rustup` on the remote `PATH`.
    Rustup,
    /// The rustup that the tool installed into its own folder (D-012).
    ToolRustup,
    /// The C compiler and linker of plain mode.
    Cc,
    Curl,
    Wget,
}

impl RemoteTool {
    pub const ALL: [Self; 8] = [
        Self::Git,
        Self::Rsync,
        Self::Nix,
        Self::Rustup,
        Self::ToolRustup,
        Self::Cc,
        Self::Curl,
        Self::Wget,
    ];

    /// The word of the tool in the answer of the probe.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Rsync => "rsync",
            Self::Nix => "nix",
            Self::Rustup => "rustup",
            Self::ToolRustup => "rustup-tool",
            Self::Cc => "cc",
            Self::Curl => "curl",
            Self::Wget => "wget",
        }
    }
}

/// Whether the host has a tool, with the first line of its `--version`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolState {
    /// The tool runs; the text is the first line of its `--version`, which
    /// can be empty.
    Present(String),
    Missing,
}

/// The agent that a program of a call sees, as `ssh-add -l` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentKeys {
    /// The machine has no `ssh-add`.
    NoSshAdd,
    /// `ssh-add` reaches no agent.
    NoAgent,
    /// The agent holds no key.
    NoKeys,
    /// The fingerprints of the keys of the agent, never empty.
    Keys(BTreeSet<String>),
}

impl AgentKeys {
    /// The agent from the exit code and the standard output of `ssh-add
    /// -l`: 0 lists one key on each line with its fingerprint in the second
    /// field, 1 means an agent without keys, and anything else no agent.
    ///
    /// ```
    /// use offload_core::AgentKeys;
    ///
    /// let keys = AgentKeys::from_listing(Some(0), b"256 SHA256:abc me@host (ED25519)\n");
    /// assert!(matches!(keys, AgentKeys::Keys(set) if set.contains("SHA256:abc")));
    /// assert_eq!(AgentKeys::from_listing(Some(1), b""), AgentKeys::NoKeys);
    /// assert_eq!(AgentKeys::from_listing(Some(2), b""), AgentKeys::NoAgent);
    /// ```
    #[must_use]
    pub fn from_listing(exit: Option<i32>, stdout: &[u8]) -> Self {
        match exit {
            Some(0) => Self::from_fingerprints(
                String::from_utf8_lossy(stdout)
                    .lines()
                    .filter_map(|line| line.split_whitespace().nth(1))
                    .map(str::to_owned)
                    .collect(),
            ),
            Some(1) => Self::NoKeys,
            Some(_) | None => Self::NoAgent,
        }
    }

    fn from_fingerprints(keys: BTreeSet<String>) -> Self {
        if keys.is_empty() {
            Self::NoKeys
        } else {
            Self::Keys(keys)
        }
    }
}

/// The ELF interpreter of a typical program of the host, `/bin/sh` (D-054).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostLoader {
    /// The interpreter path, as bytes of the host.
    Path(Vec<u8>),
    /// `/bin/sh` is statically linked.
    Static,
    /// The probe could not read it, for example on a host whose `/bin/sh`
    /// is no ELF file.
    Unknown,
}

/// The size and the free space of the disk of the remote state folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskSpace {
    pub capacity: u64,
    pub available: u64,
}

impl DiskSpace {
    /// The free-space floor of this disk (D-048).
    #[inline]
    #[must_use]
    pub const fn floor(self) -> u64 {
        limits::free_floor(self.capacity)
    }
}

/// The facts that the probe reports about the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostFacts {
    /// The output of `uname -s -m`; empty when it failed.
    pub uname: String,
    /// Each tool of [`RemoteTool::ALL`], in that order.
    pub tools: Vec<(RemoteTool, ToolState)>,
    /// The lock tool that the script would use, or `None`.
    pub lock: Option<String>,
    pub method: PathMethod,
    /// `None` when `df` gave no answer.
    pub disk: Option<DiskSpace>,
    pub agent: AgentKeys,
    pub loader: HostLoader,
}

impl HostFacts {
    /// The state of `tool`.
    #[must_use]
    pub fn tool(&self, tool: RemoteTool) -> &ToolState {
        self.tools
            .iter()
            .find_map(|(each, state)| (*each == tool).then_some(state))
            .expect("parse requires a line for each tool of RemoteTool::ALL")
    }

    /// Parses the standard output of the probe.
    ///
    /// # Errors
    ///
    /// [`ProbeError`] for a line that the probe does not write, for a
    /// missing fact, and for an answer without its last line `end`.
    pub fn parse(output: &[u8]) -> Result<Self, ProbeError> {
        let mut answer = Answer::default();
        let mut ended = false;
        // The probe writes no empty line; the split gives one after the
        // last newline.
        for line in output.split(|&byte| byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            if ended {
                return Err(ProbeError::AfterEnd);
            }
            if line == b"end" {
                ended = true;
                continue;
            }
            answer.add(line).ok_or_else(|| ProbeError::Line {
                line: String::from_utf8_lossy(line).into_owned(),
            })?;
        }
        if !ended {
            return Err(ProbeError::NoEnd);
        }
        answer.finish()
    }
}

/// The facts of the answer so far.
#[derive(Default)]
struct Answer {
    uname: Option<String>,
    tools: Vec<(RemoteTool, ToolState)>,
    lock: Option<Option<String>>,
    method: Option<PathMethod>,
    disk: Option<DiskSpace>,
    agent: Option<AgentKeys>,
    keys: BTreeSet<String>,
    loader: Option<HostLoader>,
}

impl Answer {
    /// Adds one line; `None` for a line that the probe does not write.
    fn add(&mut self, line: &[u8]) -> Option<()> {
        let (key, rest) = match line.iter().position(|&byte| byte == b' ') {
            Some(space) => (&line[..space], &line[space + 1..]),
            None => (line, &b""[..]),
        };
        let text = || String::from_utf8_lossy(rest).into_owned();
        match key {
            b"uname" => self.uname = Some(text()),
            b"tool" | b"missing" => {
                let (word, version) = match rest.iter().position(|&byte| byte == b' ') {
                    Some(space) => (&rest[..space], &rest[space + 1..]),
                    None => (rest, &b""[..]),
                };
                let tool = RemoteTool::ALL
                    .into_iter()
                    .find(|tool| tool.word().as_bytes() == word)?;
                let state = if key == b"tool" {
                    ToolState::Present(printable(version))
                } else {
                    ToolState::Missing
                };
                self.tools.push((tool, state));
            }
            b"lock" => self.lock = Some((rest != b"none").then(text)),
            b"method" => self.method = Some(PathMethod::parse(rest)?),
            b"disk" => {
                let text = std::str::from_utf8(rest).ok()?;
                let (capacity, available) = text.split_once(' ')?;
                let kib = |value: &str| value.parse::<u64>().ok()?.checked_mul(1024);
                self.disk = Some(DiskSpace {
                    capacity: kib(capacity)?,
                    available: kib(available)?,
                });
            }
            b"agent" => {
                self.agent = Some(match rest {
                    b"no-ssh-add" => AgentKeys::NoSshAdd,
                    b"none" => AgentKeys::NoAgent,
                    b"empty" => AgentKeys::NoKeys,
                    b"keys" => AgentKeys::Keys(BTreeSet::new()),
                    _ => return None,
                });
            }
            b"agent-key" => {
                self.keys.insert(text());
            }
            b"loader" => {
                self.loader = Some(match rest {
                    b"static" => HostLoader::Static,
                    b"unknown" => HostLoader::Unknown,
                    _ => HostLoader::Path(rest.strip_prefix(b"path ")?.to_vec()),
                });
            }
            _ => return None,
        }
        Some(())
    }

    fn finish(self) -> Result<HostFacts, ProbeError> {
        let missing = |fact| ProbeError::Missing(fact);
        let mut tools = self.tools;
        tools.sort_by_key(|(tool, _)| *tool);
        tools.dedup_by_key(|(tool, _)| *tool);
        if tools.len() != RemoteTool::ALL.len() {
            return Err(missing("tool"));
        }
        let agent = match self.agent.ok_or(missing("agent"))? {
            AgentKeys::Keys(_) => AgentKeys::from_fingerprints(self.keys),
            other => other,
        };
        Ok(HostFacts {
            uname: self.uname.ok_or(missing("uname"))?,
            tools,
            lock: self.lock.ok_or(missing("lock"))?,
            method: self.method.ok_or(missing("method"))?,
            disk: self.disk,
            agent,
            loader: self.loader.ok_or(missing("loader"))?,
        })
    }
}

/// `bytes` as text without control characters, for a version line.
fn printable(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

/// An answer of the probe that does not parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeError {
    /// A line that the probe does not write.
    Line { line: String },
    /// The answer has no line for this fact.
    Missing(&'static str),
    /// The answer ends before its line `end`.
    NoEnd,
    /// Text follows the line `end`.
    AfterEnd,
}

impl Display for ProbeError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Line { line } => write!(f, "the probe answered an unknown line {line:?}"),
            Self::Missing(fact) => write!(f, "the answer of the probe has no {fact} line"),
            Self::NoEnd => f.write_str("the answer of the probe ended early"),
            Self::AfterEnd => f.write_str("the answer of the probe goes on after its end"),
        }
    }
}

impl Error for ProbeError {}

/// The folder of the scratch folders of the probe, in the remote state
/// folder.
const SCRATCH_DIR: &str = "doctor";

/// The facts of the host after the scratch folder exists. `od` reads the
/// fields of `/bin/sh` in the byte order of the host, so the loader part
/// first checks that the file has that order.
const FACTS: &str = r#"probe_tool() {
  if command -v "$1" >/dev/null 2>&1; then
    probe_version=$(RUSTUP_AUTO_INSTALL=0 "$1" --version </dev/null 2>/dev/null | { IFS= read -r probe_line || :; printf '%s' "${probe_line:-}"; })
    printf 'tool %s %s\n' "$2" "$probe_version"
  else
    printf 'missing %s\n' "$2"
  fi
}
probe_n() {
  set -- $(od -An -tu"$1" -j "$2" -N "$1" -- "$probe_f" 2>/dev/null)
  case ${1:-x} in *[!0-9]*) printf x ;; *) printf '%s' "$1" ;; esac
}
probe_loader() {
  probe_f=$1
  set -- $(od -An -tu1 -N 6 -- "$probe_f" 2>/dev/null)
  if [ "$#" -ne 6 ] || [ "$1 $2 $3 $4" != '127 69 76 70' ]; then
    echo 'loader unknown'
    return
  fi
  probe_class=$5
  probe_data=2
  if [ "$(printf '\001\000\000\000' | od -An -tu4 | { read -r v; echo "$v"; })" = 1 ]; then
    probe_data=1
  fi
  if [ "$6" != "$probe_data" ]; then
    echo 'loader unknown'
    return
  fi
  case $probe_class in
  1) w=4 at_off=28 at_ent=42 at_num=44 ent=32 p_off=4 p_size=16 ;;
  2) w=8 at_off=32 at_ent=54 at_num=56 ent=56 p_off=8 p_size=32 ;;
  *) echo 'loader unknown'; return ;;
  esac
  probe_phoff=$(probe_n "$w" "$at_off")
  probe_ent=$(probe_n 2 "$at_ent")
  probe_num=$(probe_n 2 "$at_num")
  if [ "$probe_phoff" = x ] || [ "$probe_ent" != "$ent" ] || [ "$probe_num" = x ] || [ "$probe_num" -eq 65535 ]; then
    echo 'loader unknown'
    return
  fi
  probe_i=0
  while [ "$probe_i" -lt "$probe_num" ]; do
    probe_at=$((probe_phoff + probe_i * ent))
    if [ "$(probe_n 4 "$probe_at")" = 3 ]; then
      probe_off=$(probe_n "$w" $((probe_at + p_off)))
      probe_size=$(probe_n "$w" $((probe_at + p_size)))
      if [ "$probe_off" = x ] || [ "$probe_size" = x ] || [ "$probe_size" -lt 2 ] || [ "$probe_size" -gt INTERP_MAX ]; then
        echo 'loader unknown'
        return
      fi
      printf 'loader path '
      dd if="$probe_f" bs=1 skip="$probe_off" count=$((probe_size - 1)) 2>/dev/null
      printf '\n'
      return
    fi
    probe_i=$((probe_i + 1))
  done
  echo 'loader static'
}
printf 'uname %s\n' "$(uname -s -m 2>/dev/null)"
probe_tool git git
probe_tool rsync rsync
probe_tool nix nix
probe_tool rustup rustup
probe_tool "$probe_rustup" rustup-tool
probe_tool cc cc
probe_tool curl curl
probe_tool wget wget
probe_lock=none
for probe_t in flock lockf perl; do
  if command -v "$probe_t" >/dev/null 2>&1; then
    probe_lock=$probe_t
    break
  fi
done
printf 'lock %s\n' "$probe_lock"
if [ "$paths_method" = namespace ]; then
  echo 'method namespace'
else
  printf 'method %s %s\n' "$paths_method" "$paths_reason"
fi
df -Pk -- "$probe_root" 2>/dev/null | {
  IFS= read -r _ || :
  if read -r _ probe_size _ probe_avail _; then
    printf 'disk %s %s\n' "$probe_size" "$probe_avail"
  fi
}
if ! command -v ssh-add >/dev/null 2>&1; then
  echo 'agent no-ssh-add'
else
  probe_keys=$(ssh-add -l </dev/null 2>/dev/null)
  case $? in
  0)
    echo 'agent keys'
    printf '%s\n' "$probe_keys" | while read -r _ probe_fp _; do
      printf 'agent-key %s\n' "$probe_fp"
    done
    ;;
  1) echo 'agent empty' ;;
  *) echo 'agent none' ;;
  esac
fi
probe_loader /bin/sh
echo end
"#;

/// The script of `cargo offload doctor`.
///
/// It runs under `set -u` without `set -e`: each fact that fails gives its
/// own answer, so one missing tool hides no other fact. Its standard output
/// is the answer that [`HostFacts::parse`] reads; it never prints the value
/// of an environment variable.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::{ClientId, DoctorProbe, WorktreeKey};
///
/// let key = WorktreeKey::new(ClientId::from_bytes([7; 16]), Path::new("/home/me/project"))?;
/// let probe = DoctorProbe::new(
///     Path::new("/home/me/.cargo"),
///     Some(Path::new("/home/me/.rustup")),
///     Path::new("/home/me/project"),
///     ".cache/cargo-offload",
///     &key,
/// )?;
/// assert!(probe.as_str().ends_with("echo end\n"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct DoctorProbe(String);

impl DoctorProbe {
    /// The probe for a call from the local worktree `worktree` with the
    /// local `CARGO_HOME` `cargo_home`. `rustup_home` is the detected local
    /// rustup home in plain mode, or `None`; the probe binds a scratch
    /// remote rustup home there without touching either real home.
    /// `remote_root` is the remote state folder relative to the home
    /// folder; the scratch folder is
    /// `<remote_root>/doctor/<key>`, with a work tree for the path method
    /// below it. `key` should be unique for each run, so parallel runs do
    /// not share a scratch folder.
    ///
    /// # Errors
    ///
    /// [`LocalPathError`] as for [`SamePaths::new`].
    pub fn new(
        cargo_home: &Path,
        rustup_home: Option<&Path>,
        worktree: &Path,
        remote_root: &str,
        key: &WorktreeKey,
    ) -> Result<Self, LocalPathError> {
        let scratch = format!("{remote_root}/{SCRATCH_DIR}/{}", key.as_str());
        let paths = SamePaths::new(cargo_home, rustup_home, worktree, &[], "", &scratch, key)?;
        let home_path = |rel: &str| {
            ShellWord::home_path(rel).expect("a relative path under the checked remote root")
        };
        let mut text = format!(
            "set -u\nprobe_root={}\nprobe_parent={}\nws={}\nprobe_rustup={}\n",
            home_path(&scratch),
            home_path(&format!("{remote_root}/{SCRATCH_DIR}")),
            home_path(&format!("{scratch}/ws/{}", key.as_str())),
            home_path(&format!("{remote_root}/rustup/cargo/bin/rustup")),
        );
        text.push_str(
            "probe_cleanup() {\n  \
             trap - EXIT HUP INT TERM\n  \
             if probe_pid=$(exec sh -c 'echo \"$PPID\"') && [ \"$probe_pid\" != \"$$\" ]; then\n    \
             return 0\n  fi\n  \
             rm -rf -- \"$probe_root\"\n  \
             rmdir -- \"$probe_parent\" 2>/dev/null || :\n",
        );
        if let Some(cleanup) = paths.cleanup() {
            text.push_str(cleanup.as_str());
        }
        text.push_str("}\ntrap 'probe_rc=$?; probe_cleanup; exit \"$probe_rc\"' EXIT\n");
        for (signal, code) in [("HUP", "129"), ("INT", "130"), ("TERM", "143")] {
            text.push_str(&format!(
                "trap 'probe_cleanup; kill -s {signal} \"${{probe_pid:-$$}}\"; exit {code}' {signal}\n"
            ));
        }
        text.push_str("mkdir -p -- \"$ws/src\"\n");
        if rustup_home.is_some() {
            text.push_str(
                "RUSTUP_HOME=$probe_root/rustup-home\n\
                 mkdir -p -- \"$RUSTUP_HOME\"\nexport RUSTUP_HOME\n",
            );
        }
        paths.push_selection(&mut text);
        text.push_str(&FACTS.replace("INTERP_MAX", &INTERP_MAX.to_string()));
        Ok(Self(text))
    }

    /// The script text.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
#[path = "doctor_probe_tests.rs"]
mod tests;
