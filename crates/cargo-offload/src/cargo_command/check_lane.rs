//! The check lane of local mbx for a remote command (`docs/target-sync.md`,
//! section "The mbx check lane"). When local mbx would run `check` or
//! `clippy` with `--target-dir <workspace root>/target/check`, the remote
//! Cargo gets the same option, and the target sync fills the lane that
//! local Cargo uses.

use std::{
    env,
    error::Error,
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    io,
    path::Path,
    process::{Command, ExitStatus, Stdio},
};

use offload_core::{
    CargoRoots, CargoRootsError, LaneCandidate, LaneEnv, MbxTargetSettings, TargetArgs,
};

use super::target::TargetCreation;

/// `args` with the check lane of local mbx for a call in `current_dir` of
/// `worktree`, or `None` when local mbx would not use the lane for them.
/// `creation` tells whether local mbx runs the Cargo of this call, and
/// names its program.
///
/// The checks that need no process come first. Then `mbx settings get`
/// reads `target.views` and `target.lanes`: mbx reads them only from its
/// environment variables and its global configuration, never from a file
/// of the workspace. Last, the local `cargo metadata --no-deps` gives the
/// workspace root and the target and build folders. A failed question is
/// an error, because local mbx would fail on it as well.
pub fn with_check_lane(
    args: &[OsString],
    creation: &TargetCreation,
    worktree: &Path,
    current_dir: &Path,
) -> Result<Option<Vec<OsString>>, CheckLaneError> {
    // A non-UTF-8 argument cannot go to the remote host; the command
    // reports it.
    let Some(text) = args
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    let mbx = match creation {
        TargetCreation::Mbx { mbx, .. } => Some(mbx),
        TargetCreation::Plain => None,
    };
    let env = LaneEnv {
        mbx: mbx.is_some(),
        target_dir: ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"]
            .into_iter()
            .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty())),
        build_dir: env::var_os("CARGO_BUILD_BUILD_DIR").is_some(),
    };
    let Some(candidate) = LaneCandidate::find(&text, env) else {
        return Ok(None);
    };
    let mbx = mbx.expect("a candidate needs local mbx, `LaneEnv::mbx`");
    let settings = MbxTargetSettings {
        views: mbx_setting(mbx, "target.views")?,
        lanes: mbx_setting(mbx, "target.lanes")?,
    };
    let lane = candidate.lane(settings, || local_roots(&text), worktree, current_dir)?;
    Ok(lane.map(|lane| lane.insert(args)))
}

/// The boolean setting `key` of local mbx, from its program `mbx`.
fn mbx_setting(mbx: &OsStr, key: &'static str) -> Result<bool, CheckLaneError> {
    let output = Command::new(mbx)
        .args(["settings", "get", key])
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|source| CheckLaneError::MbxSpawn { key, source })?;
    if !output.status.success() {
        return Err(CheckLaneError::Mbx {
            key,
            status: output.status,
        });
    }
    match output.stdout.trim_ascii() {
        b"true" => Ok(true),
        b"false" => Ok(false),
        other => Err(CheckLaneError::MbxValue {
            key,
            value: String::from_utf8_lossy(other).into_owned(),
        }),
    }
}

/// The folders of the workspace of the command `args` from the local
/// `cargo metadata --no-deps`, with the arguments of `args` that move the
/// workspace or the target folder, in the current folder. It runs the
/// Cargo that started this subcommand (`CARGO`), as mbx does.
fn local_roots(args: &[&str]) -> Result<CargoRoots, CheckLaneError> {
    let target_args = TargetArgs::parse("", args.iter().copied())
        .expect("an argument of a command line holds no NUL byte");
    let cargo = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let output = Command::new(cargo)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .args(target_args.metadata_args())
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(CheckLaneError::MetadataSpawn)?;
    if !output.status.success() {
        return Err(CheckLaneError::Metadata(output.status));
    }
    CargoRoots::parse(&output.stdout).map_err(CheckLaneError::MetadataOutput)
}

/// A question about the check lane of local mbx that failed.
#[derive(Debug)]
pub enum CheckLaneError {
    /// `mbx settings get <key>` did not start.
    MbxSpawn {
        key: &'static str,
        source: io::Error,
    },
    /// `mbx settings get <key>` failed; mbx printed the reason.
    Mbx {
        key: &'static str,
        status: ExitStatus,
    },
    /// `mbx settings get <key>` printed no boolean.
    MbxValue { key: &'static str, value: String },
    /// The local `cargo metadata` did not start.
    MetadataSpawn(io::Error),
    /// The local `cargo metadata` failed; Cargo printed the reason.
    Metadata(ExitStatus),
    /// The output of the local `cargo metadata` cannot be read.
    MetadataOutput(CargoRootsError),
}

impl Display for CheckLaneError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("cannot tell whether local mbx runs this command in its check lane: ")?;
        match self {
            Self::MbxSpawn { key, .. } => write!(f, "cannot run `mbx settings get {key}`"),
            Self::Mbx { key, status } => {
                write!(f, "`mbx settings get {key}` failed ({status})")
            }
            Self::MbxValue { key, value } => write!(
                f,
                "`mbx settings get {key}` printed {value:?}, not true or false"
            ),
            Self::MetadataSpawn(_) => f.write_str("cannot run the local `cargo metadata`"),
            Self::Metadata(status) => write!(f, "the local `cargo metadata` failed ({status})"),
            Self::MetadataOutput(error) => error.fmt(f),
        }
    }
}

impl Error for CheckLaneError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::MbxSpawn { source, .. } => Some(source),
            Self::MetadataSpawn(error) => Some(error),
            // Displayed with the inner error, so the chain skips it.
            Self::MetadataOutput(error) => error.source(),
            Self::Mbx { .. } | Self::MbxValue { .. } | Self::Metadata(_) => None,
        }
    }
}
