//! One Cargo command on the remote host in Nix mode: the snapshot and its
//! pack, the dev shell derivation with the parallel check of D-021, the
//! same paths of D-026, the remote call with its repairs, and the exit code
//! of Cargo.
//!
//! See `docs/architecture.md`, section "Execution model", and the status
//! lines in `docs/transport.md`, section "Status line".

mod dev_shell;
mod error;
mod paths;
mod remote;
mod repair;

use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    panic,
    path::Path,
    thread,
};

use offload_core::{
    ClientId, NixSteps, RemoteScript, RepositoryKey, SamePaths, ScriptCommand, ScriptStep,
    ShellWord, SourceSync, StoreDerivation, SyncPlan, TerminalStyle, WorktreeKey,
};

use self::{
    dev_shell::{DevShell, Settled},
    error::cargo_exit,
    paths::local_cargo_home,
    remote::SshRemote,
    repair::Repairs,
};
pub use self::{error::CargoError, paths::PathMethods, remote::RemoteHost};
use crate::{
    cli::Host,
    local_state::{load_or_create_client_id, state_dir},
    nix::{EnvMode, Flake, NixCli, NixState, NixSystem, system_query},
    runner::{self, RunOutcome, local_terminal_style},
    ssh_session::SshSession,
    sync::{confirmed::ConfirmedSnapshots, snapshot::Repository},
};

/// The remote state folder, relative to the home folder of the remote user
/// (`docs/architecture.md`, section "Remote layout").
const REMOTE_ROOT: &str = ".cache/cargo-offload";

/// Runs `cargo <args>` on `host` in the folder that matches the current
/// folder, and returns the exit code of Cargo.
pub fn run(host: Host, args: &[OsString]) -> Result<u8, CargoError> {
    let current_dir = env::current_dir().map_err(CargoError::CurrentDir)?;
    let cargo_home = local_cargo_home(env::var_os("CARGO_HOME"), env::var_os("HOME"), &current_dir)
        .ok_or(CargoError::NoCargoHome)?;
    let repository = Repository::discover(&current_dir)?;
    let state_dir = state_dir(env::var_os("XDG_STATE_HOME"), env::var_os("HOME"))?;
    let client = load_or_create_client_id(&state_dir)?;
    let command = CargoCommand::new(
        repository,
        &current_dir,
        &cargo_home,
        &host,
        client,
        args,
        local_terminal_style(),
    )?;
    let session = SshSession::open(host)?;
    let path_methods = PathMethods::new(&state_dir);
    let nix_state = NixState::new(state_dir);
    let system = nix_state.remote_system(session.host(), || {
        system_query(session.options(), session.host())
    })?;
    let nix = NixCli::default();
    let remote = SshRemote {
        session: &session,
        nix: &nix,
    };
    command.run(
        &remote,
        &nix,
        &nix_state,
        &path_methods,
        &system,
        &mut io::stdout().lock(),
    )
}

/// A Cargo command, resolved from the local worktree.
#[derive(Debug)]
pub struct CargoCommand {
    repository: Repository,
    /// The remote host, named in the messages of the repairs.
    host: Host,
    confirmed: ConfirmedSnapshots,
    flake: Flake,
    worktree: WorktreeKey,
    sync: SourceSync,
    /// `ws/<worktree key>/src/<current folder relative to the worktree>`
    /// as a home path, so Cargo starts in the same relative folder as it
    /// would locally.
    work_dir: ShellWord,
    /// The local `CARGO_HOME` and worktree for the remote Cargo (D-026).
    same_paths: SamePaths,
    cargo: ScriptCommand,
    terminal: TerminalStyle,
}

