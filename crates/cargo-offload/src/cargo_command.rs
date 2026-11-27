//! One Cargo command on the remote host in Nix mode: the snapshot and its
//! pack, the dev shell derivation with the parallel check of D-021, the
//! remote call with its repairs, and the exit code of Cargo.
//!
//! See `docs/architecture.md`, section "Execution model", and the status
//! lines in `docs/transport.md`, section "Status line".

use std::{
    env,
    error::Error,
    ffi::OsString,
    fmt::{self, Display, Formatter},
    io::{self, Write},
    panic,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::Arc,
    thread::{self, JoinHandle},
};

use offload_core::{
    ClientId, CommitId, KeyError, NixSteps, QuoteError, RemoteScript, Repair, RepositoryKey,
    ScriptCommand, ScriptStep, ShellWord, SourceSync, Status, StoreDerivation, SyncPlan,
    TerminalStyle, WorktreeKey,
};

use crate::{
    cli::Host,
    local_state::{LocalStateError, load_or_create_client_id, state_dir},
    nix::{EnvMode, Flake, NixCli, NixError, NixState, NixSystem, ToolchainRefused, system_query},
    runner::{self, CallStop, RunError, RunOutcome, local_terminal_style},
    ssh_session::{SessionError, SshSession},
    sync::{
        confirmed::{ConfirmedError, ConfirmedSnapshots},
        snapshot::{Repository, SnapshotError},
    },
};

/// The remote state folder, relative to the home folder of the remote user
/// (`docs/architecture.md`, section "Remote layout").
const REMOTE_ROOT: &str = ".cache/cargo-offload";

/// `ssh` exits with 255 when the connection fails, and when the remote
/// command ends by a signal, as after a stop by the remote watchdog.
const SSH_FAILED: i32 = 255;

/// Runs `cargo <args>` on `host` in the folder that matches the current
/// folder, and returns the exit code of Cargo.
pub fn run(host: Host, args: &[OsString]) -> Result<u8, CargoError> {
    let current_dir = env::current_dir().map_err(CargoError::CurrentDir)?;
    let repository = Repository::discover(&current_dir)?;
    let state_dir = state_dir(env::var_os("XDG_STATE_HOME"), env::var_os("HOME"))?;
    let client = load_or_create_client_id(&state_dir)?;
    let command = CargoCommand::new(
        repository,
        &current_dir,
        &host,
        client,
        args,
        local_terminal_style(),
    )?;
    let session = SshSession::open(host)?;
    let nix_state = NixState::new(state_dir);
    let system = nix_state.remote_system(session.host(), || {
        system_query(session.options(), session.host())
    })?;
    let nix = NixCli::default();
    let remote = SshRemote {
        session: &session,
        nix: &nix,
    };
    command.run(&remote, &nix, &nix_state, &system, &mut io::stdout().lock())
}

/// The remote host as a Cargo command uses it.
pub trait RemoteHost {
    /// A transport that runs
    /// [`BOOTSTRAP_COMMAND`](offload_core::BOOTSTRAP_COMMAND) on the remote
    /// host. See [`runner::run`].
    fn script_command(&self) -> Command;

    /// Copies `drv` to the remote host: the repair of `stale env`.
    fn copy_derivation(&self, drv: &StoreDerivation) -> Result<(), NixError>;
}

/// The remote host behind the shared SSH connection.
struct SshRemote<'a> {
    session: &'a SshSession,
    nix: &'a NixCli,
}

impl RemoteHost for SshRemote<'_> {
    fn script_command(&self) -> Command {
        self.session.script_command()
    }

    fn copy_derivation(&self, drv: &StoreDerivation) -> Result<(), NixError> {
        self.nix
            .copy_derivation(self.session.options(), self.session.host(), drv)
    }
}

