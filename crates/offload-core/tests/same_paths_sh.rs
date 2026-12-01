//! Boundary tests of the path method selection: the generated script runs
//! in a local `sh` through the bootstrap, with fake `unshare`, `mount`,
//! `umount`, and `pivot_root` first on `PATH`. The tests therefore do not
//! depend on whether the test host allows user namespaces.
//!
//! The fakes change no mount. Fake `unshare` runs its command in place, and
//! inside it sets `FAKE_NS`, so that logging `mkdir`, `ln`, and `touch`
//! shims record what the namespace setup creates. A fake `mktemp` creates
//! the `TMPDIR` of the call in the test folder instead of `/var/tmp`. Fake
//! `mount -t` (a `tmpfs` or an overlay) creates its target folder, as the
//! binds of the real setup would, and a fake `tmpfs` starts empty, as a new
//! one does. A control file `refuse` names the step that fails:
//! `unshare` (no user namespace), `propagation` (`unshare` works only
//! without the mount propagation change, the Ubuntu 24.04 pattern),
//! `mount` (every mount), `overlay` (only overlay mounts, as before Linux
//! 5.11), `mktemp`, or `map-user`.

use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
};

use offload_core::{
    BOOTSTRAP_COMMAND, CallTime, CargoTarget, ClientId, ManifestScope, NamespaceRefusal,
    PathMethod, ProfileDir, RemoteScript, ReportMarker, SamePaths, ScriptBuilder, ScriptCommand,
    ShellWord, Status, TargetArgs, TargetReport, TargetReportStep, WorktreeKey,
};
use tempfile::TempDir;

mod support;
use support::ProcessGroup;

const SIGTERM: i32 = 15;
const ROOT: &str = ".cache/cargo-offload";

fn word(value: &str) -> ShellWord {
    ShellWord::quote(value).expect("test values have no NUL byte")
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("temp paths are UTF-8")
}

fn executable(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}")).expect("write fake");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod fake");
}

/// The real path of `tool`, found before the fakes go on `PATH`.
fn real_tool(tool: &str) -> String {
    let output = Command::new("sh")
        .args(["-c", "command -v \"$1\"", "sh", tool])
        .output()
        .expect("sh runs");
    assert!(output.status.success(), "{tool} is installed");
    String::from_utf8(output.stdout)
        .expect("UTF-8 path")
        .trim_end()
        .to_owned()
}

/// The remote home, the fakes, and the local folders in one canonical
/// temporary folder, so no part of a test path is a symbolic link.
struct Host {
    _temp: TempDir,
    root: PathBuf,
    key: WorktreeKey,
}

impl Host {
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let root = fs::canonicalize(temp.path()).expect("canonical temp dir");
        let key = WorktreeKey::new(ClientId::from_bytes([7; 16]), &root.join("local/project"))
            .expect("key");
        let host = Self {
            _temp: temp,
            root,
            key,
        };
        for dir in [
            "bin",
            "ctl",
            "home/.config",
            "vartmp",
            "host",
            "local/project/crates/app",
        ] {
            fs::create_dir_all(host.path(dir)).expect("folder");
        }
        fs::create_dir_all(host.remote_src().join("crates/app")).expect("remote work tree");
        host.write_fakes();
        host
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// The workspace folder, relative to the remote home.
    fn workspace(&self) -> String {
        format!("{ROOT}/ws/{}", self.key.as_str())
    }

    fn remote_src(&self) -> PathBuf {
        self.path("home").join(self.workspace()).join("src")
    }

    fn refuse(&self, step: &str) {
        fs::write(self.path("ctl/refuse"), step).expect("control file");
    }

