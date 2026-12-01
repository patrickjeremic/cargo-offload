//! The facts of this machine for `cargo offload doctor`: its tools, its
//! agent, and the project of the current folder with its local target.

use std::{
    env,
    error::Error,
    ffi::OsStr,
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use offload_core::{AgentKeys, BuildScriptEnv, RepositoryKey, TargetUnit, ToolState, WorktreeKey};

use super::checks::{EnvCheck, LocalFacts, LocalTool, MbxFacts, Project};
use crate::{
    cargo_command::{LocalTarget, TargetCreation, local_rustup_home},
    local_state::{load_or_create_client_id, state_dir},
    nix::{EnvMode, NixSystem},
    sync::snapshot::Repository,
};

/// The file that marks a profile folder of a target (Cargo's build lock).
const PROFILE_MARK: &str = ".cargo-lock";

/// The file that mbx writes into each profile folder whose build scripts
/// it wraps (`docs/target-sync.md`, section "What syncs").
const MBX_LAUNCHER_ROOT: &str = ".mbx-launcher-root";

/// The facts of this machine, from `current_dir`, and the worktree of the
/// current folder when it lies in one.
pub fn gather(current_dir: &Path) -> (LocalFacts, Option<PathBuf>) {
    let repository = repository(current_dir, || Command::new("git"));
    let mode = repository
        .as_ref()
        .and_then(|repository| EnvMode::detect(repository.worktree()).ok());
    let mut tools = vec![
        (LocalTool::Git, tool_state("git", "--version")),
        (LocalTool::Rsync, tool_state("rsync", "--version")),
        (LocalTool::Ssh, tool_state("ssh", "-V")),
    ];
    if matches!(mode, Some(EnvMode::Nix(_))) {
        tools.push((LocalTool::Nix, tool_state("nix", "--version")));
    }
    let project = match (&repository, mode) {
        (Some(repository), Some(mode)) => {
            let (env, launcher) = tracked_env(repository);
            let in_dev_shell = launcher || env::var_os("MBX_TARGET_DIR").is_some();
            match mode {
                EnvMode::Nix(_) => Project::Nix {
                    mbx: MbxFacts {
                        in_dev_shell,
                        managed_target: fs::symlink_metadata(repository.worktree().join("target"))
                            .is_ok_and(|metadata| metadata.file_type().is_symlink()),
                    },
                    env,
                },
                EnvMode::Plain => Project::Plain {
                    env,
                    rustup_home: local_rustup_home(
                        env::var_os("RUSTUP_HOME"),
                        env::var_os("HOME"),
                        env::var_os("CARGO")
                            .as_deref()
                            .unwrap_or_else(|| OsStr::new("cargo")),
                        env::var_os("PATH"),
                        current_dir,
                    ),
                },
            }
        }
        _ => Project::Outside,
    };
    let facts = LocalFacts {
        system: NixSystem::local(),
        tools,
        agent: local_agent(),
        project,
    };
    (
        facts,
        repository.map(|repository| repository.worktree().to_path_buf()),
    )
}

/// The repository whose worktree holds `dir`, or `None`. Outside a
/// repository, git prints nothing: the report says so in its own line.
fn repository(dir: &Path, git: fn() -> Command) -> Option<Repository> {
    Repository::find(dir, git).ok().flatten()
}

/// The first line of `<program> <arg>`, on standard output or standard
/// error (`ssh -V` writes there).
fn tool_state(program: &str, arg: &str) -> ToolState {
    match Command::new(program).arg(arg).stdin(Stdio::null()).output() {
        Ok(output) => {
            let text = if output.stdout.is_empty() {
                output.stderr
            } else {
                output.stdout
            };
            let line = String::from_utf8_lossy(&text);
            ToolState::Present(line.lines().next().unwrap_or("").trim().to_owned())
        }
        Err(_) => ToolState::Missing,
    }
}

/// The local agent, which the Cargo call forwards.
fn local_agent() -> AgentKeys {
    match Command::new("ssh-add")
        .arg("-l")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        Ok(output) => AgentKeys::from_listing(output.status.code(), &output.stdout),
        Err(_) => AgentKeys::NoSshAdd,
    }
}

