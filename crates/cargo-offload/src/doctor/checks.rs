//! The judgement of `cargo offload doctor`: the facts of this machine and
//! of the host become the lines of the report. No I/O; the caller gathers
//! the facts.

use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use offload_core::{
    AgentKeys, DiskSpace, EnvDifference, HostFacts, HostLoader, NamespaceRefusal, PathMethod,
    RemoteTool, ToolState, interpreter_path,
};

use super::report::Check;
use crate::{cli::Host, nix::NixSystem};

/// The oldest rsync that takes `--modify-window=-1`, which the receiving
/// side of the target sync needs: the local side (`docs/target-sync.md`).
const RSYNC_MODIFY_WINDOW: (u32, u32, u32) = (3, 1, 3);

/// A tool of this machine that the tool runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalTool {
    Git,
    Rsync,
    Ssh,
    /// Only for a project with a flake.
    Nix,
}

impl LocalTool {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Rsync => "rsync",
            Self::Ssh => "ssh",
            Self::Nix => "nix",
        }
    }
}

/// The facts of this machine.
#[derive(Clone, Debug)]
pub struct LocalFacts {
    pub system: NixSystem,
    pub tools: Vec<(LocalTool, ToolState)>,
    /// The local agent, which the SSH call forwards.
    pub agent: AgentKeys,
    pub project: Project,
}

/// The project of the current folder.
#[derive(Clone, Debug)]
pub enum Project {
    /// The current folder lies in no git worktree.
    Outside,
    /// `flake.nix` at the top of the worktree.
    Nix { mbx: MbxFacts, env: EnvCheck },
    Plain {
        env: EnvCheck,
        /// The local rustup home when local Cargo comes from rustup.
        rustup_home: Option<PathBuf>,
    },
}

/// What this machine shows about mbx (D-026).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MbxFacts {
    /// The dev shell runs Cargo through mbx: `MBX_TARGET_DIR` is set, or a
    /// synced profile holds `.mbx-launcher-root`.
    pub in_dev_shell: bool,
    /// The local `target/` is a link that `mbx adopt` left.
    pub managed_target: bool,
}

/// The comparison of the variables that the build scripts of the local
/// target track (D-046).
#[derive(Clone, Debug)]
pub enum EnvCheck {
    /// The worktree has no target folder with a profile.
    NoTarget,
    Compared(Vec<EnvDifference>),
    /// A fingerprint could not be read; the text names the file.
    Failed(String),
}

/// The checks of the local tools.
pub fn local_checks(local: &LocalFacts) -> Vec<Check> {
    local
        .tools
        .iter()
        .map(|(tool, state)| {
            let subject = format!("local {}", tool.name());
            let version = match state {
                ToolState::Missing => {
                    return Check::error(
                        subject,
                        "not found on this machine",
                        format!("install {} on this machine", tool.name()),
                    );
                }
                ToolState::Present(version) => version,
            };
            match (tool, rsync_version(version)) {
                (LocalTool::Rsync, Some(found)) if found < RSYNC_MODIFY_WINDOW => Check::error(
                    subject,
                    format!(
                        "{version}: the target sync needs rsync 3.1.3 or later on this machine \
                         for --modify-window=-1"
                    ),
                    "install a newer rsync on this machine",
                ),
                _ => Check::ok(subject, version.clone()),
            }
        })
        .collect()
}