    fn write_fakes(&self) {
        let bin = self.path("bin");
        let log = self.path("log");
        let (log, refuse) = (path_str(&log), self.path("ctl/refuse"));
        let refuse = path_str(&refuse);
        executable(
            &bin.join("unshare"),
            &format!(
                r#"refuse=$(cat '{refuse}' 2>/dev/null || :)
options=
while [ "$#" -gt 0 ]; do
  case $1 in -*) options="$options $1" ;; *) break ;; esac
  shift
done
printf 'unshare%s\n' "$options" >>'{log}'
case $refuse in unshare) exit 1 ;; esac
case $options in *--map-user=*) [ "$refuse" != map-user ] || exit 1 ;; esac
case $options in
*--propagation=unchanged*) ;;
*--mount*) [ "$refuse" != propagation ] || exit 1 ;;
esac
FAKE_NS=1 exec "$@"
"#
            ),
        );
        executable(
            &bin.join("mount"),
            &format!(
                r#"printf 'mount %s\n' "$*" >>'{log}'
refuse=$(cat '{refuse}' 2>/dev/null || :)
[ "$refuse" != mount ] || exit 32
[ "$refuse $1 $2" != "overlay -t overlay" ] || exit 32
for target; do :; done
if [ "$1 $2" = "-t tmpfs" ]; then
  {rm} -rf -- "$target"
fi
if [ "$1" = -t ]; then
  {mkdir} -p -- "$target"
fi
"#,
                rm = real_tool("rm"),
                mkdir = real_tool("mkdir"),
            ),
        );
        for tool in ["umount", "pivot_root"] {
            executable(
                &bin.join(tool),
                &format!("printf '{tool} %s\\n' \"$*\" >>'{log}'\n"),
            );
        }
        for tool in ["mkdir", "ln", "touch"] {
            executable(
                &bin.join(tool),
                &format!(
                    r#"if [ -n "${{FAKE_NS:-}}" ]; then
  for target; do :; done
  printf 'create %s\n' "$target" >>'{log}'
fi
exec {real} "$@"
"#,
                    real = real_tool(tool),
                ),
            );
        }
        // Logs the template and creates the folder in `vartmp` of the test,
        // or fails with the control `mktemp`.
        executable(
            &bin.join("mktemp"),
            &format!(
                r#"printf 'mktemp %s\n' "$*" >>'{log}'
[ "$(cat '{refuse}' 2>/dev/null)" != mktemp ] || exit 1
exec {real} -d '{vartmp}'/cargo-offload.XXXXXXXX
"#,
                real = real_tool("mktemp"),
                vartmp = path_str(&self.path("vartmp")),
            ),
        );
    }

    /// A script that runs `command` in `crates/app` of the worktree
    /// `local/project`, with the local `CARGO_HOME` `cargo_home`.
    fn script(&self, cargo_home: &Path, command: &str) -> RemoteScript {
        self.builder(cargo_home, &[], command).build()
    }

    /// [`Host::script`] as a builder, with the outside folders `outside`.
    fn builder(&self, cargo_home: &Path, outside: &[PathBuf], command: &str) -> ScriptBuilder {
        self.builder_with_rustup(cargo_home, None, outside, command)
    }

    /// A script with an optional local `RUSTUP_HOME`.
    fn builder_with_rustup(
        &self,
        cargo_home: &Path,
        rustup_home: Option<&Path>,
        outside: &[PathBuf],
        command: &str,
    ) -> ScriptBuilder {
        let home_word = |rel: &str| ShellWord::home_path(rel).expect("home path");
        let paths = SamePaths::new(
            cargo_home,
            rustup_home,
            &self.path("local/project"),
            outside,
            "crates/app",
            ROOT,
            &self.key,
        )
        .expect("valid paths");
        let workspace = self.workspace();
        RemoteScript::builder(
            home_word(&workspace),
            home_word(&format!("{workspace}/src/crates/app")),
            ScriptCommand::new(word("sh"))
                .arg(word("-c"))
                .arg(word(command)),
        )
        .same_paths(paths)
    }

    fn start(&self, script: &RemoteScript) -> Call {
        self.start_prefix(&script.stdin_prefix())
    }

    /// Starts a script from its standard input `prefix`, in the framing of
    /// [`RemoteScript::stdin_prefix`].
    fn start_prefix(&self, prefix: &[u8]) -> Call {
        let toolchain = fs::read_to_string(self.path("ctl/path-prefix"))
            .map(|path| format!("{path}:"))
            .unwrap_or_default();
        let path = format!(
            "{toolchain}{}:{}",
            path_str(&self.path("bin")),
            std::env::var("PATH").expect("PATH names the shell tools")
        );
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(BOOTSTRAP_COMMAND)
            .env("PATH", path)
            .env("HOME", self.path("home"))
            .env_remove("CARGO_HOME")
            .env_remove("RUSTUP_HOME")
            .env_remove("TMPDIR")
            .env_remove("FAKE_NS")
            .current_dir(self.path("home"))
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("sh runs");
        let mut stdin = child.stdin.take().expect("piped");
        stdin.write_all(prefix).expect("write script");
        let stdout = BufReader::new(child.stdout.take().expect("piped"));
        let group = ProcessGroup::new(&child);
        Call {
            child,
            stdin: Some(stdin),
            stdout,
            group: Some(group),
        }
    }

    /// Runs `script` to its end: the status line, the rest of the output,
    /// and the exit status. Standard input stays open, as the client keeps
    /// it, so the watcher does not stop the command.
    fn run(&self, script: &RemoteScript) -> (Status, String, ExitStatus) {
        self.run_prefix(&script.stdin_prefix())
    }

    fn run_prefix(&self, prefix: &[u8]) -> (Status, String, ExitStatus) {
        let mut call = self.start_prefix(prefix);
        let status = call.status();
        let (rest, exit) = call.finish();
        (status, rest, exit)
    }

    /// Runs `script` as [`Host::run`] does, with the namespace setup
    /// mirroring the folder `mirror` in place of `/`.
    fn run_mirroring(&self, script: &RemoteScript, mirror: &Path) -> (Status, String, ExitStatus) {
        let product = "\nmirror=/\n";
        assert_eq!(
            script.as_str().matches(product).count(),
            1,
            "the setup mirrors `/`"
        );
        let text = script
            .as_str()
            .replace(product, &format!("\nmirror={}\n", mirror.display()));
        self.run_prefix(format!("{}\n{text}", text.len()).as_bytes())
    }

    /// Checks the end of a run of [`PRINT`] in the namespace: the command
    /// ran in the local work folder with the local `CARGO_HOME`.
    fn assert_printed_in_namespace(
        &self,
        cargo_home: &Path,
        (status, rest, exit): (Status, String, ExitStatus),
    ) {
        assert_eq!(status, Status::Ready(Some(PathMethod::Namespace)));
        let local_dir = self.path("local/project/crates/app");
        assert_eq!(
            rest,
            format!("{}\n{}\n", local_dir.display(), cargo_home.display())
        );
        assert_eq!(exit.code(), Some(0));
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn entries(&self, dir: &str) -> BTreeSet<String> {
        fs::read_dir(self.path(dir))
            .expect("read folder")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .into_string()
                    .expect("UTF-8")
            })
            .collect()
    }

    fn new_root(&self) -> String {
        format!(
            "{}/root",
            self.path("home").join(self.workspace()).display()
        )
    }

    /// A rustup home and its 1.99.1 toolchain bin, with that bin first on
    /// the fake host's `PATH` as the plain-mode step leaves it.
    fn rustup_toolchain(&self) -> (PathBuf, PathBuf) {
        let home = self.path("home/.rustup");
        let toolchain = home.join("toolchains/1.99.1-x86_64-unknown-linux-gnu/bin");
        fs::create_dir_all(&toolchain).expect("remote toolchain");
        fs::write(self.path("ctl/path-prefix"), path_str(&toolchain)).expect("PATH prefix");
        (home, toolchain)
    }
}

