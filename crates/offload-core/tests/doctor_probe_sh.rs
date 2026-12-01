//! The doctor probe's cleanup traps in a local `sh`. The probe reaches its
//! first fact command before the test signals only its process group; FIFOs
//! provide the ready event and hold that command without a sleep.

use std::{
    env, fs,
    fs::File,
    io::{BufRead, BufReader},
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use offload_core::{ClientId, DoctorProbe, WorktreeKey};
use tempfile::TempDir;

mod support;
use support::ProcessGroup;

const REMOTE_ROOT: &str = ".cache/cargo-offload";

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

fn mkfifo(path: &Path) {
    let status = Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("mkfifo runs");
    assert!(status.success(), "mkfifo {}", path.display());
}

struct Fixture {
    _root: TempDir,
    home: PathBuf,
    cargo_home: PathBuf,
    bin: PathBuf,
    ready: PathBuf,
    hold: PathBuf,
    cleanup_log: PathBuf,
    scratch: PathBuf,
    probe: DoctorProbe,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().expect("temp dir");
        let home = root.path().join("home");
        let cargo_home = root.path().join("local/cargo");
        let worktree = root.path().join("local/project");
        let bin = root.path().join("bin");
        fs::create_dir_all(&home).expect("home");
        fs::create_dir_all(&bin).expect("bin");
        for tool in ["dd", "id", "mkdir", "od", "sh"] {
            symlink(find_tool(tool), bin.join(tool)).expect("link tool");
        }
        fake(
            &bin.join("uname"),
            r#"if [ -n "${PROBE_READY:-}" ]; then
  printf 'ready\n' >"$PROBE_READY"
  read -r _ <"$PROBE_HOLD" || exit 1
fi
printf 'Linux x86_64\n'
"#,
        );
        fake(
            &bin.join("rm"),
            "printf 'rm\\n' >>\"$PROBE_LOG\"\n\"$REAL_RM\" \"$@\"\n",
        );
        fake(
            &bin.join("rmdir"),
            "printf 'rmdir\\n' >>\"$PROBE_LOG\"\n\"$REAL_RMDIR\" \"$@\"\n",
        );

        let key = WorktreeKey::new(ClientId::from_bytes([3; 16]), &worktree).expect("key");
        let probe =
            DoctorProbe::new(&cargo_home, None, &worktree, REMOTE_ROOT, &key).expect("probe");
        let scratch = home.join(REMOTE_ROOT).join("doctor").join(key.as_str());
        let ready = root.path().join("ready");
        let hold = root.path().join("hold");
        mkfifo(&ready);
        mkfifo(&hold);
        Self {
            cleanup_log: root.path().join("cleanup-log"),
            _root: root,
            home,
            cargo_home,
            bin,
            ready,
            hold,
            scratch,
            probe,
        }
    }

    fn command(&self, script: &str) -> Command {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .env_clear()
            .env("PATH", &self.bin)
            .env("HOME", &self.home)
            .env("CARGO_HOME", &self.cargo_home)
            .env("PROBE_LOG", &self.cleanup_log)
            .env("REAL_RM", find_tool("rm"))
            .env("REAL_RMDIR", find_tool("rmdir"));
        command
    }

    fn assert_cleaned_up_once(&self) {
        let log = fs::read_to_string(&self.cleanup_log).unwrap_or_else(|error| error.to_string());
        assert!(
            !self.scratch.exists(),
            "scratch folder remains; cleanup log: {log:?}"
        );
        assert!(
            !self.scratch.parent().expect("doctor parent").exists(),
            "doctor parent remains; cleanup log: {log:?}"
        );
        assert_eq!(log, "rm\nrmdir\n");
    }
}

#[test]
fn signals_remove_the_probe_scratch_folder_once() {
    for (signal, number) in [("HUP", 1), ("INT", 2), ("TERM", 15)] {
        println!("step: start probe for SIG{signal}");
        let fixture = Fixture::new();
        let mut child = fixture
            .command(fixture.probe.as_str())
            .env("PROBE_READY", &fixture.ready)
            .env("PROBE_HOLD", &fixture.hold)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("sh runs");
        let group = ProcessGroup::new(&child);

        println!("step: wait for probe ready for SIG{signal}");
        let mut ready = BufReader::new(File::open(&fixture.ready).expect("open ready FIFO"));
        let mut line = String::new();
        ready.read_line(&mut line).expect("read ready FIFO");
        assert_eq!(line, "ready\n");
        assert!(fixture.scratch.is_dir(), "probe created its scratch");

        println!("step: signal probe with SIG{signal}");
        let status = Command::new("kill")
            .args(["-s", signal, "--", &format!("-{}", child.id())])
            .status()
            .expect("kill runs");
        assert!(status.success());
        let status = child.wait().expect("wait");
        group.disarm();
        assert_eq!(status.signal(), Some(number), "SIG{signal}: {status}");
        fixture.assert_cleaned_up_once();
    }
}

#[test]
fn exit_cleanup_preserves_the_probe_exit_status() {
    let fixture = Fixture::new();
    let script = format!("{}exit 7\n", fixture.probe.as_str());
    let output = fixture.command(&script).output().expect("sh runs");
    assert_eq!(
        output.status.code(),
        Some(7),
        "probe stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.ends_with(b"end\n"),
        "the probe did not finish: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    fixture.assert_cleaned_up_once();
}
