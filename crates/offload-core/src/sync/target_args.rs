//! The arguments of a Cargo command that decide its target folder (D-040),
//! and the check lane of mbx, which adds a `--target-dir` to `check` and
//! `clippy` (`docs/target-sync.md`, section "The mbx check lane").

use std::{
    error::Error,
    ffi::OsString,
    fmt::{self, Display, Formatter},
    path::{Component, Path, PathBuf},
};

use serde_json::Value;

use crate::{QuoteError, ShellWord};

/// The arguments of a Cargo command before its first `--` that move the
/// target folder or the workspace (D-040).
///
/// - `--manifest-path`, `--config`, and `-Z`, in both the two-word form and
///   the joined form (`--config=k=v`, `-Zflag`), go to `cargo metadata`, in
///   their order. Each `--config` counts, as Cargo merges them all.
/// - `--target-dir` names the folder itself, as `cargo metadata` has no
///   such option. A relative folder is relative to the folder of the call;
///   with more than one, the last counts.
///
/// ```
/// use offload_core::TargetArgs;
///
/// let args = TargetArgs::parse(
///     "crates/app",
///     ["build", "--config", "build.jobs=2", "--target-dir=out", "--", "-Zx"],
/// )?;
/// assert_eq!(args.metadata_args().len(), 2);
/// assert_eq!(args.target_dir(), Some("crates/app/out"));
/// # Ok::<(), offload_core::QuoteError>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetArgs {
    /// Each one checked for a NUL byte, so it can be quoted.
    metadata: Vec<String>,
    target_dir: Option<String>,
}

impl TargetArgs {
    /// The options that take a value and go to `cargo metadata`.
    const METADATA_OPTIONS: [&str; 3] = ["--manifest-path", "--config", "-Z"];
    const TARGET_DIR: &str = "--target-dir";

    /// Reads the arguments `args` of a command that runs in `current`, the
    /// folder of the call relative to the worktree (empty at its top).
    /// An option without its value is left out; Cargo reports it.
    ///
    /// # Errors
    ///
    /// [`QuoteError::Nul`] when a forwarded argument holds a NUL byte.
    pub fn parse<'a>(
        current: &str,
        args: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, QuoteError> {
        debug_assert!(
            !current.starts_with('/'),
            "the folder of the call is relative to the worktree"
        );
        let mut parsed = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                break;
            }
            if let Some(dir) = Self::value_of(Self::TARGET_DIR, arg, &mut args) {
                parsed.target_dir = Some(Self::below(current, dir)?);
            } else if Self::METADATA_OPTIONS.contains(&arg) {
                if let Some(value) = args.next() {
                    ShellWord::quote(arg)?;
                    ShellWord::quote(value)?;
                    parsed.metadata.extend([arg.to_owned(), value.to_owned()]);
                }
            } else if Self::METADATA_OPTIONS
                .iter()
                .any(|option| Self::is_joined(option, arg))
            {
                ShellWord::quote(arg)?;
                parsed.metadata.push(arg.to_owned());
            }
        }
        Ok(parsed)
    }

    /// The value of `option` when `arg` is the option: the next argument,
    /// or the part after `=`.
    fn value_of<'a>(
        option: &str,
        arg: &'a str,
        rest: &mut impl Iterator<Item = &'a str>,
    ) -> Option<&'a str> {
        if arg == option {
            return rest.next();
        }
        arg.strip_prefix(option)?.strip_prefix('=')
    }

    /// Whether `arg` is `option` with its value joined: `--opt=value`, or
    /// `-Zvalue` for the short option.
    fn is_joined(option: &str, arg: &str) -> bool {
        arg.strip_prefix(option).is_some_and(|rest| {
            if option.starts_with("--") {
                rest.starts_with('=')
            } else {
                !rest.is_empty()
            }
        })
    }

    /// `dir` as Cargo resolves it from `current`: absolute as it is, else
    /// relative to the worktree.
    fn below(current: &str, dir: &str) -> Result<String, QuoteError> {
        let path = if dir.starts_with('/') || current.is_empty() {
            dir.to_owned()
        } else {
            format!("{current}/{dir}")
        };
        // Checked here, so the report step can quote it without a failure.
        ShellWord::quote(&path)?;
        Ok(path)
    }

    /// The arguments for `cargo metadata`, each one free of NUL bytes.
    #[inline]
    #[must_use]
    pub fn metadata_args(&self) -> &[String] {
        &self.metadata
    }

    /// The arguments of [`TargetArgs::metadata_args`] without
    /// `--manifest-path`, for `cargo metadata` of another manifest.
    #[must_use]
    pub fn config_args(&self) -> Vec<&str> {
        let manifest = Self::METADATA_OPTIONS[0];
        let mut args = Vec::with_capacity(self.metadata.len());
        let mut words = self.metadata.iter().map(String::as_str);
        while let Some(word) = words.next() {
            if Self::METADATA_OPTIONS.contains(&word) {
                // `parse` keeps the two-word form only with its value.
                let value = words.next();
                if word != manifest {
                    args.push(word);
                    args.extend(value);
                }
            } else if !Self::is_joined(manifest, word) {
                args.push(word);
            }
        }
        args
    }

    /// The folder of `--target-dir`: absolute, or relative to the worktree.
    /// It may hold `.` and `..`.
    #[inline]
    #[must_use]
    pub fn target_dir(&self) -> Option<&str> {
        self.target_dir.as_deref()
    }
}