struct Call {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    group: Option<ProcessGroup>,
}

impl Call {
    fn status(&mut self) -> Status {
        let mut line = Vec::new();
        self.stdout.read_until(b'\n', &mut line).expect("read");
        Status::parse(&line).expect("a status line")
    }

    fn finish(&mut self) -> (String, ExitStatus) {
        let mut rest = String::new();
        self.stdout.read_to_string(&mut rest).expect("read stdout");
        let status = self.child.wait().expect("wait");
        self.group.take().expect("call is unfinished").disarm();
        (rest, status)
    }
}

/// A mount of the log: its target and its type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mount<'a> {
    Tmpfs(&'a str),
    Overlay(&'a str),
    Bind(&'a str),
}

impl<'a> Mount<'a> {
    fn parse(args: &'a str) -> Self {
        let target = args.rsplit(' ').next().expect("a target");
        if args.starts_with("-t tmpfs ") {
            Self::Tmpfs(target)
        } else if args.starts_with("-t overlay ") {
            Self::Overlay(target)
        } else {
            Self::Bind(target)
        }
    }

    fn target(self) -> &'a str {
        match self {
            Self::Tmpfs(target) | Self::Overlay(target) | Self::Bind(target) => target,
        }
    }
}

/// Checks that every entry that the setup created lies in a mount of the
/// setup itself, a `tmpfs` or the upper layer of an overlay: the deepest
/// mount above it, at the time of the creation, is not a bind of a host
/// folder. Returns the mounts of the last namespace in order.
fn assert_creations_in_own_mounts(log: &[String]) -> Vec<Mount<'_>> {
    let mut mounts: Vec<Mount<'_>> = Vec::new();
    let mut created = 0;
    for line in log {
        if line.starts_with("unshare ") && line.contains(" --mount") {
            mounts.clear();
        } else if let Some(args) = line.strip_prefix("mount ") {
            mounts.push(Mount::parse(args));
        } else if let Some(target) = line.strip_prefix("create ") {
            created += 1;
            let deepest = mounts
                .iter()
                .filter(|mount| target.starts_with(&format!("{}/", mount.target())))
                .max_by_key(|mount| mount.target().len());
            assert!(
                matches!(deepest, Some(Mount::Tmpfs(_) | Mount::Overlay(_))),
                "{target} lies in {deepest:?}, not in a mount of the setup: {log:#?}"
            );
        }
    }
    assert!(created > 0, "the setup created its mount points: {log:#?}");
    mounts
}