/// A Cargo command, resolved from the local worktree.
#[derive(Debug)]
pub struct CargoCommand {
    repository: Repository,
    confirmed: ConfirmedSnapshots,
    flake: Flake,
    worktree: WorktreeKey,
    sync: SourceSync,
    /// `ws/<worktree key>/src/<current folder relative to the worktree>`
    /// as a home path, so Cargo starts in the same relative folder as it
    /// would locally.
    work_dir: ShellWord,
    cargo: ScriptCommand,
    terminal: TerminalStyle,
}

impl CargoCommand {
    /// The command `cargo <args>` from `current_dir`, inside the worktree
    /// of `repository`, for `host`.
    ///
    /// The project must have a `flake.nix` at the top of the worktree
    /// (D-003); plain mode does not exist yet. Every argument goes into the
    /// remote script quoted, so it must be valid UTF-8. `run` is refused:
    /// it builds remotely and runs locally (D-007), which needs the target
    /// sync, and a remote run is a follow-up (D-008).
    pub fn new(
        repository: Repository,
        current_dir: &Path,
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
            repository,
            flake,
            worktree,
            sync,
            work_dir,
            cargo: ScriptCommand::new(fixed_word("cargo")).args(args),
            terminal,
        })
    }

    /// Runs the command on `remote` with the dev shell of `system`, copies
    /// the output of Cargo to `output`, and returns the exit code of Cargo.
    ///
    /// The calls repair `stale tree` and `stale env` once each. A call ends
    /// at most once with a restart for a changed dev shell, because the
    /// derivation is confirmed after it. The loop therefore ends.
    pub fn run(
        &self,
        remote: &impl RemoteHost,
        nix: &NixCli,
        state: &NixState,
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
                RunOutcome::Finished(status) => {
                    // `ready` came, so the remote repository holds the
                    // snapshot, whatever the exit code of Cargo.
                    self.confirmed
                        .confirm(&self.worktree, sync.plan.snapshot())?;
                    return cargo_exit(status);
                }
                RunOutcome::Repair(repair) => {
                    repairs.record(repair)?;
                    match repair {
                        Repair::StaleTree => {
                            eprintln!(
                                "cargo-offload: the remote host lacks a confirmed snapshot; \
                                 sending a full pack"
                            );
                            self.confirmed.forget_all()?;
                            sync = self.prepare_sync()?;
                        }
                        Repair::StaleEnv => {
                            eprintln!(
                                "cargo-offload: copying the dev shell derivation to the remote \
                                 host"
                            );
                            remote.copy_derivation(dev_shell.drv())?;
                        }
                        Repair::MissingRustup => {
                            debug_assert!(false, "Repairs::record rejects missing rustup");
                            unreachable!("Repairs::record rejects missing rustup");
                        }
                    }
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

    /// Takes the snapshot and builds its pack against the confirmed
    /// snapshots.
    ///
    /// When git fails because the user's `git gc` removed an object that
    /// the tool index or a confirmed snapshot names, the tool index and the
    /// confirmed record of the host go, and one full snapshot and pack
    /// follow. A second failure is an error.
    fn prepare_sync(&self) -> Result<PreparedSync, CargoError> {
        let assumed = self.confirmed.load()?;
        let error = match self.snapshot_and_pack(assumed.clone()) {
            Ok(prepared) => return Ok(prepared),
            Err(error) => error,
        };
        if !self.repository.lost_object(&error, &assumed)? {
            return Err(CargoError::Snapshot(error));
        }
        eprintln!(
            "cargo-offload: an object of the snapshot state is gone, probably after `git gc`; \
             taking a full snapshot"
        );
        self.repository.reset_index()?;
        self.confirmed.forget_all()?;
        self.snapshot_and_pack(Vec::new())
            .map_err(CargoError::SnapshotAfterReset)
    }

    fn snapshot_and_pack(&self, assumed: Vec<CommitId>) -> Result<PreparedSync, SnapshotError> {
        let plan = SyncPlan::new(self.repository.snapshot()?, assumed);
        let pack = self.repository.pack(&plan)?;
        Ok(PreparedSync { plan, pack })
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
            .terminal(self.terminal)
            .build()
    }
}

/// A snapshot and the pack that carries it, if the plan needs one.
struct PreparedSync {
    plan: SyncPlan,
    pack: Option<Vec<u8>>,
}

/// The dev shell derivation of the calls (D-021).
enum DevShell {
    /// The last known derivation. The evaluation runs on `check`, and stops
    /// `stop` when it does not give `drv`.
    Assumed {
        drv: StoreDerivation,
        stop: Arc<CallStop>,
        check: JoinHandle<Result<StoreDerivation, NixError>>,
    },
    /// The evaluation gave `drv`. Nothing stops `stop`.
    Confirmed {
        drv: StoreDerivation,
        stop: Arc<CallStop>,
    },
}

/// The result of [`DevShell::settle`].
enum Settled {
    /// The calls used the derivation that the evaluation gave.
    Same,
    /// The evaluation gave another derivation; the call must run again.
    Changed,
}

impl DevShell {
    /// With a last known derivation of the worktree and the system, the
    /// calls start with it while the evaluation runs on its own thread.
    /// Without one, the evaluation runs first.
    ///
    /// The thread is not joined on an error path, so a failed call does
    /// not wait for the evaluation; there is no timeout on it (D-033).
    fn start(
        flake: &Flake,
        nix: &NixCli,
        state: &NixState,
        worktree: &WorktreeKey,
        system: &NixSystem,
    ) -> Result<Self, CargoError> {
        let stop = Arc::new(CallStop::default());
        let Some(drv) = state.last_known(worktree, system)? else {
            let drv = flake.evaluate(nix, system)?;
            state.remember(worktree, system, &drv)?;
            return Ok(Self::Confirmed { drv, stop });
        };
        let check = thread::spawn({
            let (flake, nix, system) = (flake.clone(), nix.clone(), system.clone());
            let (assumed, stop) = (drv.clone(), Arc::clone(&stop));
            move || {
                let evaluated = flake.evaluate(&nix, &system);
                if evaluated.as_ref().ok() != Some(&assumed) {
                    stop.stop();
                }
                evaluated
            }
        });
        Ok(Self::Assumed { drv, stop, check })
    }

    fn drv(&self) -> &StoreDerivation {
        match self {
            Self::Assumed { drv, .. } | Self::Confirmed { drv, .. } => drv,
        }
    }

    fn stop(&self) -> &CallStop {
        match self {
            Self::Assumed { stop, .. } | Self::Confirmed { stop, .. } => stop,
        }
    }

    /// Waits for the evaluation and confirms the derivation. A new
    /// derivation becomes the last known one. Its calls get a new stop,
    /// because the evaluation stopped the old one.
    fn settle(
        self,
        state: &NixState,
        worktree: &WorktreeKey,
        system: &NixSystem,
    ) -> Result<(Self, Settled), CargoError> {
        let (drv, stop, check) = match self {
            confirmed @ Self::Confirmed { .. } => return Ok((confirmed, Settled::Same)),
            Self::Assumed { drv, stop, check } => (drv, stop, check),
        };
        let evaluated = check
            .join()
            .unwrap_or_else(|payload| panic::resume_unwind(payload))?;
        if evaluated == drv {
            return Ok((Self::Confirmed { drv, stop }, Settled::Same));
        }
        state.remember(worktree, system, &evaluated)?;
        let restarted = Self::Confirmed {
            drv: evaluated,
            stop: Arc::new(CallStop::default()),
        };
        Ok((restarted, Settled::Changed))
    }
}

/// The repairs of one command. Each repair runs at most once: after it,
/// the remote host has no reason to answer it again.
#[derive(Debug, Default)]
struct Repairs {
    stale_tree: bool,
    stale_env: bool,
}

impl Repairs {
    fn record(&mut self, repair: Repair) -> Result<(), CargoError> {
        let done = match repair {
            Repair::StaleTree => &mut self.stale_tree,
            Repair::StaleEnv => &mut self.stale_env,
            // The Nix mode script has no rustup guard.
            Repair::MissingRustup => return Err(CargoError::UnexpectedRepair(repair)),
        };
        if *done {
            return Err(CargoError::RepeatedRepair(repair));
        }
        *done = true;
        Ok(())
    }
}

/// The exit code of Cargo from the exit status of the transport after
/// `ready`.
fn cargo_exit(status: ExitStatus) -> Result<u8, CargoError> {
    match status.code() {
        Some(SSH_FAILED) => Err(CargoError::Connection),
        Some(code) => Ok(u8::try_from(code).expect("an exit code on Unix is 0 to 255")),
        None => Err(CargoError::Signal(status)),
    }
}

fn fixed_word(text: &'static str) -> ShellWord {
    ShellWord::quote(text).expect("fixed words hold no NUL byte")
}

/// A Cargo command that did not run to the end of Cargo.
#[derive(Debug)]
pub enum CargoError {
    /// The current folder cannot be read.
    CurrentDir(io::Error),
    /// The local state folder or the client ID is not usable.
    LocalState(LocalStateError),
    /// The snapshot or its pack failed.
    Snapshot(SnapshotError),
    /// The snapshot or its pack failed again after the reset of the tool
    /// index.
    SnapshotAfterReset(SnapshotError),
    /// The record of confirmed snapshots is not usable.
    Confirmed(ConfirmedError),
    /// The project has no `flake.nix`, and plain mode does not exist yet.
    PlainMode,
    /// `run`, which needs the target sync.
    RunNotYet,
    /// A `+toolchain` argument in Nix mode.
    Toolchain(ToolchainRefused),
    /// The current folder is not inside the worktree that git reports.
    OutsideWorktree {
        current_dir: PathBuf,
        worktree: PathBuf,
    },
    /// The current folder, relative to the worktree, is not valid UTF-8.
    FolderNotUtf8(PathBuf),
    /// A Cargo argument cannot go into the remote script.
    Argument {
        argument: String,
        source: QuoteError,
    },
    /// A key of the remote layout cannot be derived.
    Key(KeyError),
    /// The SSH connection cannot start.
    Session(SessionError),
    /// A Nix step failed: the remote system, the evaluation, the state, or
    /// the copy of the derivation.
    Nix(NixError),
    /// The remote call failed outside Cargo.
    Run(RunError),
    /// The remote host answered a repair status again after its repair.
    RepeatedRepair(Repair),
    /// The remote host answered a repair status that this mode does not
    /// expect.
    UnexpectedRepair(Repair),
    /// `ssh` exited with 255: the connection failed or broke, or the
    /// remote watchdog stopped the call (D-027).
    Connection,
    /// The transport ended by a signal.
    Signal(ExitStatus),
}

impl CargoError {
    /// A call that ended without a status line and with exit code 255 lost
    /// its connection.
    fn from_run(error: RunError) -> Self {
        match &error {
            RunError::Status { exit, .. } if exit.code() == Some(SSH_FAILED) => Self::Connection,
            _ => Self::Run(error),
        }
    }

    /// The exit code of `cargo offload` for this error: 255 when `ssh`
    /// failed, as `ssh` itself exits, else 1.
    pub fn exit_code(&self) -> u8 {
        const SSH_EXIT: u8 = 255;
        match self {
            Self::Connection => SSH_EXIT,
            Self::Session(SessionError::OpenMaster(status))
                if status.code() == Some(SSH_FAILED) =>
            {
                SSH_EXIT
            }
            _ => 1,
        }
    }
}

impl Display for CargoError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::CurrentDir(_) => f.write_str("cannot read the current folder"),
            Self::LocalState(error) => error.fmt(f),
            Self::Snapshot(error) => error.fmt(f),
            Self::SnapshotAfterReset(error) => {
                write!(f, "{error}, also after a reset of the snapshot index")
            }
            Self::Confirmed(error) => error.fmt(f),
            Self::PlainMode => f.write_str(
                "this project has no flake.nix at the top of its git worktree; \
                 cargo offload supports only Nix mode for now, plain mode with rustup \
                 is not available yet",
            ),
            Self::RunNotYet => f.write_str(
                "`cargo offload run` builds remotely and runs locally; it arrives with the \
                 target sync",
            ),
            Self::Toolchain(error) => error.fmt(f),
            Self::OutsideWorktree {
                current_dir,
                worktree,
            } => write!(
                f,
                "the current folder {} is not inside the git worktree {}",
                current_dir.display(),
                worktree.display()
            ),
            Self::FolderNotUtf8(relative) => write!(
                f,
                "the current folder {} in the worktree is not valid UTF-8; the remote \
                 script takes only UTF-8 paths",
                relative.display()
            ),
            Self::Argument { argument, .. } => {
                write!(
                    f,
                    "the Cargo argument {argument:?} cannot go to the remote host"
                )
            }
            Self::Key(error) => error.fmt(f),
            Self::Session(error) => error.fmt(f),
            Self::Nix(error) => error.fmt(f),
            Self::Run(error) => error.fmt(f),
            Self::RepeatedRepair(repair) => write!(
                f,
                "the remote host answered `{}` again after its repair",
                Status::Repair(*repair).line()
            ),
            Self::UnexpectedRepair(repair) => write!(
                f,
                "the remote host answered `{}`, which Nix mode does not expect",
                Status::Repair(*repair).line()
            ),
            Self::Connection => {
                f.write_str("the SSH connection failed or broke (ssh exit code 255)")
            }
            Self::Signal(status) => write!(f, "the remote call ended by a signal ({status})"),
        }
    }
}

