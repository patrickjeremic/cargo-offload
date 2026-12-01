//! The script text of the same paths: the method selection before `ready`,
//! the status line, and the start of the command in each method.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    path::{Component, Path, PathBuf},
};

use super::{NamespaceRefusal, PathMethod};
use crate::{
    CargoBuildEnv, ProgressWidth, QuoteError, ScriptCleanup, ScriptCommand, ShellWord, Status,
    WorktreeKey, transport::push_command_line,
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
/// The setup text starts with the mirrored paths: `np` pairs of a local
/// path `l<i>` and the remote folder `r<i>` that the namespace shows
/// there: the local `CARGO_HOME`, the local worktree, optionally the local
/// `RUSTUP_HOME` in plain mode, and each folder of the outside paths.
/// `pair <i>` reads pair `i` into `l`, `r`, and `d`, its deepest existing
/// folder. A rustup path that already equals the remote one is skipped.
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
/// Any other deepest existing folder gets one overlay (`cover`), once for
/// all paths that share it: the real folder is the lower layer, and the
/// upper and work folders lie in a `tmpfs` of the setup, so one mount
/// covers a folder of any size. The missing folders of the local paths go
/// into the upper layer at once. Then the setup binds back the mounts
/// below the folder, from the mount table before its own mounts, and the
/// remote home when it lies below the folder, so writes there reach the
/// disk. When the folder is the remote home itself, it binds back each
/// entry of the home instead; only new files directly in the home stay in
/// the upper layer. A shallower cover comes first, the shortest path of
/// the rest each time, because an overlay hides the covers below it. A
/// part of a local path that is a symbolic link would lead a later step
/// out of the new root, so the setup refuses it. Nothing that the setup
/// creates or binds changes the real filesystem.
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
pair() {
  eval "l=\$l$1 r=\$r$1 d=\$d$1"
}
cover() {
  n=$((n + 1))
  layer=$upper/$n
  mkdir -- "$layer"
  mkdir -- "$layer/upper"
  mkdir -- "$layer/work"
  mount -t overlay -o "lowerdir=$1,upperdir=$layer/upper,workdir=$layer/work" cargo-offload "$root$1"
  k=1
  while [ "$k" -le "$np" ]; do
    pair "$k"
    k=$((k + 1))
    if [ "$d" = "$1" ] && [ "$l" != "$1" ]; then
      mkdir -p -- "$root$l"
    fi
  done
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
k=1
while [ "$k" -le "$np" ]; do
  eval "l=\$l$k r=\$r$k"
  if [ "$l" = "$r" ]; then
    eval "d$k=\$l"
  else
    deepest "$l" || exit HOST_PATH_EXIT
    eval "d$k=\$deepest"
  fi
  k=$((k + 1))
done
mounts=$(cat /proc/self/mountinfo)
mount -t tmpfs -o mode=0755 cargo-offload "$root"
k=1
while [ "$k" -le "$np" ]; do
  pair "$k"
  k=$((k + 1))
  if [ "$d" = / ]; then
    mkdir -p -- "$root$l"
  fi
done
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
nc=0
k=1
while [ "$k" -le "$np" ]; do
  pair "$k"
  k=$((k + 1))
  if [ "$l" = "$r" ] || [ "$d" = / ] || [ "$d" = "$l" ]; then continue; fi
  j=1
  while [ "$j" -le "$nc" ]; do
    eval "c=\$c$j"
    if [ "$c" = "$d" ]; then break; fi
    j=$((j + 1))
  done
  if [ "$j" -gt "$nc" ]; then
    nc=$((nc + 1))
    eval "c$nc=\$d"
  fi
done
while [ "$nc" -gt 0 ]; do
  best=1
  j=2
  while [ "$j" -le "$nc" ]; do
    eval "c=\$c$j b=\$c$best"
    if [ "${#c}" -lt "${#b}" ]; then best=$j; fi
    j=$((j + 1))
  done
  eval "c=\$c$best c$best=\$c$nc"
  nc=$((nc - 1))
  cover "$c"
done
k=1
while [ "$k" -le "$np" ]; do
  pair "$k"
  k=$((k + 1))
  if [ "$l" != "$r" ]; then
    mount --rbind "$r" "$root$l"
  fi
done
if [ -n "${paths_rustup_local:-}" ] && [ "$paths_rustup_local" != "$paths_rustup_remote" ]; then
  RUSTUP_HOME=$paths_rustup_local
  paths_first=${PATH%%:*}
  case $paths_first in
    "$paths_rustup_remote"/*)
      PATH=$paths_rustup_local${paths_first#"$paths_rustup_remote"}:$PATH
      ;;
  esac
  export RUSTUP_HOME PATH
fi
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
/// use std::path::{Path, PathBuf};
///
/// use offload_core::{ClientId, RemoteScript, SamePaths, ScriptCommand, ShellWord, WorktreeKey};
///
/// let key = WorktreeKey::new(ClientId::from_bytes([7; 16]), Path::new("/home/me/project"))?;
/// let paths = SamePaths::new(
///     Path::new("/home/me/.cargo"),
///     Some(Path::new("/home/me/.rustup")),
///     Path::new("/home/me/project"),
///     &[PathBuf::from("/home/me/lib")],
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
    /// Two local paths lie inside each other, so one bind would hide or
    /// write into the other.
    Nested,
}

impl SamePaths {
    /// The paths of a command that runs in the folder `relative` of the
    /// local worktree `worktree`, with the local `CARGO_HOME`
    /// `cargo_home`, and the folders `outside` of the outside paths. In
    /// plain mode with a rustup Cargo, `rustup_home` is its local
    /// `RUSTUP_HOME`; the namespace binds the remote rustup home selected
    /// by the plain-mode steps there and sets `RUSTUP_HOME` and the
    /// toolchain `PATH` to the mirrored path. Equal local and remote paths
    /// need no mount or environment change. Nix mode and a non-rustup
    /// Cargo pass `None`.
    /// `remote_root` is the remote state folder relative to the home
    /// folder; the namespace shows the work tree
    /// `<remote_root>/ws/<worktree key>/src` at `worktree`, and each
    /// outside folder from `<remote_root>/ws/<worktree key>/outside` at its
    /// local path. The script names every remote folder as a [home
    /// path](ShellWord::home_path), so it stays valid after the script
    /// changes to the work folder.
    ///
    /// # Errors
    ///
    /// [`LocalPathError`] when a local path is not absolute, holds `..`,
    /// is `/` itself, or is not valid UTF-8, and when `remote_root` is not
    /// a home path.
    pub fn new(
        cargo_home: &Path,
        rustup_home: Option<&Path>,
        worktree: &Path,
        outside: &[PathBuf],
        relative: &str,
        remote_root: &str,
        key: &WorktreeKey,
    ) -> Result<Self, LocalPathError> {
        debug_assert!(
            !relative.starts_with('/') && !relative.split('/').any(|part| part == ".."),
            "the caller strips the worktree from a normalized folder"
        );
        let cargo_home = normalized(cargo_home)?;
        let rustup_home = rustup_home.map(normalized).transpose()?;
        let worktree = normalized(worktree)?;
        let outside = outside
            .iter()
            .map(|folder| normalized(folder))
            .collect::<Result<Vec<_>, _>>()?;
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
        let locals: Vec<&str> = [cargo_home.as_str(), worktree.as_str()]
            .into_iter()
            .chain(rustup_home.as_deref())
            .chain(outside.iter().map(String::as_str))
            .collect();
        let any_nested = locals.iter().enumerate().any(|(i, inner)| {
            locals
                .iter()
                .enumerate()
                .any(|(j, outer)| i != j && nested(inner, outer))
        });
        let attempt = if any_nested {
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
            let mut pairs = format!(
                "np={}\nl1={}\nr1={tool_home}\nl2={}\nr2={tree}\n",
                2 + usize::from(rustup_home.is_some()) + outside.len(),
                quote(&cargo_home),
                quote(&worktree),
            );
            if let Some(rustup_home) = &rustup_home {
                let rustup_home = quote(rustup_home);
                pairs.push_str(&format!(
                    "paths_rustup_local={rustup_home}\n\
                     paths_rustup_remote=${{RUSTUP_HOME:-$HOME/.rustup}}\n\
                     l3={rustup_home}\nr3=$paths_rustup_remote\n"
                ));
            }
            let first_outside = 3 + usize::from(rustup_home.is_some());
            for (index, folder) in outside.iter().enumerate() {
                let folder = quote(folder);
                let number = index + first_outside;
                pairs.push_str(&format!(
                    "l{number}={folder}\nr{number}=$ws/outside{folder}\n"
                ));
            }
            let setup = format!(
                "set -eu\nws=$1 uid=$2 gid=$3 mode=$4\nshift 4\n{pairs}dir={dir}\n\
                 root=$ws/root\nmirror=/\n{steps}",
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
        build_env: &CargoBuildEnv,
        command: &ScriptCommand,
        redirects: &str,
    ) {
        let push_command = |text: &mut String, env: Option<&ShellWord>| {
            push_command_line(text, prefix, progress, build_env, env, command);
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