const PRINT: &str = r#"pwd -P; echo "${CARGO_HOME-unset}""#;

/// A failed namespace step selects the direct method when the remote user
/// can create the local `CARGO_HOME`, with the reason of the failed step.
#[test]
fn a_refused_namespace_step_falls_back_to_the_direct_path_with_its_reason() {
    for (step, reason) in [
        ("unshare", NamespaceRefusal::UserNamespace),
        ("propagation", NamespaceRefusal::Mount),
        ("mount", NamespaceRefusal::Mount),
        ("overlay", NamespaceRefusal::Mount),
        ("map-user", NamespaceRefusal::MapUser),
    ] {
        println!("step: {step}");
        let host = Host::new();
        host.refuse(step);
        let cargo_home = host.path("host/me/.cargo");
        let (status, rest, exit) = host.run(&host.script(&cargo_home, PRINT));
        assert_eq!(
            status,
            Status::Ready(Some(PathMethod::Direct(reason))),
            "{step}"
        );
        let remote_dir = host.remote_src().join("crates/app");
        assert_eq!(
            rest,
            format!("{}\n{}\n", remote_dir.display(), cargo_home.display())
        );
        assert_eq!(exit.code(), Some(0));
        assert!(cargo_home.is_dir(), "the direct method creates CARGO_HOME");
    }
}

/// When the remote user cannot create the local `CARGO_HOME` either, the
/// command keeps its own `CARGO_HOME`. The local path runs through a file
/// on the host, so no user can create it; the refusals come before the
/// setup, which would refuse that path itself.
#[test]
fn a_refused_namespace_and_an_unusable_path_run_without_local_paths() {
    for (step, reason) in [
        ("unshare", NamespaceRefusal::UserNamespace),
        ("propagation", NamespaceRefusal::Mount),
    ] {
        println!("step: {step}");
        let host = Host::new();
        host.refuse(step);
        fs::write(host.path("host/file"), "").expect("file");
        let (status, rest, exit) = host.run(&host.script(&host.path("host/file/.cargo"), PRINT));
        assert_eq!(
            status,
            Status::Ready(Some(PathMethod::Unmirrored(reason))),
            "{step}"
        );
        let remote_dir = host.remote_src().join("crates/app");
        assert_eq!(rest, format!("{}\nunset\n", remote_dir.display()));
        assert_eq!(exit.code(), Some(0));
    }
}

/// Each path method runs the command without mbx's `OUT_DIR` sharing and
/// without managed targets (D-044, D-045).
#[test]
fn every_path_method_runs_the_command_with_the_mbx_settings_of_the_tool() {
    const SETTINGS: &str = r#"echo "${MBX_SHARE_OUT_DIR-unset} ${MBX_TARGET_VIEWS-unset}""#;
    let mut methods = Vec::new();
    for (refusal, cargo_home) in [
        (None, "host/me/.cargo"),
        (Some("unshare"), "host/me/.cargo"),
        (Some("unshare"), "host/file/.cargo"),
    ] {
        let host = Host::new();
        if let Some(step) = refusal {
            host.refuse(step);
        }
        fs::write(host.path("host/file"), "").expect("file");
        let (status, rest, exit) = host.run(&host.script(&host.path(cargo_home), SETTINGS));
        println!("step: {status:?}");
        assert_eq!(
            (rest.as_str(), exit.code()),
            ("0 0\n", Some(0)),
            "{status:?}"
        );
        methods.push(status);
    }
    assert_eq!(
        methods,
        [
            Status::Ready(Some(PathMethod::Namespace)),
            Status::Ready(Some(PathMethod::Direct(NamespaceRefusal::UserNamespace))),
            Status::Ready(Some(PathMethod::Unmirrored(
                NamespaceRefusal::UserNamespace
            ))),
        ]
    );
}

