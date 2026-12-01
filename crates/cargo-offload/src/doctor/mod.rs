//! `cargo offload doctor`: checks this machine, the SSH connection, and the
//! host, and prints one line for each check with a mark and a fix hint.
//! All facts of the host come from one probe call (D-011). No line prints
//! the value of an environment variable.

mod checks;
mod local;
mod report;

use std::{
    env,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
};

use offload_core::{ClientId, DoctorProbe, HostFacts, WorktreeKey};

use self::{
    checks::{local_checks, project_checks, remote_checks},
    local::chain,
    report::{Check, exit_code},
};
use crate::{
    cargo_command::{REMOTE_ROOT, local_cargo_home, provides_loader},
    cli::Host,
    local_state::random_bytes,
    ssh_session::SshSession,
};

/// The exit code of `ssh` when the connection failed or broke.
const SSH_LOST: i32 = 255;

/// Runs the checks for `host`, prints the report on standard output, and
/// returns its exit code: 1 when a check found an error, else 0.
pub fn run(host: &Host) -> u8 {
    let current_dir = match env::current_dir() {
        Ok(dir) => dir,
        Err(error) => {
            let check = Check::error(
                "current folder",
                format!("cannot read it: {error}"),
                "run the command from an existing folder",
            );
            println!("{check}");
            return 1;
        }
    };
    let (local, worktree) = local::gather(&current_dir);
    let mut checks = local_checks(&local);
    print(&checks);
    let rustup_home = match &local.project {
        checks::Project::Plain { rustup_home, .. } => rustup_home.as_deref(),
        checks::Project::Nix { .. } | checks::Project::Outside => None,
    };
    let probed = probe_host(
        host,
        worktree.as_deref().unwrap_or(&current_dir),
        rustup_home,
    );
    let remote = match probed {
        Ok(facts) => {
            let mut remote = vec![Check::ok("ssh", format!("connected to {}", host.as_str()))];
            remote.extend(remote_checks(host, &local, &facts, provides_loader));
            remote
        }
        Err(check) => vec![check],
    };
    print(&remote);
    checks.extend(remote);
    let project = project_checks(&local.project);
    print(&project);
    checks.extend(project);
    exit_code(&checks)
}

fn print(checks: &[Check]) {
    let mut out = io::stdout().lock();
    for check in checks {
        // A closed standard output loses the report; the exit code stays.
        let _ = writeln!(out, "{check}");
    }
}

/// Opens the connection to `host` and asks the host for its facts, for a
/// call from `worktree`. A failure is the error line of the report.
fn probe_host(
    host: &Host,
    worktree: &Path,
    rustup_home: Option<&Path>,
) -> Result<HostFacts, Check> {
    let cargo_home = local_cargo_home(env::var_os("CARGO_HOME"), env::var_os("HOME"), worktree)
        .ok_or_else(|| {
            Check::error(
                "local CARGO_HOME",
                "neither CARGO_HOME nor HOME is set",
                "set HOME",
            )
        })?;
    // A random key for each run, so parallel runs use their own scratch
    // folder on the host.
    let nonce = random_bytes().map_err(|error| {
        Check::error(
            "random",
            format!("cannot read random bytes: {error}"),
            "check /dev/urandom",
        )
    })?;
    let key = WorktreeKey::new(ClientId::from_bytes(nonce), worktree).map_err(|error| {
        Check::error(
            "worktree",
            chain(&error),
            "run from a folder with a UTF-8 path",
        )
    })?;
    let probe = DoctorProbe::new(&cargo_home, rustup_home, worktree, REMOTE_ROOT, &key).map_err(
        |error| {
            Check::error(
                "path method",
                chain(&error),
                "use absolute UTF-8 CARGO_HOME, RUSTUP_HOME, and worktree paths",
            )
        },
    )?;
    let session = SshSession::open(host.clone()).map_err(|error| {
        Check::error(
            "ssh",
            format!("cannot connect to {}: {}", host.as_str(), chain(&error)),
            format!(
                "check that `ssh {}` works; ssh printed its reason above",
                host.as_str()
            ),
        )
    })?;
    run_probe(session.script_command(), probe.as_str(), host.as_str())
}

/// Runs the probe `script` through `command`, which starts the bootstrap,
/// and parses its answer.
fn run_probe(mut command: Command, script: &str, host: &str) -> Result<HostFacts, Check> {
    let failed = |finding: String| {
        Check::error(
            "ssh",
            finding,
            format!("check that `ssh {host}` works, then run doctor again"),
        )
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| failed(format!("cannot run ssh: {error}")))?;
    let input = format!("{}\n{script}", script.len());
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // The script is small and the host reads it before it answers, so the
    // write cannot block on a full standard output.
    let written = stdin.write_all(input.as_bytes());
    drop(stdin);
    let output = child
        .wait_with_output()
        .map_err(|error| failed(format!("cannot wait for ssh: {error}")))?;
    match output.status.code() {
        Some(0) => {}
        Some(SSH_LOST) => {
            return Err(failed(format!("the connection to {host} failed or broke")));
        }
        _ => {
            return Err(failed(format!(
                "the probe on {host} failed ({})",
                output.status
            )));
        }
    }
    if let Err(error) = written {
        return Err(failed(format!("cannot send the probe: {error}")));
    }
    HostFacts::parse(&output.stdout).map_err(|error| {
        Check::error(
            "probe",
            error.to_string(),
            format!("check that the login shell on {host} prints nothing on standard output"),
        )
    })
}

#[cfg(test)]
#[path = "probe_tests.rs"]
mod probe_tests;