/// The variables that the build-script runs in the local target folders of
/// `repository` track, compared with this environment (D-046), and whether
/// a profile holds the launcher root of mbx.
fn tracked_env(repository: &Repository) -> (EnvCheck, bool) {
    let worktree = repository.worktree();
    let folders = match target_folders(repository) {
        Ok(folders) => folders,
        Err(error) => return (EnvCheck::Failed(chain(&*error)), false),
    };
    let mut env = BuildScriptEnv::default();
    let mut profiles = 0_usize;
    let mut launcher = false;
    for folder in folders {
        let target = worktree.join(folder);
        for profile in profile_dirs(&target) {
            profiles += 1;
            launcher |= target.join(&profile).join(MBX_LAUNCHER_ROOT).exists();
            if let Err(error) = add_profile(&mut env, &target, &profile) {
                return (EnvCheck::Failed(error), launcher);
            }
        }
    }
    if profiles == 0 {
        return (EnvCheck::NoTarget, launcher);
    }
    (
        EnvCheck::Compared(env.differences(|var| env::var(var).ok())),
        launcher,
    )
}

/// The target folders that the client knows for the worktree (D-040), and
/// `target`.
fn target_folders(repository: &Repository) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let state_dir = state_dir(env::var_os("XDG_STATE_HOME"), env::var_os("HOME"))?;
    let client = load_or_create_client_id(&state_dir)?;
    let local = LocalTarget::new(
        repository.worktree(),
        &WorktreeKey::new(client, repository.worktree())?,
        &RepositoryKey::new(client, repository.common_git_dir())?,
        &state_dir,
        TargetCreation::from_mbx_target_dir(env::var_os("MBX_TARGET_DIR")),
    );
    let mut folders = local.known_folders()?;
    folders.push(PathBuf::from("target"));
    folders.sort();
    folders.dedup();
    Ok(folders)
}

/// The profile folders of `target`, relative to it: the folders one or two
/// levels below it that hold [`PROFILE_MARK`].
fn profile_dirs(target: &Path) -> Vec<String> {
    let mut profiles = Vec::new();
    for name in child_dirs(target) {
        if target.join(&name).join(PROFILE_MARK).is_file() {
            profiles.push(name.clone());
        }
        for inner in child_dirs(&target.join(&name)) {
            if target.join(&name).join(&inner).join(PROFILE_MARK).is_file() {
                profiles.push(format!("{name}/{inner}"));
            }
        }
    }
    profiles
}

/// The names of the folders in `dir`; none when it cannot be read.
fn child_dirs(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// Adds the build-script fingerprints of the units of `profile` in
/// `target`, in both layouts of Cargo.
fn add_profile(env: &mut BuildScriptEnv, target: &Path, profile: &str) -> Result<(), String> {
    let mut units = Vec::new();
    for package in child_dirs(&target.join(profile).join("build")) {
        for hash in child_dirs(&target.join(profile).join("build").join(&package)) {
            units.push(format!("{profile}/build/{package}/{hash}"));
        }
    }
    for unit in child_dirs(&target.join(profile).join(".fingerprint")) {
        units.push(format!("{profile}/.fingerprint/{unit}"));
    }
    for unit in units.iter().filter_map(|unit| TargetUnit::parse(unit)) {
        let dir = target.join(unit.fingerprint_dir());
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(read_error(&dir, &error)),
        };
        for entry in entries {
            let name = entry.map_err(|error| read_error(&dir, &error))?.file_name();
            let Some(name) = name
                .to_str()
                .filter(|name| BuildScriptEnv::is_fingerprint_file(name))
            else {
                continue;
            };
            let path = dir.join(name);
            let json = fs::read_to_string(&path).map_err(|error| read_error(&path, &error))?;
            env.add_fingerprint(&unit, &json)
                .map_err(|error| format!("{}: {}", path.display(), chain(&error)))?;
        }
    }
    Ok(())
}

fn read_error(path: &Path, error: &io::Error) -> String {
    format!("cannot read {}: {error}", path.display())
}

/// `error` and its causes on one line.
pub fn chain(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

#[cfg(test)]
#[path = "local_tests.rs"]
mod tests;