#[test]
fn a_symbolic_link_in_a_local_path_refuses_the_namespace() {
    let host = Host::new();
    symlink(host.path("host"), host.path("link")).expect("symlink");
    let (status, ..) = host.run(&host.script(&host.path("link/.cargo"), PRINT));
    assert_eq!(
        status,
        Status::Ready(Some(PathMethod::Direct(NamespaceRefusal::HostPath)))
    );
}

/// The namespace runs the command in the local work folder with the local
/// `CARGO_HOME`. The deepest existing folder of `CARGO_HOME` gets one
/// overlay, and the missing folders go into its upper layer; the host
/// folders at the local paths stay as they were.
#[test]
fn the_namespace_creates_entries_only_in_its_own_mounts() {
    let host = Host::new();
    fs::write(host.path("host/real"), "").expect("host entry");
    let cargo_home = host.path("host/missing/.cargo");
    host.assert_printed_in_namespace(&cargo_home, host.run(&host.script(&cargo_home, PRINT)));

    let log = host.log();
    let mounts = assert_creations_in_own_mounts(&log);
    let new_root = host.new_root();
    let upper = format!("{new_root}/.cargo-offload-upper");
    let cover = format!("{new_root}{}", host.path("host").display());
    let own: Vec<Mount<'_>> = mounts
        .into_iter()
        .filter(|mount| !matches!(mount, Mount::Bind(_)))
        .collect();
    assert_eq!(
        own,
        [
            Mount::Tmpfs(&new_root),
            Mount::Tmpfs(&upper),
            Mount::Overlay(&cover)
        ]
    );
    let lower = format!("lowerdir={},", host.path("host").display());
    assert!(
        log.iter()
            .any(|line| line.starts_with("mount -t overlay -o ") && line.contains(&lower)),
        "{log:#?}"
    );
    assert!(
        log.iter()
            .any(|line| line == &format!("create {cover}/missing/.cargo"))
    );
    assert_eq!(host.entries("host"), BTreeSet::from(["real".to_owned()]));
    assert_eq!(
        host.entries("local/project"),
        BTreeSet::from(["crates".to_owned()])
    );
}

/// Plain mode shows the selected remote rustup home at the local path and
/// puts the toolchain bin below that mirror first on `PATH`.
#[test]
fn the_namespace_uses_the_mirrored_rustup_home_and_toolchain() {
    let host = Host::new();
    let (remote, _) = host.rustup_toolchain();
    let local = host.path("local/rustup-home");
    let command = r#"printf '%s\n%s\n' "$RUSTUP_HOME" "${PATH%%:*}""#;
    let script = host
        .builder_with_rustup(
            &host.path("host/missing/.cargo"),
            Some(&local),
            &[],
            command,
        )
        .build();
    let (status, rest, exit) = host.run(&script);
    assert_eq!(status, Status::Ready(Some(PathMethod::Namespace)));
    let expected_toolchain = local.join("toolchains/1.99.1-x86_64-unknown-linux-gnu/bin");
    assert_eq!(
        rest,
        format!("{}\n{}\n", local.display(), expected_toolchain.display())
    );
    assert_eq!(exit.code(), Some(0));
    let bind = format!(
        "mount --rbind {} {}{}",
        remote.display(),
        host.new_root(),
        local.display()
    );
    let log = host.log();
    assert!(log.contains(&bind), "missing {bind:?} in {log:#?}");
    assert!(!local.exists(), "the real local path stays absent");
}

/// A rustup home whose local and remote paths already agree needs neither
/// a bind nor an environment override.
#[test]
fn equal_rustup_paths_skip_the_mirror_and_environment_override() {
    let host = Host::new();
    let (home, toolchain) = host.rustup_toolchain();
    let command = r#"printf '%s\n%s\n' "${RUSTUP_HOME-unset}" "${PATH%%:*}""#;
    let script = host
        .builder_with_rustup(&host.path("host/missing/.cargo"), Some(&home), &[], command)
        .build();
    let (status, rest, exit) = host.run(&script);
    assert_eq!(status, Status::Ready(Some(PathMethod::Namespace)));
    assert_eq!(rest, format!("unset\n{}\n", toolchain.display()));
    assert_eq!(exit.code(), Some(0));
    let bind = format!("mount --rbind {} ", home.display());
    assert!(!host.log().iter().any(|line| line.starts_with(&bind)));
}

