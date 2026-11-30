//! The script text of the same paths: the method selection before `ready`,
//! the status line, and the start of the command in each method.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    path::{Component, Path, PathBuf},
};

use super::{NamespaceRefusal, PathMethod};
use crate::{
    ProgressWidth, QuoteError, ScriptCleanup, ScriptCommand, ShellWord, Status, WorktreeKey,
    transport::push_command_line,
};

/// Exit code of the namespace setup when an existing part of a local path
/// is a symbolic link or a file on the host. No tool of the setup exits
/// with it: `mount` uses 1 to 64 as powers of two, `unshare` and the
/// coreutils use 1, `sh` uses 126 and 127.
const HOST_PATH_EXIT: u8 = 80;

/// Exit code of the namespace setup when the return to the remote user
/// fails; chosen as [`HOST_PATH_EXIT`].
const MAP_USER_EXIT: u8 = 81;

/// The namespace setup, run as `sh -c <setup> sh <ws> <uid> <gid> <mode>
/// [command...]` inside `unshare --map-root-user --mount`.
///
/// It builds a new root on a `tmpfs` at `<ws>/root`, a folder of the
/// workspace, so it needs no temporary folder on the host. The root holds
/// a recursive bind of each top-level entry of `$mirror` and a copy of each
/// top-level link. `$mirror` is `/`; a test sets another folder, one that
/// holds `.cargo-offload-upper` as described next. A local path whose
/// deepest existing folder is `/` gets its missing folders in the root
/// `tmpfs` before the binds, and so does the mount point
/// `.cargo-offload-upper` of the upper `tmpfs`; the binds skip the names
/// that exist. Inside a namespace of this tool, `/` itself holds
/// `.cargo-offload-upper`, so a nested setup, for example a test of this
/// tool on the remote host, would otherwise bind it and then fail to
/// create its own.
///
/// Any other deepest existing folder gets one overlay (`cover`): the real
/// folder is the lower layer, and the upper and work folders lie in a
/// `tmpfs` of the setup, so one mount covers a folder of any size. The
/// missing folders of the local paths go into the upper layer at once.
/// Then the setup binds back the mounts below the folder, from the mount
/// table before its own mounts, and the remote home when it lies below the
/// folder, so writes there reach the disk. When the folder is the remote
/// home itself, it binds back each entry of the home instead; only new
/// files directly in the home stay in the upper layer. A shallower cover
/// comes first. A part of a local path that is a symbolic link would lead
/// a later step out of the new root, so the setup refuses it. Nothing that
/// the setup creates or binds changes the real filesystem.
///
/// `pivot_root . .` puts the old root on top of the new one, and the lazy
/// unmount of `.` removes it, so the old root needs no folder either; the
/// lazy unmount of the upper `tmpfs` hides it, and the overlays keep it.
/// Mode `probe` stops after a test of the return to the remote user; mode
/// `run` changes to the local work folder and runs the command as the
/// remote user, with `exec` at each step, so the command keeps the process
/// and the process group of the script's asynchronous list.
const SETUP: &str = r#"deepest() {
  deepest=/
  rest=${1#/}
  while [ -n "$rest" ]; do
    part=${rest%%/*}
    case $rest in */*) rest=${rest#*/} ;; *) rest= ;; esac
    next=${deepest%/}/$part
    if [ -L "$next" ]; then return 1; fi
    if [ ! -e "$next" ]; then return 0; fi
    if [ ! -d "$next" ]; then return 1; fi
    deepest=$next
  done
}
cover() {
  n=$((n + 1))
  layer=$upper/$n
  mkdir -- "$layer"
  mkdir -- "$layer/upper"
  mkdir -- "$layer/work"
  mount -t overlay -o "lowerdir=$1,upperdir=$layer/upper,workdir=$layer/work" cargo-offload "$root$1"
  if [ "$dc" = "$1" ] && [ "$lc" != "$1" ]; then
    mkdir -p -- "$root$lc"
  fi
  if [ "$dt" = "$1" ] && [ "$lt" != "$1" ]; then
    mkdir -p -- "$root$lt"
  fi
  printf '%s\n' "$mounts" | while read -r _ _ _ _ mnt _; do
    mnt=$(printf '%b' "$mnt")
    case $mnt in "$1"/*) mount --rbind "$mnt" "$root$mnt" ;; esac
  done
  case $HOME in "$1"/*) mount --rbind "$HOME" "$root$HOME" ;; esac
  if [ "$1" = "$HOME" ]; then
    for entry in "$1"/* "$1"/.[!.]* "$1"/..?*; do
      if [ -L "$entry" ] || [ ! -e "$entry" ]; then continue; fi
      mount --rbind "$entry" "$root$entry"
    done
  fi
}
deepest "$lc" || exit HOST_PATH_EXIT
dc=$deepest
deepest "$lt" || exit HOST_PATH_EXIT
dt=$deepest
mounts=$(cat /proc/self/mountinfo)
mount -t tmpfs -o mode=0755 cargo-offload "$root"
if [ "$dc" = / ]; then
  mkdir -p -- "$root$lc"
fi
if [ "$dt" = / ]; then
  mkdir -p -- "$root$lt"
fi
upper=$root/.cargo-offload-upper
mkdir -- "$upper"
mount -t tmpfs -o mode=0700 cargo-offload "$upper"
for entry in "${mirror%/}"/* "${mirror%/}"/.[!.]* "${mirror%/}"/..?*; do
  if [ ! -e "$entry" ] && [ ! -L "$entry" ]; then continue; fi
  target=$root/${entry##*/}
  if [ -e "$target" ] || [ -L "$target" ]; then continue; fi
  if [ -L "$entry" ]; then
    ln -s -- "$(readlink "$entry")" "$target"
  elif [ -d "$entry" ]; then
    mkdir -- "$target"
    mount --rbind "$entry" "$target"
  else
    touch -- "$target"
    mount --rbind "$entry" "$target"
  fi
done
n=0
c1=
c2=
if [ "$dc" != / ] && [ "$dc" != "$lc" ]; then c1=$dc; fi
if [ "$dt" != / ] && [ "$dt" != "$lt" ] && [ "$dt" != "$c1" ]; then c2=$dt; fi
case $c1 in "$c2"/*) c=$c1; c1=$c2; c2=$c ;; esac
if [ -n "$c1" ]; then cover "$c1"; fi
if [ -n "$c2" ]; then cover "$c2"; fi
mount --rbind "$home" "$root$lc"
mount --rbind "$tree" "$root$lt"
cd -- "$root"
pivot_root . .
umount -l .
umount -l .cargo-offload-upper
if [ "$mode" = probe ]; then
  unshare --user --map-user="$uid" --map-group="$gid" true || exit MAP_USER_EXIT
  exit 0
fi
cd -- "$dir"
exec unshare --user --map-user="$uid" --map-group="$gid" "$@"
"#;

/// The local paths that the remote Cargo of one call sees (D-026), and the
/// script text that selects the path method on the host
/// (`docs/target-sync.md`, section "Same paths").
///
/// The script tries, in order: the mount namespace, the local `CARGO_HOME`
/// path directly, and no local path. It reports the method in the status
/// line `ready` (see [`PathMethod`]). In the namespace, `TMPDIR` is a
/// folder of the call from `mktemp -d /var/tmp/cargo-offload.XXXXXXXX`, on
/// the remote disk and short enough for socket paths below it, so temporary
/// files never land in the memory of an overlay; the exit trap removes it.
/// Without it, Cargo keeps the `TMPDIR` of the host, and the script says so.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::{ClientId, RemoteScript, SamePaths, ScriptCommand, ShellWord, WorktreeKey};
///
/// let key = WorktreeKey::new(ClientId::from_bytes([7; 16]), Path::new("/home/me/project"))?;
/// let paths = SamePaths::new(
///     Path::new("/home/me/.cargo"),
///     Path::new("/home/me/project"),
///     "crates/app",
///     ".cache/cargo-offload",
///     &key,
/// )?;
/// let workspace = format!(".cache/cargo-offload/ws/{}", key.as_str());
/// let script = RemoteScript::builder(
///     ShellWord::home_path(&workspace)?,
///     ShellWord::home_path(&format!("{workspace}/src/crates/app"))?,
///     ScriptCommand::new(ShellWord::quote("cargo")?),
/// )
/// .same_paths(paths)
/// .build();
/// assert!(script.as_str().contains("'CARGO_HOME=/home/me/.cargo' 'cargo'"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct SamePaths {
    /// The local `CARGO_HOME`.
    cargo_home: ShellWord,
    /// `CARGO_HOME=<local CARGO_HOME>`, the argument of `env`.
    cargo_home_env: ShellWord,
    attempt: Attempt,
}

/// Whether the script tries the namespace.
#[derive(Clone, Debug)]
enum Attempt {
    /// It tries the namespace with this setup text.
    Namespace {
        /// The setup text with the paths of the call, as one word.
        setup: ShellWord,
        /// The tool crate folder `<root>/cargo-home`.
        tool_home: ShellWord,
        /// The local worktree, where Cargo in the namespace sees the work
        /// tree.
        worktree: ShellWord,
    },
    /// The two local paths lie inside each other, so one bind would hide
    /// or write into the other.
    Nested,
}

impl SamePaths {
    /// The paths of a command that runs in the folder `relative` of the
    /// local worktree `worktree`, with the local `CARGO_HOME`
    /// `cargo_home`. `remote_root` is the remote state folder relative to
    /// the home folder; the namespace shows the work tree
    /// `<remote_root>/ws/<worktree key>/src` at `worktree`. The script
    /// names every remote folder as a [home path](ShellWord::home_path), so
    /// it stays valid after the script changes to the work folder.
    ///
    /// # Errors
    ///
    /// [`LocalPathError`] when a local path is not absolute, holds `..`,
    /// is `/` itself, or is not valid UTF-8, and when `remote_root` is not
    /// a home path.
    pub fn new(
        cargo_home: &Path,
        worktree: &Path,
        relative: &str,
        remote_root: &str,
        key: &WorktreeKey,
    ) -> Result<Self, LocalPathError> {
        debug_assert!(
            !relative.starts_with('/') && !relative.split('/').any(|part| part == ".."),
            "the caller strips the worktree from a normalized folder"
        );
        let cargo_home = normalized(cargo_home)?;
        let worktree = normalized(worktree)?;
        let quote = |value: &str| {
            ShellWord::quote(value).expect("a normalized path from UTF-8 parts holds no NUL byte")
        };
        let home_path = |rel: &str| {
            ShellWord::home_path(rel).map_err(|source| LocalPathError {
                path: PathBuf::from(remote_root),
                problem: LocalPathProblem::RemotePath(source),
            })
        };
        let nested = |inner: &str, outer: &str| {
            inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let attempt = if nested(&cargo_home, &worktree) || nested(&worktree, &cargo_home) {
            Attempt::Nested
        } else {
            let tool_home = home_path(&format!("{remote_root}/cargo-home"))?;
            let tree = home_path(&format!("{remote_root}/ws/{}/src", key.as_str()))?;
            let dir = if relative.is_empty() {
                worktree.clone()
            } else {
                format!("{worktree}/{relative}")
            };
            let steps = SETUP
                .replace("HOST_PATH_EXIT", &HOST_PATH_EXIT.to_string())
                .replace("MAP_USER_EXIT", &MAP_USER_EXIT.to_string());
            let setup = format!(
                "set -eu\nws=$1 uid=$2 gid=$3 mode=$4\nshift 4\nlc={lc}\nlt={lt}\ndir={dir}\n\
                 home={tool_home}\ntree={tree}\nroot=$ws/root\nmirror=/\n{steps}",
                lc = quote(&cargo_home),
                lt = quote(&worktree),
                dir = quote(&dir),
            );
            Attempt::Namespace {
                setup: quote(&setup),
                tool_home,
                worktree: quote(&worktree),
            }
        };
        Ok(Self {
            cargo_home_env: quote(&format!("CARGO_HOME={cargo_home}")),
            cargo_home: quote(&cargo_home),
            attempt,
        })
    }

    /// Removes the `TMPDIR` of the namespace at the exit of the script.
    pub(crate) fn cleanup(&self) -> Option<ScriptCleanup> {
        match self.attempt {
            Attempt::Namespace { .. } => Some(ScriptCleanup::trusted(
                "if [ -n \"${paths_tmp:-}\" ]; then\n  rm -rf -- \"$paths_tmp\"\nfi\n".to_owned(),
            )),
            Attempt::Nested => None,
        }
    }

    /// The path at which Cargo sees the work tree when the script selects
    /// the namespace: the local worktree.
    pub(crate) const fn namespace_worktree(&self) -> Option<&ShellWord> {
        match &self.attempt {
            Attempt::Namespace { worktree, .. } => Some(worktree),
            Attempt::Nested => None,
        }
    }

    /// The method selection, as a brace group in the script shell after
    /// the after-pack steps: it sets `paths_method` and `paths_reason`. Its
    /// standard output goes to `/dev/null` and its children close
    /// descriptor 9, as for the after-pack steps. The namespace attempt
    /// discards its standard error: the reason word carries the result.
    pub(crate) fn push_selection(&self, text: &mut String) {
        text.push_str("{\npaths_uid=$(id -u)\npaths_gid=$(id -g)\n");
        push_assign(text, "paths_method", PathMethod::UNMIRRORED);
        match &self.attempt {
            Attempt::Namespace {
                setup, tool_home, ..
            } => {
                text.push_str(&format!(
                    "mkdir -p -- \"$ws/root\" {tool_home}\npaths_setup={setup}\n"
                ));
                text.push_str("if ! command -v unshare >/dev/null 2>&1; then\n  ");
                push_assign(text, "paths_reason", NamespaceRefusal::NoUnshare.word());
                text.push_str(
                    "elif ! unshare --map-root-user --mount --propagation=unchanged true \
                     </dev/null 2>/dev/null; then\n  ",
                );
                push_assign(text, "paths_reason", NamespaceRefusal::UserNamespace.word());
                text.push_str(
                    "else\n  paths_rc=0\n  unshare --map-root-user --mount sh -c \"$paths_setup\" \
                     sh \"$ws\" \"$paths_uid\" \"$paths_gid\" probe </dev/null 2>/dev/null \
                     || paths_rc=$?\n  case $paths_rc in\n  0) ",
                );
                push_assign(text, "paths_method", PathMethod::NAMESPACE);
                for (code, refusal) in [
                    (HOST_PATH_EXIT.to_string(), NamespaceRefusal::HostPath),
                    (MAP_USER_EXIT.to_string(), NamespaceRefusal::MapUser),
                    ("*".to_owned(), NamespaceRefusal::Mount),
                ] {
                    text.push_str(&format!("  ;;\n  {code}) "));
                    push_assign(text, "paths_reason", refusal.word());
                }
                text.push_str("  ;;\n  esac\nfi\n");
                push_namespace_tmpdir(text);
            }
            Attempt::Nested => {
                push_assign(text, "paths_reason", NamespaceRefusal::NestedPaths.word());
            }
        }
        // The direct method: the local CARGO_HOME is the remote one, or it
        // is (or can be created in) a folder of the remote user.
        let cargo_home = &self.cargo_home;
        text.push_str(&format!(
            "if [ \"$paths_method\" = {unmirrored} ]; then
  paths_dir={cargo_home}
  while [ ! -e \"$paths_dir\" ] && [ ! -L \"$paths_dir\" ]; do
    paths_dir=${{paths_dir%/*}}
    paths_dir=${{paths_dir:-/}}
  done
  if [ {cargo_home} = \"${{CARGO_HOME:-$HOME/.cargo}}\" ] || {{ [ -d \"$paths_dir\" ] && [ -w \"$paths_dir\" ] && [ -n \"$(find \"$paths_dir\" -prune -user \"$paths_uid\" 2>/dev/null)\" ]; }}; then
    if mkdir -p -- {cargo_home} 2>/dev/null; then
      paths_method={direct}
    fi
  fi
fi
}} >/dev/null 9>&-
",
            unmirrored = PathMethod::UNMIRRORED,
            direct = PathMethod::DIRECT,
        ));
    }

    /// Prints the status line `ready` with the selected method.
    pub(crate) fn push_status(&self, text: &mut String) {
        let namespace = ShellWord::quote(&Status::Ready(Some(PathMethod::Namespace)).to_string())
            .expect("status lines hold no NUL byte");
        let ready = ShellWord::quote(Status::READY).expect("status lines hold no NUL byte");
        text.push_str(&format!(
            "if [ \"$paths_method\" = {} ]; then\n  printf '%s\\n' {namespace}\nelse\n  \
             printf '%s %s %s\\n' {ready} \"$paths_method\" \"$paths_reason\"\nfi\n",
            PathMethod::NAMESPACE
        ));
    }

    /// Starts `prefix` and `command` as the asynchronous list of the
    /// script, in the selected method, with a progress bar `progress`
    /// wide; `redirects` follow the command.
    pub(crate) fn push_launch(
        &self,
        text: &mut String,
        prefix: Option<&ScriptCommand>,
        progress: ProgressWidth,
        command: &ScriptCommand,
        redirects: &str,
    ) {
        let push_command = |text: &mut String, env: Option<&ShellWord>| {
            push_command_line(text, prefix, progress, env, command);
            text.push_str(redirects);
            text.push_str(" & ;;\n");
        };
        text.push_str("case $paths_method in\n");
        if let Attempt::Namespace { .. } = self.attempt {
            text.push_str(&format!(
                "{}) unshare --map-root-user --mount sh -c \"$paths_setup\" \
                 sh \"$ws\" \"$paths_uid\" \"$paths_gid\" run ",
                PathMethod::NAMESPACE
            ));
            push_command(text, Some(&self.cargo_home_env));
        }
        text.push_str(PathMethod::DIRECT);
        text.push_str(") ");
        push_command(text, Some(&self.cargo_home_env));
        text.push_str("*) ");
        push_command(text, None);
        text.push_str("esac\n");
    }
}

/// With the namespace, creates the `TMPDIR` of the call in `/var/tmp`, on
/// the remote disk (`/tmp` is often a `tmpfs`), and exports it for the
/// command. The path stays short: `nix develop` and mbx put their folders
/// and a socket below it, and a socket path has at most 108 bytes. When
/// `mktemp` fails, the command keeps the `TMPDIR` of the host, and the
/// script says so once on standard error. The exit trap removes the folder
/// through `paths_tmp`.
fn push_namespace_tmpdir(text: &mut String) {
    text.push_str(&format!(
        "paths_tmp=
if [ \"$paths_method\" = {namespace} ]; then
  if paths_tmp=$(mktemp -d /var/tmp/cargo-offload.XXXXXXXX 2>/dev/null); then
    TMPDIR=$paths_tmp
    export TMPDIR
  else
    paths_tmp=
    echo 'cargo-offload: cannot create a temporary folder in /var/tmp; Cargo in the namespace uses the default TMPDIR of the host' >&2
  fi
fi
",
        namespace = PathMethod::NAMESPACE,
    ));
}

/// `name` is a fixed variable name and `value` a fixed word of this
/// module, so neither needs quotes.
fn push_assign(text: &mut String, name: &str, value: &str) {
    debug_assert!(
        value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'-'),
        "method and reason words are fixed lowercase words"
    );
    text.push_str(&format!("{name}={value}\n"));
}

/// `path` as an absolute path of UTF-8 parts without `.`, `..`, empty
/// parts, and a trailing `/`. Cargo joins file names to its `CARGO_HOME`
/// as a path, so these forms name the same files.
fn normalized(path: &Path) -> Result<String, LocalPathError> {
    let error = |problem| LocalPathError {
        path: path.to_path_buf(),
        problem,
    };
    if !path.is_absolute() {
        return Err(error(LocalPathProblem::Relative));
    }
    let mut text = String::new();
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(part) => {
                let part = part.to_str().ok_or(error(LocalPathProblem::NotUtf8))?;
                text.push('/');
                text.push_str(part);
            }
            Component::ParentDir => return Err(error(LocalPathProblem::ParentFolder)),
            Component::Prefix(_) => {
                debug_assert!(false, "Unix paths have no prefix");
                return Err(error(LocalPathProblem::Relative));
            }
        }
    }
    if text.is_empty() {
        return Err(error(LocalPathProblem::Root));
    }
    if text.contains('\0') {
        return Err(error(LocalPathProblem::Nul));
    }
    Ok(text)
}

/// A path that cannot be mirrored on the remote host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalPathError {
    path: PathBuf,
    problem: LocalPathProblem,
}

/// What is wrong with the path of a [`LocalPathError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalPathProblem {
    /// The path is not absolute.
    Relative,
    /// The path holds `..`, so its text and the folder it names can differ.
    ParentFolder,
    /// The path is `/` itself.
    Root,
    /// The path is not valid UTF-8.
    NotUtf8,
    /// The path holds a NUL byte.
    Nul,
    /// A remote folder is not a [home path](ShellWord::home_path).
    RemotePath(QuoteError),
}

impl LocalPathError {
    /// The path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What is wrong with it.
    #[must_use]
    pub const fn problem(&self) -> LocalPathProblem {
        self.problem
    }
}

impl Display for LocalPathError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let problem = match self.problem {
            LocalPathProblem::Relative => "is not absolute",
            LocalPathProblem::ParentFolder => "holds `..`",
            LocalPathProblem::Root => "is the root folder",
            LocalPathProblem::NotUtf8 => "is not valid UTF-8",
            LocalPathProblem::Nul => "holds a NUL byte",
            LocalPathProblem::RemotePath(_) => "cannot go into the remote script",
        };
        write!(
            f,
            "the path {} {problem}, so the remote host cannot show it",
            self.path.display()
        )
    }
}

impl Error for LocalPathError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.problem {
            LocalPathProblem::RemotePath(source) => Some(source),
            LocalPathProblem::Relative
            | LocalPathProblem::ParentFolder
            | LocalPathProblem::Root
            | LocalPathProblem::NotUtf8
            | LocalPathProblem::Nul => None,
        }
    }
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