/// The facts of the local environment, besides the arguments, that decide
/// whether local mbx runs a command in its check lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaneEnv {
    /// Local mbx runs the Cargo of this call and places its target: mbx
    /// sets `MBX_TARGET_DIR` for the subcommands that its Cargo starts.
    pub mbx: bool,
    /// `CARGO_TARGET_DIR` or `CARGO_BUILD_TARGET_DIR` names a folder. The
    /// caller chose the target folder, so mbx places none.
    pub target_dir: bool,
    /// `CARGO_BUILD_BUILD_DIR` is set. Cargo keeps its lock in the build
    /// folder, which a lane cannot move.
    pub build_dir: bool,
}

/// The settings of local mbx that decide its check lane, from `mbx settings
/// get`. mbx reads both from its environment variables and its global
/// configuration only, never from a file of the workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MbxTargetSettings {
    /// `target.views`: mbx places the target folder, the condition of
    /// `placement_candidate` and `place` (`crates/mbx/src/target.rs:791`,
    /// `target.rs:839`). Without a placed target, mbx gives no lane.
    pub views: bool,
    /// `target.lanes`: mbx gives `check` and `clippy` their lane.
    pub lanes: bool,
}

/// A command that local mbx may run in its check lane: it meets every
/// condition of mbx 1.31.0 (`check_lane`, `crates/mbx/src/cli/cargo.rs:778-808`)
/// that needs no other process. [`LaneCandidate::lane`] checks the rest.
///
/// ```
/// use std::{convert::Infallible, ffi::OsString, path::Path};
///
/// use offload_core::{CargoRoots, LaneCandidate, LaneEnv, MbxTargetSettings};
///
/// let env = LaneEnv { mbx: true, target_dir: false, build_dir: false };
/// let args = ["clippy", "-p", "app", "--", "-D", "warnings"];
/// let candidate = LaneCandidate::find(&args, env).expect("clippy can use the lane");
/// let roots = CargoRoots::parse(
///     br#"{"workspace_root":"/w","target_directory":"/w/target","build_directory":"/w/target"}"#,
/// )?;
/// let settings = MbxTargetSettings { views: true, lanes: true };
/// let lane = candidate
///     .lane(settings, || Ok::<_, Infallible>(roots), Path::new("/w"), Path::new("/w/crates/app"))
///     .unwrap_or_else(|never| match never {})
///     .expect("the target is `target` of the workspace root");
/// let args: Vec<OsString> = args.iter().map(OsString::from).collect();
/// assert_eq!(lane.insert(&args)[..3], ["clippy", "--target-dir", "../../target/check"]);
/// # Ok::<(), offload_core::CargoRootsError>(())
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaneCandidate {
    /// The index of the subcommand among the arguments.
    subcommand: usize,
}

impl LaneCandidate {
    /// The subcommands that mbx sends to the lane after Cargo expanded the
    /// aliases, and `c`, the built-in alias of `check`. Cargo offers no
    /// stable interface to the `[alias]` table of its configuration, so an
    /// alias of the user does not count.
    const SUBCOMMANDS: [&str; 3] = ["check", "clippy", "c"];

