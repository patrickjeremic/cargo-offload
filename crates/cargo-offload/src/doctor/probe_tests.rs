//! The probe of `cargo offload doctor` against a local `sh`. `PATH` holds
//! links to the tools that the probe needs and fakes for the tools that
//! the test gives the host; the tools of the test runner stay out. The
//! loader part reads ELF files that the test writes, not the `/bin/sh` of
//! the test runner.

use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

use offload_core::{
    AgentKeys, BOOTSTRAP_COMMAND, ClientId, DiskSpace, DoctorProbe, HostFacts, HostLoader,
    NamespaceRefusal, PathMethod, RemoteTool, ToolState, WorktreeKey,
};
use tempfile::TempDir;

use super::{
    report::{Mark, exit_code},
    run_probe,
};

/// The tools of the bootstrap and of the probe that the tests do not fake.
const TOOLS: [&str; 8] = ["sh", "dd", "od", "mkdir", "rm", "rmdir", "find", "id"];

const SECRET: &str = "s3cr3t-do-not-print";

fn find_tool(name: &str) -> PathBuf {
    let path = env::var_os("PATH").expect("PATH names the shell tools");
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("{name} is on PATH"))
}

fn fake(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}")).expect("write fake");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// A 64-bit ELF file in the byte order of this machine with a load
/// segment and, with `interpreter`, a `PT_INTERP` segment that names it.
fn elf(interpreter: Option<&str>) -> Vec<u8> {
    let mut bytes = vec![0_u8; 64];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2;
    bytes[5] = if cfg!(target_endian = "little") { 1 } else { 2 };
    bytes[6] = 1;
    let count: u16 = if interpreter.is_some() { 2 } else { 1 };
    bytes[0x20..0x28].copy_from_slice(&64_u64.to_ne_bytes());
    bytes[0x36..0x38].copy_from_slice(&56_u16.to_ne_bytes());
    bytes[0x38..0x3a].copy_from_slice(&count.to_ne_bytes());
    let mut load = vec![0_u8; 56];
    load[..4].copy_from_slice(&1_u32.to_ne_bytes());
    bytes.extend(load);
    if let Some(interpreter) = interpreter {
        let mut path = interpreter.as_bytes().to_vec();
        path.push(0);
        let mut interp = vec![0_u8; 56];
        interp[..4].copy_from_slice(&3_u32.to_ne_bytes());
        interp[8..16].copy_from_slice(&(64_u64 + 2 * 56).to_ne_bytes());
        interp[32..40].copy_from_slice(&(path.len() as u64).to_ne_bytes());
        bytes.extend(interp);
        bytes.extend(path);
    }
    bytes
}

/// The host in a temporary folder: `bin/` with the tools and the fakes,
/// and the home folder.
struct Host {
    dir: TempDir,
}

impl Host {
    /// A host with git, rsync, flock, `uname`, `df`, and an agent with one
    /// key; without Nix, rustup, `cc`, curl, wget, and `unshare`.
    fn new() -> Self {
        let host = Self {
            dir: TempDir::new().expect("temp dir"),
        };
        fs::create_dir_all(host.path("bin")).expect("bin");
        fs::create_dir_all(host.path("local")).expect("local");
        for tool in TOOLS {
            symlink(find_tool(tool), host.path("bin").join(tool)).expect("link tool");
        }
        let bin = |name: &str| host.path("bin").join(name);
        fake(&bin("git"), "echo 'git version 9.9'\n");
        fake(
            &bin("rsync"),
            "echo 'rsync  version 3.2.7  protocol version 31'\n",
        );
        fake(&bin("flock"), "exit 0\n");
        fake(&bin("uname"), "echo 'Linux x86_64'\n");
        fake(
            &bin("df"),
            "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             echo '/dev/x 1000 750 250 75% /'\n",
        );
        fake(
            &bin("ssh-add"),
            "if [ -n \"${NO_AGENT:-}\" ]; then exit 2; fi\necho '256 SHA256:k me (ED25519)'\n",
        );
        host
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Runs the probe with `program` in place of `/bin/sh` and the
    /// variables `vars`, through the bootstrap of a real call.
    fn probe(&self, program: &[u8], vars: &[(&str, &str)]) -> Result<HostFacts, Mark> {
        fs::write(self.path("program"), program).expect("program");
        let key = WorktreeKey::new(ClientId::from_bytes([3; 16]), &self.path("local/project"))
            .expect("key");
        let probe = DoctorProbe::new(
            &self.path("local/cargo"),
            None,
            &self.path("local/project"),
            ".cache/cargo-offload",
            &key,
        )
        .expect("probe");
        let program = self.path("program");
        let script = probe.as_str().replace(
            "probe_loader /bin/sh",
            &format!("probe_loader '{}'", program.display()),
        );
        assert_ne!(script, probe.as_str(), "the probe reads /bin/sh");
        let mut transport = Command::new(self.path("bin/sh"));
        transport
            .arg("-c")
            .arg(BOOTSTRAP_COMMAND)
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.dir.path())
            .envs(vars.iter().copied())
            .current_dir(self.dir.path());
        run_probe(transport, &script, "h").map_err(|check| check.mark)
    }
}

#[test]
fn names_each_missing_tool_and_removes_its_scratch_folder() {
    let host = Host::new();
    let facts = host
        .probe(&elf(Some("/lib/ld-test.so.2")), &[])
        .expect("answer");
    for tool in [
        RemoteTool::Nix,
        RemoteTool::Rustup,
        RemoteTool::ToolRustup,
        RemoteTool::Cc,
        RemoteTool::Curl,
        RemoteTool::Wget,
    ] {
        assert_eq!(facts.tool(tool), &ToolState::Missing, "{tool:?}");
    }
    assert_eq!(
        facts.tool(RemoteTool::Git),
        &ToolState::Present("git version 9.9".to_owned())
    );
    assert_eq!(facts.uname, "Linux x86_64");
    assert_eq!(facts.lock.as_deref(), Some("flock"));
    assert_eq!(
        facts.method,
        PathMethod::Direct(NamespaceRefusal::NoUnshare)
    );
    assert_eq!(
        facts.disk,
        Some(DiskSpace {
            capacity: 1000 * 1024,
            available: 250 * 1024
        })
    );
    assert_eq!(facts.agent, AgentKeys::Keys(["SHA256:k".to_owned()].into()));
    assert_eq!(
        facts.loader,
        HostLoader::Path(b"/lib/ld-test.so.2".to_vec())
    );
    assert!(
        !host.path(".cache/cargo-offload/doctor").exists(),
        "the exit trap removes the scratch folder"
    );
}

#[test]
fn no_value_of_the_environment_reaches_the_answer() {
    let host = Host::new();
    let sock = format!("/tmp/{SECRET}/agent.sock");
    let facts = host
        .probe(
            &elf(None),
            &[
                ("SSH_AUTH_SOCK", &sock),
                ("CPATH", SECRET),
                ("NO_AGENT", "1"),
            ],
        )
        .expect("answer");
    assert_eq!(facts.agent, AgentKeys::NoAgent);
    assert_eq!(facts.loader, HostLoader::Static);
    assert!(!format!("{facts:?}").contains(SECRET), "{facts:?}");
}

#[test]
fn a_lost_connection_is_an_error_of_the_report() {
    let mut command = Command::new(find_tool("sh"));
    command.arg("-c").arg("cat >/dev/null; exit 255");
    let check = run_probe(command, "true\n", "h").expect_err("lost connection");
    assert_eq!(check.mark, Mark::Error);
    assert!(check.finding.contains("failed or broke"), "{check}");
    assert_eq!(exit_code(&[check]), 1);
}