/// The version of the first line of `rsync --version`, for example
/// `rsync  version 3.2.7  protocol version 31`.
fn rsync_version(line: &str) -> Option<(u32, u32, u32)> {
    let mut words = line.split_whitespace();
    words.find(|word| *word == "version")?;
    let mut parts = words.next()?.split('.').map(|part| {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    Some((
        parts.next()??,
        parts.next().flatten()?,
        parts.next().flatten().unwrap_or(0),
    ))
}

/// The checks of the facts of `host`. `provides` tells whether this
/// machine has a working loader at a path (D-054).
pub fn remote_checks(
    host: &Host,
    local: &LocalFacts,
    facts: &HostFacts,
    provides: impl Fn(&Path) -> bool,
) -> Vec<Check> {
    let host = host.as_str();
    let mut checks = Vec::new();
    let remote = NixSystem::from_uname(&facts.uname);
    checks.push(system_check(host, local, &facts.uname, remote.as_ref()));
    for (tool, purpose) in [
        (RemoteTool::Git, "the source sync needs git"),
        (RemoteTool::Rsync, "the target sync needs rsync"),
    ] {
        checks.push(tool_check(host, facts, tool, Some(purpose)));
    }
    checks.push(match &facts.lock {
        Some(tool) => Check::ok("remote lock tool", tool.clone()),
        None => Check::error(
            "remote lock tool",
            format!("{host} has none of flock, lockf, and perl, so the workspace lock fails"),
            format!("install flock (util-linux) on {host}"),
        ),
    });
    checks.extend(environment_checks(host, local, facts));
    let mirrors_rustup = matches!(
        &local.project,
        Project::Plain {
            rustup_home: Some(_),
            ..
        }
    );
    checks.push(method_check(host, facts.method, mirrors_rustup));
    checks.push(disk_check(host, facts.disk));
    checks.push(agent_check(host, &local.agent, &facts.agent));
    match &local.project {
        Project::Nix { mbx, .. } => checks.push(mbx_check(host, facts.method, *mbx)),
        Project::Plain { .. } if remote.as_ref() == Some(&local.system) => {
            checks.push(loader_check(host, &facts.loader, provides));
        }
        Project::Plain { .. } | Project::Outside => {}
    }
    checks
}

fn system_check(host: &str, local: &LocalFacts, uname: &str, remote: Option<&NixSystem>) -> Check {
    match remote {
        None => Check::warning(
            "remote system",
            format!("`uname -s -m` on {host} gave no system ({uname:?})"),
            format!("check that `uname` works on {host}"),
        ),
        Some(system) if *system == local.system => Check::ok(
            "remote system",
            format!("{uname} ({}), the same as this machine", system.as_str()),
        ),
        Some(system) => Check::info(
            "remote system",
            format!(
                "{uname} ({}), this machine is {}: the target stays on {host}, and `cargo \
                 offload run` is refused",
                system.as_str(),
                local.system.as_str()
            ),
        ),
    }
}

/// The check of one remote tool; `purpose` makes a missing tool an error.
fn tool_check(host: &str, facts: &HostFacts, tool: RemoteTool, purpose: Option<&str>) -> Check {
    let subject = format!("remote {}", tool.word());
    match (facts.tool(tool), purpose) {
        (ToolState::Present(version), _) => Check::ok(subject, version.clone()),
        (ToolState::Missing, Some(purpose)) => Check::error(
            subject,
            format!("not found on {host}; {purpose}"),
            format!("install {} on {host}", tool.word()),
        ),
        (ToolState::Missing, None) => Check::info(subject, format!("not found on {host}")),
    }
}

/// Nix in Nix mode; rustup and `cc` in plain mode; both as information
/// outside a project.
fn environment_checks(host: &str, local: &LocalFacts, facts: &HostFacts) -> Vec<Check> {
    match local.project {
        Project::Nix { .. } => vec![tool_check(
            host,
            facts,
            RemoteTool::Nix,
            Some("the project has a flake.nix, so Nix mode needs Nix with flakes"),
        )],
        Project::Plain { .. } => {
            let mut checks = vec![rustup_check(host, facts)];
            checks.push(tool_check(
                host,
                facts,
                RemoteTool::Cc,
                Some("plain mode links with the C compiler `cc`"),
            ));
            checks
        }
        Project::Outside => vec![
            tool_check(host, facts, RemoteTool::Nix, None),
            tool_check(host, facts, RemoteTool::Rustup, None),
        ],
    }
}

fn rustup_check(host: &str, facts: &HostFacts) -> Check {
    match (
        facts.tool(RemoteTool::Rustup),
        facts.tool(RemoteTool::ToolRustup),
    ) {
        (ToolState::Present(version), _) => Check::ok("remote rustup", version.clone()),
        (ToolState::Missing, ToolState::Present(version)) => Check::ok(
            "remote rustup",
            format!("{version}, installed by cargo-offload in ~/.cache/cargo-offload/rustup"),
        ),
        (ToolState::Missing, ToolState::Missing) => {
            let download = [RemoteTool::Curl, RemoteTool::Wget]
                .into_iter()
                .any(|tool| matches!(facts.tool(tool), ToolState::Present(_)));
            if download {
                Check::warning(
                    "remote rustup",
                    format!(
                        "not found on {host}; the first call asks [y/N] to install it into \
                         ~/.cache/cargo-offload/rustup, and that question needs a terminal"
                    ),
                    format!(
                        "run one `cargo offload build` in a terminal and answer y, or install \
                         rustup on {host}"
                    ),
                )
            } else {
                Check::error(
                    "remote rustup",
                    format!("not found on {host}, and neither curl nor wget can download it"),
                    format!("install rustup, or curl or wget, on {host}"),
                )
            }
        }
    }
}

fn method_check(host: &str, method: PathMethod, mirrors_rustup: bool) -> Check {
    let (refusal, consequence) = match method {
        PathMethod::Namespace => {
            let paths = if mirrors_rustup {
                "CARGO_HOME, RUSTUP_HOME, and worktree"
            } else {
                "CARGO_HOME and worktree"
            };
            return Check::ok(
                "path method",
                format!("namespace: remote Cargo sees the local {paths} paths"),
            );
        }
        PathMethod::Direct(refusal) => (
            refusal,
            "remote Cargo uses the local CARGO_HOME path, but the work tree keeps its remote \
             path; path dependencies outside the worktree are not found",
        ),
        PathMethod::Unmirrored(refusal) => (
            refusal,
            "remote Cargo sees no local path, so local Cargo rebuilds what remote Cargo built",
        ),
    };
    let fix = match refusal {
        NamespaceRefusal::NoUnshare => format!("install unshare (util-linux) on {host}"),
        NamespaceRefusal::UserNamespace => {
            format!(
                "allow unprivileged user namespaces on {host} (sysctl user.max_user_namespaces)"
            )
        }
        NamespaceRefusal::Mount => format!(
            "on Ubuntu 24.04 and later, allow them on {host} with sysctl \
             kernel.apparmor_restrict_unprivileged_userns=0"
        ),
        NamespaceRefusal::HostPath => {
            format!("on {host}, remove the link or file that a part of a local path names")
        }
        NamespaceRefusal::MapUser => format!("install util-linux 2.38 or later on {host}"),
        NamespaceRefusal::NestedPaths => {
            "move CARGO_HOME out of the worktree, or the worktree out of CARGO_HOME".to_owned()
        }
    };
    Check::warning(
        "path method",
        format!("{method}: {}; {consequence}", refusal.description()),
        fix,
    )
}

fn disk_check(host: &str, disk: Option<DiskSpace>) -> Check {
    let Some(disk) = disk else {
        return Check::warning(
            "remote free space",
            format!("`df -Pk` on {host} gave no answer"),
            format!("check that `df` works on {host}"),
        );
    };
    let finding = format!(
        "{} free of {}; the floor is {} (10 % of the disk, at least 5 GiB, at most 50 GiB)",
        gib(disk.available),
        gib(disk.capacity),
        gib(disk.floor())
    );
    if disk.available < disk.floor() {
        Check::warning(
            "remote free space",
            format!(
                "{finding}; below the floor, each call deletes the targets of the other \
                 workspaces of this user"
            ),
            format!("free space on {host}"),
        )
    } else {
        Check::info("remote free space", finding)
    }
}

/// `bytes` in GiB with one decimal, for the report only.
fn gib(bytes: u64) -> String {
    #[expect(clippy::cast_precision_loss, reason = "a rounded size for display")]
    let value = bytes as f64 / f64::from(1_u32 << 30);
    format!("{value:.1} GiB")
}

/// Compares the forwarded agent, which holds the keys of the local agent,
/// with the agent that remote Cargo sees (D-022). The lines name no key
/// and no variable value.
fn agent_check(host: &str, local: &AgentKeys, remote: &AgentKeys) -> Check {
    let subject = "agent";
    let keep_socket = format!(
        "keep the SSH_AUTH_SOCK of the SSH session in the start-up files of the login shell \
         on {host}"
    );
    match (local, remote) {
        (AgentKeys::NoSshAdd, _) => Check::info(
            subject,
            "this machine has no ssh-add, so nothing to compare",
        ),
        (AgentKeys::NoAgent | AgentKeys::NoKeys, _) => Check::info(
            subject,
            format!(
                "this machine has no agent keys to forward; private git dependencies use the \
                 keys of {host}"
            ),
        ),
        (AgentKeys::Keys(_), AgentKeys::NoSshAdd) => Check::info(
            subject,
            format!("{host} has no ssh-add, so the agent of remote Cargo cannot be compared"),
        ),
        (AgentKeys::Keys(local), AgentKeys::Keys(remote)) if local == remote => {
            Check::ok(subject, "remote Cargo sees the forwarded agent")
        }
        (AgentKeys::Keys(_), AgentKeys::Keys(_)) => Check::warning(
            subject,
            format!(
                "remote Cargo sees another agent than the forwarded one: the login shell on \
                 {host} replaces SSH_AUTH_SOCK, so private git dependencies use the keys of \
                 {host}"
            ),
            keep_socket,
        ),
        (AgentKeys::Keys(_), AgentKeys::NoAgent | AgentKeys::NoKeys) => Check::warning(
            subject,
            format!("remote Cargo sees no agent keys on {host}, so private git dependencies fail"),
            format!("allow agent forwarding (AllowAgentForwarding) on {host}, and {keep_socket}"),
        ),
    }
}

/// Without the namespace, a dev shell with mbx needs an mbx-managed local
/// `target/` (D-026).
fn mbx_check(host: &str, method: PathMethod, mbx: MbxFacts) -> Check {
    let subject = "mbx target";
    if method == PathMethod::Namespace {
        return Check::ok(subject, "the namespace needs no mbx-managed local target");
    }
    match mbx {
        MbxFacts {
            in_dev_shell: false,
            ..
        } => Check::ok(subject, "no sign that the dev shell uses mbx"),
        MbxFacts {
            managed_target: true,
            ..
        } => Check::ok(subject, "the local target/ is managed by mbx"),
        MbxFacts {
            managed_target: false,
            ..
        } => Check::warning(
            subject,
            format!(
                "{host} runs Cargo without the namespace and the dev shell uses mbx, but the \
                 local target/ is not managed by mbx, so synced build scripts fail when they \
                 run again locally"
            ),
            "run `mbx adopt <worktree>` in the dev shell, or remove target/ so the next call \
             creates it under mbx",
        ),
    }
}

/// The loader of plain-mode programs of the host on this machine (D-054).
fn loader_check(host: &str, loader: &HostLoader, provides: impl Fn(&Path) -> bool) -> Check {
    let subject = "program loader";
    match loader {
        HostLoader::Static => Check::ok(subject, format!("programs on {host} need no loader")),
        HostLoader::Unknown => Check::info(
            subject,
            format!("cannot read the loader of /bin/sh on {host}"),
        ),
        HostLoader::Path(bytes) => {
            let path = Path::new(OsStr::from_bytes(interpreter_path(bytes)));
            if provides(path) {
                Check::ok(
                    subject,
                    format!(
                        "programs that {host} builds need {}, which this machine provides",
                        path.display()
                    ),
                )
            } else {
                Check::warning(
                    subject,
                    format!(
                        "programs that {host} builds in plain mode need {}, which this machine \
                         lacks or has only as the stub of NixOS, so `cargo offload run` stops",
                        path.display()
                    ),
                    "on NixOS, enable programs.nix-ld, or give the project a flake",
                )
            }
        }
    }
}

/// The checks of the project: the tracked variables of D-046, by name.
pub fn project_checks(project: &Project) -> Vec<Check> {
    let subject = "tracked variables";
    let env = match project {
        Project::Outside => {
            return vec![Check::info(
                "project",
                "not in a git repository; the project checks are skipped",
            )];
        }
        Project::Nix { env, .. } | Project::Plain { env, .. } => env,
    };
    match env {
        EnvCheck::NoTarget => vec![Check::info(subject, "no local target to compare yet")],
        EnvCheck::Failed(error) => vec![Check::warning(
            subject,
            format!("cannot compare: {error}"),
            "rebuild the unit with `cargo offload build`",
        )],
        EnvCheck::Compared(differences) if differences.is_empty() => vec![Check::ok(
            subject,
            "the build scripts of the local target track no variable that differs here",
        )],
        EnvCheck::Compared(differences) => differences
            .iter()
            .map(|difference| {
                Check::warning(
                    subject,
                    difference.to_string(),
                    format!(
                        "give `{}` the same value on both machines, or remove it from the \
                         global environment of the shell",
                        difference.var()
                    ),
                )
            })
            .collect(),
    }
}

#[cfg(test)]
#[path = "checks_tests.rs"]
mod tests;