impl CargoCommand {
    /// The command `cargo <args>` from `current_dir`, inside the worktree
    /// of `repository`, for `host`. Remote Cargo sees the local
    /// `cargo_home` and the local worktree path where the host allows it.
    ///
    /// The project must have a `flake.nix` at the top of the worktree
    /// (D-003); plain mode does not exist yet. Every argument goes into the
    /// remote script quoted, so it must be valid UTF-8. `run` is refused:
    /// it builds remotely and runs locally (D-007), which needs the target
    /// sync, and a remote run is a follow-up (D-008).
    pub fn new(
        repository: Repository,
        current_dir: &Path,
        cargo_home: &Path,
        host: &Host,
        client: ClientId,
        args: &[OsString],
        terminal: TerminalStyle,
    ) -> Result<Self, CargoError> {
        // `r` is the built-in alias of `run`.
        if args
            .first()
            .is_some_and(|subcommand| subcommand == "run" || subcommand == "r")
        {
            return Err(CargoError::RunNotYet);
        }
        let mode = EnvMode::detect(repository.worktree())?;
        let EnvMode::Nix(flake) = &mode else {
            return Err(CargoError::PlainMode);
        };
        mode.check_cargo_args(args)?;
        let flake = flake.clone();

        let relative = current_dir
            .strip_prefix(repository.worktree())
            .map_err(|_| CargoError::OutsideWorktree {
                current_dir: current_dir.to_path_buf(),
                worktree: repository.worktree().to_path_buf(),
            })?;
        let relative = relative
            .to_str()
            .ok_or_else(|| CargoError::FolderNotUtf8(relative.to_path_buf()))?;
        let repository_key = RepositoryKey::new(client, repository.common_git_dir())?;
        let worktree = WorktreeKey::new(client, repository.worktree())?;
        let sync = SourceSync::new(REMOTE_ROOT, &repository_key, &worktree)
            .expect("REMOTE_ROOT holds no NUL byte");
        let same_paths = SamePaths::new(
            cargo_home,
            repository.worktree(),
            relative,
            REMOTE_ROOT,
            &worktree,
        )?;
        let mut work_dir = format!("{REMOTE_ROOT}/ws/{}/src", worktree.as_str());
        if !relative.is_empty() {
            work_dir.push('/');
            work_dir.push_str(relative);
        }
        let work_dir = ShellWord::home_path(&work_dir)
            .expect("a relative path under REMOTE_ROOT, and paths hold no NUL byte");

        let args = args
            .iter()
            .map(|arg| {
                ShellWord::quote_os(arg).map_err(|source| CargoError::Argument {
                    argument: arg.to_string_lossy().into_owned(),
                    source,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            confirmed: repository.confirmed(host),
            host: host.clone(),
            repository,
            flake,
            worktree,
            sync,
            work_dir,
            same_paths,
            cargo: ScriptCommand::new(fixed_word("cargo")).args(args),
            terminal,
        })
    }

    /// Runs the command on `remote` with the dev shell of `system`, copies
    /// the output of Cargo to `output`, and returns the exit code of Cargo.
    /// It records the path method that the host reported in `methods`, and
    /// prints its warning when it has one.
    ///
    /// The calls repair `stale tree` and `stale env` once each. A call ends
    /// at most once with a restart for a changed dev shell, because the
    /// derivation is confirmed after it. The loop therefore ends.
    pub fn run(
        &self,
        remote: &impl RemoteHost,
        nix: &NixCli,
        state: &NixState,
        methods: &PathMethods,
        system: &NixSystem,
        output: &mut impl Write,
    ) -> Result<u8, CargoError> {
        // The snapshot runs while the dev shell is evaluated or looked up.
        let (mut sync, mut dev_shell) = thread::scope(|scope| {
            let sync = scope.spawn(|| self.prepare_sync());
            let dev_shell = DevShell::start(&self.flake, nix, state, &self.worktree, system);
            let sync = sync
                .join()
                .unwrap_or_else(|payload| panic::resume_unwind(payload));
            Ok::<_, CargoError>((sync?, dev_shell?))
        })?;
        let mut repairs = Repairs::default();
        loop {
            let script = self.script(&sync.plan, dev_shell.drv());
            let outcome = runner::run(
                remote.script_command(),
                &script,
                sync.pack.as_deref(),
                output,
                dev_shell.stop(),
            )
            .map_err(CargoError::from_run)?;
            // D-021: no result counts before the evaluation confirmed the
            // derivation of the call.
            let (settled_shell, settled) = dev_shell.settle(state, &self.worktree, system)?;
            dev_shell = settled_shell;
            if let Settled::Changed = settled {
                eprintln!(
                    "cargo-offload: the dev shell changed; running the call again with {}",
                    dev_shell.drv()
                );
                continue;
            }
            match outcome {
                RunOutcome::Finished { exit, paths } => {
                    // `ready` came, so the remote repository holds the
                    // snapshot, whatever the exit code of Cargo.
                    self.confirmed
                        .confirm(&self.worktree, sync.plan.snapshot())?;
                    let Some(method) = paths else {
                        debug_assert!(false, "the script of a Cargo command has same paths");
                        return Err(CargoError::NoPathMethod);
                    };
                    if let Some(warning) = methods.record(&self.host, method)? {
                        eprintln!("{warning}");
                    }
                    return cargo_exit(exit);
                }
                RunOutcome::Repair(repair) => {
                    repairs.record(repair)?;
                    self.repair(repair, remote, dev_shell.drv(), &mut sync)?;
                }
                RunOutcome::Stopped => {
                    debug_assert!(
                        false,
                        "only an evaluation that differs stops a call, and settle restarts then"
                    );
                    unreachable!("only an evaluation that differs stops a call");
                }
            }
        }
    }

    /// The script of one call: the sync of `plan`, the dev shell of `drv`,
    /// and Cargo in the work folder.
    fn script(&self, plan: &SyncPlan, drv: &StoreDerivation) -> RemoteScript {
        let nix = NixSteps::new(REMOTE_ROOT, &self.worktree, drv)
            .expect("REMOTE_ROOT is a fixed relative path");
        // A local folder that holds no tracked file is not in the snapshot.
        // Cargo then starts in the same empty folder as locally.
        let make_work_dir = ScriptCommand::new(fixed_word("mkdir"))
            .arg(fixed_word("-p"))
            .arg(fixed_word("--"))
            .arg(self.work_dir.clone());
        let builder = RemoteScript::builder(
            self.sync.workspace(),
            self.work_dir.clone(),
            self.cargo.clone(),
        );
        self.sync
            .apply_to(builder, plan)
            .guard(nix.guard())
            .after_pack(nix.realise())
            .after_pack(ScriptStep::command(make_work_dir))
            .command_prefix(nix.command_prefix())
            .same_paths(self.same_paths.clone())
            .terminal(self.terminal)
            .build()
    }
}

fn fixed_word(text: &'static str) -> ShellWord {
    ShellWord::quote(text).expect("fixed words hold no NUL byte")
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