    /// The candidate in `args`, the arguments of `cargo`, in the
    /// environment `env`. Before the first `--`, the arguments must name
    /// no `--target-dir`, no `-C` or `--directory`, and no `--config` that
    /// sets the target or the build folder, includes other files, or names
    /// a file: mbx reads such configuration and leaves the command out of
    /// the lane (`build_dir_named_in`, `cargo_config_may_set_target_dir`).
    /// A `-C` moves the folder that a relative lane counts from.
    #[must_use]
    pub fn find(args: &[&str], env: LaneEnv) -> Option<Self> {
        if !env.mbx || env.target_dir || env.build_dir {
            return None;
        }
        let subcommand = subcommand_at(args)?;
        if !Self::SUBCOMMANDS.contains(&args[subcommand]) {
            return None;
        }
        let mut cargo_args = args.iter().copied().take_while(|arg| *arg != "--");
        while let Some(arg) = cargo_args.next() {
            let config = match arg {
                "--config" => cargo_args.next(),
                _ => arg.strip_prefix("--config="),
            };
            if config.is_some_and(config_moves_target) || names_folder(arg) {
                return None;
            }
        }
        Some(Self { subcommand })
    }

    /// The lane of the command when local mbx places its target and gives
    /// lanes (`settings`), local Cargo puts the target at `target` of the
    /// workspace root with no separate build folder (`roots`), and the
    /// workspace root lies in `worktree`. `current` is the folder of the
    /// call; both are absolute local paths. Like mbx, it asks Cargo for
    /// `roots` last, and only when both settings are on.
    ///
    /// # Errors
    ///
    /// The error of `roots`.
    pub fn lane<E>(
        self,
        settings: MbxTargetSettings,
        roots: impl FnOnce() -> Result<CargoRoots, E>,
        worktree: &Path,
        current: &Path,
    ) -> Result<Option<CheckLane>, E> {
        if !settings.views || !settings.lanes {
            return Ok(None);
        }
        let roots = roots()?;
        let separate_build_dir = roots
            .build_dir
            .as_ref()
            .is_some_and(|build_dir| *build_dir != roots.target_dir);
        if separate_build_dir || roots.target_dir != roots.workspace_root.join("target") {
            return Ok(None);
        }
        Ok(self.lane_in(&roots.workspace_root, worktree, current))
    }

    /// The lane below `workspace_root`, relative to `current`, as Cargo
    /// resolves the option, so it names the lane in every path method of
    /// the remote host. `None` outside `worktree`.
    fn lane_in(self, workspace_root: &Path, worktree: &Path, current: &Path) -> Option<CheckLane> {
        let up = plain_names(current.strip_prefix(worktree).ok()?)?;
        let down = plain_names(workspace_root.strip_prefix(worktree).ok()?)?;
        let mut dir = "../".repeat(up.len());
        for name in down {
            dir.push_str(name);
            dir.push('/');
        }
        dir.push_str(CheckLane::DIR);
        Some(CheckLane {
            at: self.subcommand + 1,
            dir,
        })
    }
}

/// The index of the subcommand in `args`, as mbx 1.31.0 finds it
/// (`cargo_subcommand_at`, `crates/mbx/src/cli/launch.rs:160-176`): the
/// first argument that is no option, skipping the values of the global
/// options that take one.
///
/// ```
/// use offload_core::subcommand_at;
///
/// let args = ["--color", "always", "test"];
/// assert_eq!(subcommand_at(&args), Some(2));
/// ```
pub fn subcommand_at(args: &[&str]) -> Option<usize> {
    let mut indexed = args.iter().enumerate();
    while let Some((index, arg)) = indexed.next() {
        match *arg {
            "--" => return None,
            "--color" | "--config" | "-Z" | "-C" | "--directory" => {
                indexed.next()?;
            }
            arg if !arg.starts_with('-') && !arg.starts_with('+') => return Some(index),
            _ => {}
        }
    }
    None
}