impl Error for CargoError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::CurrentDir(error) => Some(error),
            Self::Argument { source, .. } => Some(source),
            // These display as the inner error, so the chain skips it.
            Self::LocalState(error) => error.source(),
            Self::Snapshot(error) | Self::SnapshotAfterReset(error) => error.source(),
            Self::Confirmed(error) => error.source(),
            Self::Toolchain(error) => error.source(),
            Self::Key(error) => error.source(),
            Self::Session(error) => error.source(),
            Self::Nix(error) => error.source(),
            Self::Run(error) => error.source(),
            Self::PlainMode
            | Self::RunNotYet
            | Self::OutsideWorktree { .. }
            | Self::FolderNotUtf8(_)
            | Self::RepeatedRepair(_)
            | Self::UnexpectedRepair(_)
            | Self::Connection
            | Self::Signal(_) => None,
        }
    }
}

impl From<LocalStateError> for CargoError {
    fn from(error: LocalStateError) -> Self {
        Self::LocalState(error)
    }
}

impl From<SnapshotError> for CargoError {
    fn from(error: SnapshotError) -> Self {
        Self::Snapshot(error)
    }
}

impl From<ConfirmedError> for CargoError {
    fn from(error: ConfirmedError) -> Self {
        Self::Confirmed(error)
    }
}

impl From<ToolchainRefused> for CargoError {
    fn from(error: ToolchainRefused) -> Self {
        Self::Toolchain(error)
    }
}

impl From<KeyError> for CargoError {
    fn from(error: KeyError) -> Self {
        Self::Key(error)
    }
}

impl From<SessionError> for CargoError {
    fn from(error: SessionError) -> Self {
        Self::Session(error)
    }
}

impl From<NixError> for CargoError {
    fn from(error: NixError) -> Self {
        Self::Nix(error)
    }
}

#[cfg(test)]
#[path = "cargo_command_tests.rs"]
mod tests;