/// When the deepest existing folder is the remote home itself, the setup
/// binds each entry of the home back over the overlay, so writes into the
/// home folders reach the disk; the missing folders go into the upper
/// layer only.
#[test]
fn a_cover_of_the_remote_home_binds_each_home_entry_back() {
    let host = Host::new();
    let home = host.path("home");
    let cargo_home = home.join("missing/.cargo");
    let (status, ..) = host.run(&host.script(&cargo_home, PRINT));
    assert_eq!(status, Status::Ready(Some(PathMethod::Namespace)));

    let log = host.log();
    assert_creations_in_own_mounts(&log);
    let cover = format!("{}{}", host.new_root(), home.display());
    assert!(
        log.iter()
            .any(|line| line == &format!("create {cover}/missing/.cargo"))
    );
    for entry in [".cache", ".config"] {
        let entry = home.join(entry);
        let bind = format!(
            "mount --rbind {} {}{}",
            entry.display(),
            host.new_root(),
            entry.display()
        );
        assert!(log.contains(&bind), "missing {bind:?} in {log:#?}");
    }
    assert!(!home.join("missing").exists(), "the real home is unchanged");
}

/// Inside a namespace of this tool, `/` holds `.cargo-offload-upper`. A
/// nested setup creates its own mount point of that name before the binds,
/// so the binds skip the entry of the outer namespace. The setup mirrors a
/// test folder that holds the entry in place of `/`.
#[test]
fn a_nested_setup_creates_its_upper_mount_point_before_the_binds() {
    let host = Host::new();
    let mirror = host.path("mirror");
    for entry in [".cargo-offload-upper", "usr"] {
        fs::create_dir_all(mirror.join(entry)).expect("mirror entry");
    }
    let cargo_home = host.path("host/missing/.cargo");
    let script = host.script(&cargo_home, PRINT);
    host.assert_printed_in_namespace(&cargo_home, host.run_mirroring(&script, &mirror));

    let log = host.log();
    assert_creations_in_own_mounts(&log);
    let bind = |entry: &str| {
        format!(
            "mount --rbind {} {}/{entry}",
            mirror.join(entry).display(),
            host.new_root()
        )
    };
    assert!(log.contains(&bind("usr")), "{log:#?}");
    assert!(!log.contains(&bind(".cargo-offload-upper")), "{log:#?}");
}

/// The namespace shows each outside folder at its local path from
/// `outside/` of the workspace. Paths that share their deepest existing
/// folder share one overlay, and a missing folder goes into the upper
/// layer of its cover.
#[test]
fn the_namespace_shows_the_outside_folders_at_their_local_paths() {
    let host = Host::new();
    let cargo_home = host.path("host/missing/.cargo");
    let outside = [host.path("host/missing/dep"), host.path("local/lib")];
    let script = host.builder(&cargo_home, &outside, PRINT).build();
    host.assert_printed_in_namespace(&cargo_home, host.run(&script));

    let log = host.log();
    let mounts = assert_creations_in_own_mounts(&log);
    let new_root = host.new_root();
    let overlays: BTreeSet<String> = mounts
        .iter()
        .filter_map(|mount| match mount {
            Mount::Overlay(target) => Some((*target).to_owned()),
            Mount::Tmpfs(_) | Mount::Bind(_) => None,
        })
        .collect();
    let cover = |dir: &str| format!("{new_root}{}", host.path(dir).display());
    assert_eq!(overlays, BTreeSet::from([cover("host"), cover("local")]));
    let workspace = host.path("home").join(host.workspace());
    for folder in &outside {
        let bind = format!(
            "mount --rbind {}/outside{} {new_root}{}",
            workspace.display(),
            folder.display(),
            folder.display()
        );
        assert!(log.contains(&bind), "missing {bind:?} in {log:#?}");
        let create = format!("create {new_root}{}", folder.display());
        assert!(log.contains(&create), "missing {create:?} in {log:#?}");
    }
    assert!(!host.path("host/missing").exists(), "the host is unchanged");
    assert!(!host.path("local/lib").exists(), "the host is unchanged");
}