/// Whether the `--config` value `value` can set the target or the build
/// folder: a file (no `=`), anything about `build-dir`, `build.target-dir`,
/// or `include`.
fn config_moves_target(value: &str) -> bool {
    match value.split_once('=') {
        None => true,
        Some((key, _)) => {
            value.contains("build-dir") || matches!(key.trim(), "build.target-dir" | "include")
        }
    }
}

/// Whether the Cargo argument `arg` names the target folder or the folder
/// of the call.
fn names_folder(arg: &str) -> bool {
    arg == "--target-dir"
        || arg.starts_with("--target-dir=")
        || arg.starts_with("-C")
        || arg == "--directory"
        || arg.starts_with("--directory=")
}

/// The names of the relative path `path`, when it has only plain UTF-8
/// names.
fn plain_names(path: &Path) -> Option<Vec<&str>> {
    path.components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str(),
            Component::Prefix(_)
            | Component::RootDir
            | Component::CurDir
            | Component::ParentDir => None,
        })
        .collect()
}

/// The check lane of a command. mbx 1.31.0 adds `--target-dir <workspace
/// root>/target/check` right after the subcommand, ahead of the arguments
/// for the compiler, so `cargo clippy` passes it on to the `cargo check`
/// that it runs (`lane_cargo_arguments`, `crates/mbx/src/cli/cargo.rs:749-758`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckLane {
    /// The index of the argument after the subcommand.
    at: usize,
    /// The lane, relative to the folder of the call.
    dir: String,
}

impl CheckLane {
    /// The lane below the workspace root (`CHECK_LANE_TARGET_DIR`,
    /// `crates/mbx/src/cli/mod.rs:43`).
    const DIR: &str = "target/check";

    /// The lane, relative to the folder of the call.
    #[inline]
    #[must_use]
    pub fn dir(&self) -> &str {
        &self.dir
    }

    /// `args`, the arguments that [`LaneCandidate::find`] read, with
    /// `--target-dir <lane>` right after the subcommand.
    #[must_use]
    pub fn insert(&self, args: &[OsString]) -> Vec<OsString> {
        assert!(
            self.at <= args.len(),
            "the lane comes from these arguments, which hold the subcommand before `at`"
        );
        let mut inserted = Vec::with_capacity(args.len() + 2);
        inserted.extend_from_slice(&args[..self.at]);
        inserted.push(OsString::from("--target-dir"));
        inserted.push(OsString::from(&self.dir));
        inserted.extend_from_slice(&args[self.at..]);
        inserted
    }
}

/// The folders that local Cargo reports for the workspace of a command:
/// the output of `cargo metadata --no-deps --format-version 1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CargoRoots {
    workspace_root: PathBuf,
    target_dir: PathBuf,
    /// `None` from a Cargo without a build folder.
    build_dir: Option<PathBuf>,
}

impl CargoRoots {
    /// Reads `workspace_root`, `target_directory`, and `build_directory`
    /// from the output `json` of `cargo metadata`.
    ///
    /// # Errors
    ///
    /// [`CargoRootsError`] when `json` is not JSON, or names no workspace
    /// root or target folder.
    pub fn parse(json: &[u8]) -> Result<Self, CargoRootsError> {
        let metadata: Value = serde_json::from_slice(json).map_err(CargoRootsError::Json)?;
        let path = |key| metadata.get(key).and_then(Value::as_str).map(PathBuf::from);
        Ok(Self {
            workspace_root: path("workspace_root")
                .ok_or(CargoRootsError::Shape("no string `workspace_root`"))?,
            target_dir: path("target_directory")
                .ok_or(CargoRootsError::Shape("no string `target_directory`"))?,
            build_dir: path("build_directory"),
        })
    }
}

/// An output of `cargo metadata` that [`CargoRoots::parse`] cannot read.
#[derive(Debug)]
pub enum CargoRootsError {
    /// The output is not JSON.
    Json(serde_json::Error),
    /// The JSON is not in the shape of Cargo's metadata.
    Shape(&'static str),
}

impl Display for CargoRootsError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(_) => f.write_str("the output of `cargo metadata` is not JSON"),
            Self::Shape(problem) => write!(f, "the output of `cargo metadata` has {problem}"),
        }
    }
}

impl Error for CargoRootsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Json(source) => Some(source),
            Self::Shape(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "target_args_tests.rs"]
mod tests;