/// In the namespace, `TMPDIR` is a folder of the call from `mktemp` in
/// `/var/tmp`; the exit trap removes it after the call.
#[test]
fn the_namespace_tmpdir_is_a_folder_of_the_call_that_the_exit_removes() {
    let host = Host::new();
    let command = r#"echo "$TMPDIR"; echo build >"$TMPDIR/file"; cat "$TMPDIR/file""#;
    let (status, rest, exit) = host.run(&host.script(&host.path("host/.cargo"), command));
    assert_eq!(status, Status::Ready(Some(PathMethod::Namespace)));
    assert!(
        host.log()
            .contains(&"mktemp -d /var/tmp/cargo-offload.XXXXXXXX".to_owned())
    );
    let (tmpdir, rest) = rest.split_once('\n').expect("two lines");
    assert!(
        tmpdir.starts_with(&format!("{}/cargo-offload.", host.path("vartmp").display())),
        "{tmpdir}"
    );
    assert_eq!((rest, exit.code()), ("build\n", Some(0)));
    assert!(
        host.entries("vartmp").is_empty(),
        "the exit trap removes TMPDIR"
    );
}

/// When `mktemp` fails, the namespace still runs, with the `TMPDIR` of the
/// host.
#[test]
fn a_failed_tmpdir_keeps_the_tmpdir_of_the_host() {
    let host = Host::new();
    host.refuse("mktemp");
    let (status, rest, exit) =
        host.run(&host.script(&host.path("host/.cargo"), r#"echo "${TMPDIR-unset}""#));
    assert_eq!(status, Status::Ready(Some(PathMethod::Namespace)));
    assert_eq!((rest.as_str(), exit.code()), ("unset\n", Some(0)));
}

/// The command in the namespace keeps the process group of the call, so the
/// watcher stops it at the end of standard input.
#[test]
fn closing_stdin_stops_a_command_in_the_namespace() {
    let host = Host::new();
    let script = host.script(&host.path("host/.cargo"), "echo started; exec sleep 1000");
    let mut call = host.start(&script);
    assert_eq!(call.status(), Status::Ready(Some(PathMethod::Namespace)));
    let mut line = String::new();
    call.stdout.read_line(&mut line).expect("read");
    assert_eq!(line, "started\n");

    println!("step: close stdin");
    drop(call.stdin.take());
    let (rest, exit) = call.finish();
    assert_eq!(rest, "");
    assert_eq!(exit.signal(), Some(SIGTERM), "{exit}");
}

/// In the namespace, Cargo names its target folder below the local
/// worktree. The report gives it relative to the worktree and lists the
/// same folder below the remote work tree (D-040).
#[test]
fn the_report_maps_the_target_folder_of_the_namespace_to_the_remote_work_tree() {
    let host = Host::new();
    let named = host.path("local/project/target");
    executable(
        &host.path("bin/cargo"),
        &format!(
            "[ \"$1\" = metadata ] || exit 64\n\
             printf '%s\\n' '{{\"resolve\":null,\"target_directory\":\"{}\"}}'\n",
            named.display()
        ),
    );
    let profile = host.remote_src().join("target/debug");
    fs::create_dir_all(&profile).expect("profile folder");
    fs::write(profile.join(".cargo-lock"), "").expect("lock file");
    let marker = ReportMarker::new([0x11; 16]);
    let tree = ShellWord::home_path(&format!("{}/src", host.workspace())).expect("home path");
    let script = host
        .builder(&host.path("host/.cargo"), &[], "echo built")
        .target_report(TargetReportStep::new(
            marker.clone(),
            tree,
            CallTime::from_nanos(1),
            None,
            TargetArgs::default(),
            ManifestScope::All,
        ))
        .build();

    let (status, rest, exit) = host.run(&script);

    assert_eq!(status, Status::Ready(Some(PathMethod::Namespace)));
    assert_eq!(exit.code(), Some(0));
    let marker = String::from_utf8(marker.as_bytes().to_vec()).expect("an ASCII marker");
    let (before, report) = rest.split_once(&marker).expect("a report");
    assert_eq!(before, "built\n");
    let report = TargetReport::parse(report.as_bytes()).expect("a valid report");
    assert_eq!(report.target(), &CargoTarget::Worktree("target".to_owned()));
    assert_eq!(
        report.profiles(),
        [ProfileDir::parse("debug").expect("profile")]
    );
}
