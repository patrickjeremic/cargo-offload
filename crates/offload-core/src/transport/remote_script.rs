//! The remote POSIX `sh` script of one call, and the bootstrap that starts
//! it under any login shell.
//!
//! See `docs/transport.md`, sections "Remote script", "Bootstrap",
//! "Workspace lock", and "Terminal". Every value goes into the script text
//! as a [`ShellWord`]; the fixed parts below hold no value of the caller.

use std::{
    error::Error,
    ffi::OsString,
    fmt::{self, Display, Formatter},
    num::NonZeroU16,
    slice,
};

use super::status::{Repair, Status};
use crate::{
    QuoteError, SamePaths, ShellWord,
    limits::{WATCHDOG_QUIET_TICKS, WATCHDOG_TICK},
    sync::{ReportMarker, TargetReportStep},
};

/// The command line of every remote script call.
///
/// SSH hands it to the login shell of the remote user, which is not always
/// POSIX (fish on the test host). Inside its single quotes it holds no
/// backslash and no single quote, so POSIX shells and fish read it the same
/// way. It reads the script length, then exactly that many script bytes
/// with `dd bs=1`, and runs the script in the same `sh`. The bytes after
/// the script stay on standard input for the script.
pub const BOOTSTRAP_COMMAND: &str =
    r#"sh -c 'IFS= read -r n && s=$(dd bs=1 count="$n" 2>/dev/null) && eval "$s"'"#;

/// Whether `command` is one single-quoted word after a prefix, with no
/// backslash anywhere and no single quote inside the quotes. fish and POSIX
/// shells then split it the same way.
fn is_fish_safe(command: &str) -> bool {
    command.matches('\'').count() == 2 && !command.contains('\\')
}

/// The fixed variable names of D-059 whose local values remote Cargo must
/// see. `CARGO_PROFILE_*` is the variable family of the same decision.
const CARGO_BUILD_SETTING_NAMES: [&str; 2] = ["CI", "CARGO_INCREMENTAL"];
const CARGO_PROFILE_SETTING_PREFIX: &str = "CARGO_PROFILE_";

/// The local Cargo build settings of D-059, quoted for every remote Cargo
/// call of a script.
#[derive(Clone, Debug, Default)]
pub struct CargoBuildEnv {
    assignments: Vec<ShellWord>,
}

impl CargoBuildEnv {
    /// Collects `CI`, `CARGO_INCREMENTAL`, and every `CARGO_PROFILE_*`
    /// variable from `env`, in order of their names.
    ///
    /// # Errors
    ///
    /// [`CargoBuildEnvError`] when a selected name has a value that is not
    /// UTF-8 or contains a control character, including NUL. The error names
    /// the variable, never its value.
    pub fn from_env<K, V>(env: impl IntoIterator<Item = (K, V)>) -> Result<Self, CargoBuildEnvError>
    where
        K: Into<OsString>,
        V: Into<OsString>,
    {
        let mut values: Vec<(String, OsString)> = env
            .into_iter()
            .filter_map(|(name, value)| {
                let name = name.into();
                let name = name.to_str()?;
                Self::forwards(name).then(|| (name.to_owned(), value.into()))
            })
            .collect();
        values.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
        let assignments = values
            .into_iter()
            .map(|(name, value)| {
                let value = value.to_str().ok_or_else(|| CargoBuildEnvError::Quote {
                    variable: name.clone(),
                    source: QuoteError::NotUtf8,
                })?;
                if value.chars().any(char::is_control) {
                    return Err(CargoBuildEnvError::Control { variable: name });
                }
                ShellWord::quote(&format!("{name}={value}")).map_err(|source| {
                    CargoBuildEnvError::Quote {
                        variable: name,
                        source,
                    }
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { assignments })
    }

    /// Whether D-059 forwards the variable `name` instead of warning about
    /// it as a differing tracked variable of D-046.
    #[must_use]
    pub fn forwards(name: &str) -> bool {
        CARGO_BUILD_SETTING_NAMES.contains(&name) || name.starts_with(CARGO_PROFILE_SETTING_PREFIX)
    }

    /// Clears settings inherited from the remote login environment. The
    /// forwarded values are assignments of the command line after the dev
    /// shell prefix, so they override that environment as well.
    fn push_unsets(text: &mut String) {
        text.push_str(
            "unset CI CARGO_INCREMENTAL\n\
             while IFS= read -r cargo_offload_env; do\n\
             case $cargo_offload_env in\n\
             CARGO_PROFILE_*=*) unset \"${cargo_offload_env%%=*}\" ;;\n\
             esac\n\
             done <<CARGO_OFFLOAD_ENV\n\
             $(env)\n\
             CARGO_OFFLOAD_ENV\n",
        );
    }
}

/// A local Cargo build setting that cannot go into the remote script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CargoBuildEnvError {
    /// The value failed shell quoting or UTF-8 validation.
    Quote {
        variable: String,
        source: QuoteError,
    },
    /// The value contains a control character.
    Control { variable: String },
}

impl Display for CargoBuildEnvError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let variable = match self {
            Self::Quote { variable, .. } | Self::Control { variable } => variable,
        };
        write!(
            f,
            "the environment variable `{variable}` cannot go to remote Cargo: "
        )?;
        match self {
            Self::Quote { source, .. } => source.fmt(f),
            Self::Control { .. } => f.write_str("the value contains a control character"),
        }
    }
}

impl Error for CargoBuildEnvError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Quote { source, .. } => Some(source),
            Self::Control { .. } => None,
        }
    }
}

/// One command of the script: a program and its arguments, each a quoted
/// word.
///
/// ```
/// use offload_core::{ScriptCommand, ShellWord};
///
/// let cargo = ScriptCommand::new(ShellWord::quote("cargo")?)
///     .arg(ShellWord::quote("build")?);
/// # Ok::<(), offload_core::QuoteError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptCommand(Vec<ShellWord>);

impl ScriptCommand {
    /// A command that runs `program` without arguments.
    #[must_use]
    pub fn new(program: ShellWord) -> Self {
        Self(vec![program])
    }

    /// Appends one argument.
    #[must_use]
    pub fn arg(mut self, arg: ShellWord) -> Self {
        self.0.push(arg);
        self
    }

    /// Appends arguments in order.
    #[must_use]
    pub fn args(mut self, args: impl IntoIterator<Item = ShellWord>) -> Self {
        self.0.extend(args);
        self
    }

    /// The program and its arguments.
    pub(crate) fn words(&self) -> &[ShellWord] {
        &self.0
    }

    pub(crate) fn push_to(&self, text: &mut String) {
        debug_assert!(!self.0.is_empty(), "new() always sets the program");
        for (index, word) in self.0.iter().enumerate() {
            if index > 0 {
                text.push(' ');
            }
            text.push_str(word.as_str());
        }
    }
}

/// One step of the script: POSIX `sh` text that runs in the script shell
/// itself, so it can end the script with `exit`. Every value in the text is
/// a [`ShellWord`]; the rest is fixed text of this crate.
///
/// A failing command of a step ends the script with its exit code
/// (`set -e`).
///
/// ```
/// use offload_core::{RemoteScript, Repair, ScriptCommand, ScriptStep, ShellWord};
///
/// let gc = ScriptCommand::new(ShellWord::quote("git")?)
///     .arg(ShellWord::quote("gc")?)
///     .arg(ShellWord::quote("--auto")?);
/// let script = RemoteScript::builder(
///     ShellWord::quote("ws")?,
///     ShellWord::quote("ws/src")?,
///     ScriptCommand::new(ShellWord::quote("cargo")?),
/// )
/// .guard(ScriptStep::repair(Repair::StaleEnv))
/// .after_pack(ScriptStep::command(gc))
/// .build();
/// assert!(script.as_str().contains("'cargo-offload stale env'"));
/// # Ok::<(), offload_core::QuoteError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptStep {
    text: String,
    cleanup: Option<ScriptCleanup>,
}

impl ScriptStep {
    /// Runs `command`.
    #[must_use]
    pub fn command(command: ScriptCommand) -> Self {
        let mut text = String::new();
        command.push_to(&mut text);
        text.push('\n');
        Self::trusted(text)
    }

    /// Prints the status line of `repair` and ends the script with exit
    /// code 0. The client reads the status line as the first line, so only
    /// a [guard](ScriptBuilder::guard) can report a repair.
    #[must_use]
    pub fn repair(repair: Repair) -> Self {
        let mut text = String::new();
        push_status_line(&mut text, Status::Repair(repair));
        text.push_str("exit 0\n");
        Self::trusted(text)
    }

    /// Registers `cleanup` for the exit of the script, when the builder
    /// adds this step. See [`ScriptCleanup`].
    #[must_use]
    pub fn with_cleanup(mut self, cleanup: ScriptCleanup) -> Self {
        debug_assert!(self.cleanup.is_none(), "a step has one cleanup");
        self.cleanup = Some(cleanup);
        self
    }

    /// A step from `text` of this crate. The caller makes sure that `text`
    /// holds only fixed text and [`ShellWord`] values, and that it is
    /// complete `sh` commands, each line with its newline.
    pub(crate) fn trusted(text: String) -> Self {
        debug_assert!(
            text.ends_with('\n') && !text.trim().is_empty(),
            "the builder puts each step into a brace group, which needs a command and a \
             closing newline"
        );
        Self {
            text,
            cleanup: None,
        }
    }
}

/// A cleanup at the exit of the script, for example the stop of a
/// background job that a step started. The script has one `EXIT` trap,
/// which the builder owns; it runs the cleanups of all steps in the
/// reverse order of their steps in the script, each once, and then exits
/// with the exit code that the script exit had.
///
/// The trap is set before the first step, so a cleanup also runs when its
/// step did not run or ran only in part. It must therefore check the state
/// that its step leaves, with `${name:-}` for a variable that its step
/// sets (`set -u`). A failing command of a cleanup does not stop the other
/// cleanups.
///
/// ```
/// use offload_core::{
///     QuoteError, RemoteScript, ScriptCleanup, ScriptCommand, ScriptStep, ShellWord,
/// };
///
/// let echo = |text| -> Result<ScriptCommand, QuoteError> {
///     Ok(ScriptCommand::new(ShellWord::quote("echo")?).arg(ShellWord::quote(text)?))
/// };
/// let script = RemoteScript::builder(
///     ShellWord::quote("ws")?,
///     ShellWord::quote("ws/src")?,
///     ScriptCommand::new(ShellWord::quote("cargo")?),
/// )
/// .guard(ScriptStep::command(echo("start")?).with_cleanup(ScriptCleanup::command(echo("stop")?)))
/// .build();
/// assert!(script.as_str().contains("'echo' 'stop'"));
/// # Ok::<(), QuoteError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptCleanup(String);

impl ScriptCleanup {
    /// Runs `command`.
    #[must_use]
    pub fn command(command: ScriptCommand) -> Self {
        let mut text = String::new();
        command.push_to(&mut text);
        text.push('\n');
        Self::trusted(text)
    }

    /// A cleanup from `text` of this crate, under the conditions of
    /// [`ScriptStep::trusted`].
    pub(crate) fn trusted(text: String) -> Self {
        debug_assert!(
            text.ends_with('\n') && !text.trim().is_empty(),
            "the trap puts each cleanup into a brace group"
        );
        Self(text)
    }

    /// The text of the cleanup, for a script of this crate that sets its
    /// own `EXIT` trap.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// The width of Cargo's progress bar in columns (`docs/transport.md`,
/// section "Terminal"). The call has no TTY, so remote Cargo cannot see the
/// local terminal; the client passes the width of the local standard error
/// when it is a terminal, else [`Self::WITHOUT_TERMINAL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgressWidth(NonZeroU16);

impl ProgressWidth {
    /// The width without a local terminal, for the dashboard (D-052). It is
    /// a display width, not a limit: Cargo draws its bar in the same 50
    /// columns at any width of 50 or more, and fills the rest with the
    /// names of the units that build; 100 columns fit a card of the
    /// dashboard on a common terminal.
    pub const WITHOUT_TERMINAL: Self = Self(NonZeroU16::new(100).expect("100 is not zero"));

    /// A progress bar `columns` wide.
    #[inline]
    pub const fn new(columns: NonZeroU16) -> Self {
        Self(columns)
    }

    /// The setting `CARGO_TERM_PROGRESS_WIDTH=<columns>` as one word.
    fn setting(self) -> ShellWord {
        ShellWord::quote(&format!("CARGO_TERM_PROGRESS_WIDTH={}", self.0))
            .expect("a number holds no NUL byte")
    }
}

fn push_line(text: &mut String, parts: &[&str]) {
    for part in parts {
        text.push_str(part);
    }
    text.push('\n');
}

fn push_status_line(text: &mut String, status: Status) {
    let line = ShellWord::quote(&status.to_string()).expect("status lines hold no NUL byte");
    push_line(text, &["printf '%s\\n' ", line.as_str()]);
}

/// Runs each step in order as a brace group with `redirects`. A brace group
/// runs in the script shell, so an `exit` of a step ends the script.
fn push_steps(text: &mut String, steps: &[ScriptStep], redirects: &str) {
    for step in steps {
        text.push_str("{\n");
        text.push_str(&step.text);
        push_line(text, &["}", redirects]);
    }
}

/// The settings of the command, after the dev shell, so a dev shell
/// cannot change them. mbx keeps its compile cache and its scheduler.
///
/// - `MBX_SHARE_OUT_DIR=0`: rustc reads `OUT_DIR` in the target, which
///   syncs, not in the mbx cache of the remote home (D-044). The variable
///   wins over the mbx settings and the `.mbx.toml` of the workspace.
/// - `MBX_TARGET_VIEWS=0`: mbx neither places the target folder in its
///   managed target root nor adopts an existing one, so the target stays a
///   plain folder of the tool workspace that the collection of mbx never
///   removes (D-045). An existing managed link would still lead into the
///   managed target; [`SourceSync`](crate::SourceSync) removes it.
/// - `CARGO_TERM_COLOR=always` and `CARGO_TERM_PROGRESS_WHEN=always`, with
///   the [`ProgressWidth`] after them: Cargo always writes its colors and
///   its progress bar, for the dashboard; the client removes them for a
///   local stream that is no terminal (D-052).
const COMMAND_ENV: [&str; 4] = [
    "'MBX_SHARE_OUT_DIR=0'",
    "'MBX_TARGET_VIEWS=0'",
    "'CARGO_TERM_COLOR=always'",
    "'CARGO_TERM_PROGRESS_WHEN=always'",
];

/// The words of the command: `prefix`, then `env` with [`COMMAND_ENV`],
/// `progress`, the Cargo build settings of D-059, and `assignment`, then
/// `command`.
pub(crate) fn push_command_line(
    text: &mut String,
    prefix: Option<&ScriptCommand>,
    progress: ProgressWidth,
    build_env: &CargoBuildEnv,
    assignment: Option<&ShellWord>,
    command: &ScriptCommand,
) {
    if let Some(prefix) = prefix {
        prefix.push_to(text);
        text.push(' ');
    }
    text.push_str("'env' ");
    for setting in COMMAND_ENV {
        text.push_str(setting);
        text.push(' ');
    }
    text.push_str(progress.setting().as_str());
    text.push(' ');
    for setting in &build_env.assignments {
        text.push_str(setting.as_str());
        text.push(' ');
    }
    if let Some(assignment) = assignment {
        text.push_str(assignment.as_str());
        text.push(' ');
    }
    command.push_to(text);
}

/// The single `EXIT` trap: a function that runs `cleanups` in reverse
/// order, each in a brace group with descriptor 9 closed whose failure is
/// ignored, and a trap that keeps the exit code of the script exit. `exit`
/// inside an `EXIT` trap ends the shell at once (POSIX), so the trap runs
/// once.
///
/// Subshells reset the trap, but not at once: bash catches the terminating
/// signals while an `EXIT` trap is set, and a subshell keeps that handler
/// from its fork until it resets it. A signal in between runs the `EXIT`
/// trap of the script in the subshell, as when the script stops the
/// watchdog with `SIGUSR1` right after its start. The function therefore
/// runs the cleanups only in the script shell itself, the process whose ID
/// is `$$`: `sh -c 'echo "$PPID"'`, started with `exec` from a command
/// substitution, prints the ID of the process that runs the trap. When
/// that `sh` cannot run, the cleanups run.
///
/// The cleanups also run on `SIGHUP`, `SIGINT`, and `SIGTERM`, because
/// dash and busybox sh end on such a signal without the `EXIT` trap, and a
/// call would then leave its `TMPDIR` behind (D-038). The function resets
/// all four traps first, so the cleanups run once; a signal trap then
/// sends its signal again to the process that runs it, so the script, or a
/// subshell in the window above, ends by that signal as without the trap.
/// The `exit` after the `kill` only runs when the signal did not end the
/// shell.
fn push_exit_trap(text: &mut String, cleanups: &[&ScriptCleanup]) {
    if cleanups.is_empty() {
        return;
    }
    text.push_str(
        "exit_cleanup() {\n  \
         trap - EXIT HUP INT TERM\n  \
         if exit_pid=$(exec sh -c 'echo \"$PPID\"') && [ \"$exit_pid\" != \"$$\" ]; then\n    \
         return 0\n  fi\n",
    );
    for cleanup in cleanups.iter().rev() {
        text.push_str("  {\n");
        text.push_str(&cleanup.0);
        text.push_str("  } 9>&- || :\n");
    }
    text.push_str("}\ntrap 'exit_rc=$?; exit_cleanup; exit \"$exit_rc\"' EXIT\n");
    for (signal, code) in [("HUP", "129"), ("INT", "130"), ("TERM", "143")] {
        push_line(
            text,
            &[
                "trap 'exit_cleanup; kill -s ",
                signal,
                " \"${exit_pid:-$$}\"; exit ",
                code,
                "' ",
                signal,
            ],
        );
    }
}

/// Locks descriptor `fd` exclusively with the first tool the host has
/// (`docs/transport.md`, section "Workspace lock"). All three call
/// `flock(2)` on the open file of `fd`, so they exclude each other. The lock
/// tools themselves keep `fd`; every other child closes it. `lock` names
/// the lock in the error when the host has none of the tools.
pub(crate) fn lock_step(fd: u8, lock: &str) -> String {
    lock_text(fd, lock, LockLaunch::Child, LockKind::Exclusive)
}

/// [`lock_step`] for a subshell of its own: the subshell becomes the lock
/// tool with `exec`, so a signal to the subshell reaches the waiting tool,
/// and no tool waits on after the subshell is gone. The lock stays on the
/// open file of `fd`, which the parent of the subshell shares.
pub(crate) fn lock_exec_step(fd: u8, lock: &str) -> String {
    lock_text(fd, lock, LockLaunch::Replace, LockKind::Exclusive)
}

/// [`lock_step`] with a lock of `kind`.
pub(crate) fn lock_kind_step(fd: u8, lock: &str, kind: LockKind) -> String {
    lock_text(fd, lock, LockLaunch::Child, kind)
}

/// A condition that holds when the lock on descriptor `fd` is on the file
/// that the path `file`, a shell expression, names now. It fails when
/// `cargo offload gc` deleted the folder of the lock file between the open
/// and the lock: the lock is then on a deleted file, which no later call
/// opens. bash reads `/dev/fd/<fd>` from the descriptor itself, other
/// shells through the `/dev/fd` of the system; a host without it cannot
/// check and keeps the lock.
pub(crate) fn lock_holds_file(fd: u8, file: &str) -> String {
    debug_assert!((3..=9).contains(&fd), "a single-digit descriptor");
    format!("[ ! -e /dev/fd/{fd} ] || [ {file} -ef /dev/fd/{fd} ]")
}

/// How a lock step takes its lock (`docs/transport.md`, section "Shared
/// and exclusive locks").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LockKind {
    /// Exclusive; the step waits for it.
    Exclusive,
    /// Shared with the other shared holders and exclusive against an
    /// exclusive holder; the step waits for it. macOS `lockf` has no shared
    /// mode (its `-s` means silent), so only `flock` and perl take it.
    Shared,
    /// Exclusive without a wait: the status of the step is not 0 when
    /// another process holds the lock.
    Try,
}

/// How the lock tool starts.
#[derive(Clone, Copy)]
enum LockLaunch {
    /// The lock tool runs as a child of the shell.
    Child,
    /// The lock tool replaces its subshell with `exec`.
    Replace,
}

impl LockLaunch {
    const fn prefix(self) -> &'static str {
        match self {
            Self::Child => "",
            Self::Replace => "exec ",
        }
    }
}

fn lock_text(fd: u8, lock: &str, launch: LockLaunch, kind: LockKind) -> String {
    debug_assert!(
        (3..=9).contains(&fd),
        "a single-digit descriptor above standard error: `9>&-` and `>&=` take one digit"
    );
    debug_assert!(
        lock.bytes().all(|b| b.is_ascii_lowercase() || b == b' '),
        "lock names are fixed literals of this crate and go into single quotes"
    );

    let launch = launch.prefix();
    let fd = fd.to_string();
    let (flock, lockf, perl) = match kind {
        LockKind::Exclusive => ("flock ", Some("lockf -s "), "LOCK_EX) or die \"$!\""),
        LockKind::Shared => ("flock -s ", None, "LOCK_SH) or die \"$!\""),
        LockKind::Try => (
            "flock -n ",
            Some("lockf -s -t 0 "),
            "LOCK_EX | LOCK_NB) or exit 1",
        ),
    };
    let mut text = String::new();

    push_line(&mut text, &["if command -v flock >/dev/null 2>&1; then"]);
    push_line(&mut text, &["  ", launch, flock, &fd]);
    if let Some(lockf) = lockf {
        push_line(&mut text, &["elif command -v lockf >/dev/null 2>&1; then"]);
        push_line(&mut text, &["  ", launch, lockf, &fd]);
    }

    push_line(&mut text, &["elif command -v perl >/dev/null 2>&1; then"]);
    push_line(
        &mut text,
        &[
            "  ",
            launch,
            "perl -MFcntl=:flock -e 'open(my $h, \">&=\", ",
            &fd,
            ") or die \"$!\"; flock($h, ",
            perl,
            "'",
        ],
    );

    push_line(&mut text, &["else"]);
    push_line(
        &mut text,
        &[
            "  echo 'cargo-offload: the remote host has none of flock, lockf, and perl for the ",
            lock,
            " lock' >&2",
        ],
    );
    push_line(&mut text, &["  exit 1"]);
    push_line(&mut text, &["fi"]);
    text
}

/// Counts heartbeat lines from the saved standard input, and stops the
/// process group of the call at end of file. sshd starts a session without
/// a TTY in its own session, so the group holds only this call. `SIGTERM`
/// and not `SIGINT`: an asynchronous list starts with `SIGINT` ignored.
const WATCHER: &str = r#"(
  while IFS= read -r _; do echo >>"$hb"; done
  kill -TERM 0
) <&3 >/dev/null 2>&1 9>&- &
w=$!
"#;

/// Builds the remote script of one call.
///
/// The script sets its single `EXIT` trap for the cleanups of its steps
/// (see [`ScriptCleanup`]), locks the workspace, runs the guards, reads the
/// pack, runs the after-pack steps, selects the path method when it has
/// [same paths](Self::same_paths), prints the status line `ready`, and runs
/// the command as an asynchronous list. A watcher stops the call at end of
/// standard input, and a watchdog stops it after
/// [`WATCHDOG_QUIET_TICKS`](crate::limits::WATCHDOG_QUIET_TICKS) ticks
/// without a heartbeat line (D-027). After the command and its target
/// report, the [after-command steps](Self::after_command) run. The script
/// exits with the exit code of the command.
///
/// ```
/// use offload_core::{RemoteScript, ScriptCommand, ShellWord};
///
/// let script = RemoteScript::builder(
///     ShellWord::quote(".cache/cargo-offload/ws/0123")?,
///     ShellWord::quote(".cache/cargo-offload/ws/0123/src")?,
///     ScriptCommand::new(ShellWord::quote("cargo")?).arg(ShellWord::quote("test")?),
/// )
/// .build();
/// assert!(script.as_str().starts_with("set -eu\n"));
/// assert!(script.stdin_prefix().starts_with(format!("{}\n", script.as_str().len()).as_bytes()));
/// # Ok::<(), offload_core::QuoteError>(())
/// ```
#[derive(Clone, Debug)]
#[must_use = "a builder does nothing until build()"]
pub struct ScriptBuilder {
    workspace: ShellWord,
    work_dir: ShellWord,
    command: ScriptCommand,
    pack_reader: Option<ScriptCommand>,
    guards: Vec<ScriptStep>,
    after_pack: Vec<ScriptStep>,
    command_prefix: Option<ScriptCommand>,
    same_paths: Option<SamePaths>,
    progress: ProgressWidth,
    cargo_build_env: CargoBuildEnv,
    watchdog_tick: ScriptCommand,
    target_report: Option<TargetReportStep>,
    source_apply: Option<SourceApply>,
    after_command: Vec<ScriptStep>,
}

/// The step that applies the source pack, and the folder of the repository
/// lock that the script holds shared around the source sync.
#[derive(Clone, Debug)]
struct SourceApply {
    repository: ShellWord,
    step: ScriptStep,
}

impl ScriptBuilder {
    /// Adds a step that runs after the workspace lock and before the pack
    /// read, after the guards added before it. A guard can end the script
    /// with a [repair](ScriptStep::repair) status. Its standard output is
    /// the standard output of the call, so a guard writes to it only
    /// through a repair step.
    pub fn guard(mut self, step: ScriptStep) -> Self {
        self.guards.push(step);
        self
    }

    /// Reads the pack from standard input before the status line. The
    /// reader must stop at the end of the pack, because standard input
    /// stays open after it; `git index-pack --stdin` does. Its standard
    /// output goes to `/dev/null`, so the status line stays the first line.
    pub fn pack_reader(mut self, reader: ScriptCommand) -> Self {
        self.pack_reader = Some(reader);
        self
    }

    /// Adds a step that runs after the pack read and before the status line
    /// `ready`, after the steps added before it. Its standard output goes to
    /// `/dev/null`, so the status line stays the first line; its standard
    /// error passes through.
    pub fn after_pack(mut self, step: ScriptStep) -> Self {
        self.after_pack.push(step);
        self
    }

    /// Puts the words of `prefix` before the command, for example an
    /// environment wrapper. The watcher and the watchdog stop the prefix
    /// and the command together. A later call replaces the prefix.
    pub fn command_prefix(mut self, prefix: ScriptCommand) -> Self {
        self.command_prefix = Some(prefix);
        self
    }

    /// Lets the command see the local paths of `paths`: the script selects
    /// the path method after the after-pack steps, reports it in the
    /// status line `ready`, and starts the command in it.
    pub fn same_paths(mut self, paths: SamePaths) -> Self {
        self.same_paths = Some(paths);
        self
    }

    /// Sets the width of Cargo's progress bar. The default is
    /// [`ProgressWidth::WITHOUT_TERMINAL`].
    pub const fn progress_width(mut self, progress: ProgressWidth) -> Self {
        self.progress = progress;
        self
    }

    /// Gives every Cargo call of the script the local build settings of
    /// D-059. The script clears the inherited settings before the command
    /// prefix, then applies these values after it.
    pub fn cargo_build_env(mut self, env: CargoBuildEnv) -> Self {
        self.cargo_build_env = env;
        self
    }

    /// Replaces the wait of one watchdog tick. The default is
    /// `sleep 15` (D-027). Tests drive the ticks themselves.
    pub fn watchdog_tick(mut self, tick: ScriptCommand) -> Self {
        self.watchdog_tick = tick;
        self
    }

    /// Appends the target report of `step` to standard output after the
    /// command exits, whatever its exit code (`docs/transport.md`, section
    /// "Target report"). The client strips it from the output of the
    /// command.
    pub fn target_report(mut self, step: TargetReportStep) -> Self {
        self.target_report = Some(step);
        self
    }

    /// Runs `apply` as the first after-pack step, under the repository lock
    /// `<repository>/lock` (`docs/transport.md`, section "Shared and
    /// exclusive locks"). The script creates the folder `repository`, takes
    /// the lock shared on descriptor 6 right after the workspace lock, and
    /// releases it after `apply`. The pruning of `cargo offload gc` takes
    /// it exclusive, so it never runs between the check of the assumed
    /// snapshots in a guard, the pack read, and the ref update in `apply`.
    ///
    /// The guards close descriptor 6, so a background job that a guard
    /// starts, such as a dev shell build, does not hold the lock. The pack
    /// reader and `apply` keep it: a `git gc --auto` that detaches from
    /// `apply` holds the lock shared until it ends, so the pruning of
    /// `cargo offload gc` never runs beside it.
    pub fn source_apply(mut self, repository: ShellWord, apply: ScriptStep) -> Self {
        self.source_apply = Some(SourceApply {
            repository,
            step: apply,
        });
        self
    }

    /// Adds a step that runs after the command and its target report,
    /// after the steps added before it. It runs with `set -e` off, so a
    /// failure does not change the exit code of the script. Its standard
    /// output goes to `/dev/null`, so it never mixes with the output of the
    /// command and the report; its standard error passes through.
    pub fn after_command(mut self, step: ScriptStep) -> Self {
        self.after_command.push(step);
        self
    }

    /// Generates the script text.
    pub fn build(self) -> RemoteScript {
        let mut text = String::from("set -eu\n");
        // The path method selection runs after the after-pack steps, so its
        // cleanup comes after theirs and runs before them.
        let paths_cleanup = self.same_paths.as_ref().and_then(SamePaths::cleanup);
        let cleanups: Vec<&ScriptCleanup> = self
            .guards
            .iter()
            .chain(self.source_apply.as_ref().map(|source| &source.step))
            .chain(&self.after_pack)
            .filter_map(|step| step.cleanup.as_ref())
            .chain(paths_cleanup.as_ref())
            .chain(
                self.after_command
                    .iter()
                    .filter_map(|step| step.cleanup.as_ref()),
            )
            .collect();
        push_exit_trap(&mut text, &cleanups);

        // Lock the workspace; every later child closes descriptor 9. The
        // steps run in brace groups with descriptor 9 closed, so their
        // children close it too. The workspace becomes absolute first, so
        // the heartbeat file stays the same file after the `cd` to the
        // work folder, whatever form the caller passes. An empty `CDPATH`
        // keeps `cd` from searching other folders and from printing.
        push_line(&mut text, &["ws=", self.workspace.as_str()]);
        text.push_str("mkdir -p -- \"$ws\"\n");
        text.push_str("ws=$(CDPATH= cd -- \"$ws\" && pwd -P)\n");
        // `cargo offload gc` can delete the workspace with its lock file
        // between the open and the lock; the loop then locks the file of a
        // new folder. It ends: gc deletes only a workspace whose last use
        // is older than 30 days (D-014), and the folder that the loop
        // creates is new, so it needs no retry count.
        text.push_str("while :; do\nmkdir -p -- \"$ws\"\n");
        push_line(
            &mut text,
            &["exec 9>>\"$ws/", RemoteScript::LOCK_FILE, "\""],
        );
        text.push_str(&lock_step(9, "workspace"));
        push_line(
            &mut text,
            &[
                "if ",
                &lock_holds_file(9, &format!("\"$ws/{}\"", RemoteScript::LOCK_FILE)),
                "; then",
            ],
        );
        text.push_str(
            "  layout=$(cat -- \"$ws/layout-version\" 2>/dev/null) || :\n\
             if [ \"$layout\" = 1 ]; then break; fi\n\
             if [ -n \"$layout\" ] || [ -e \"$ws/last-use\" ]; then\n\
             rm -rf -- \"$ws\"\n\
             mkdir -p -- \"$ws\"\n\
             printf '%s\\n' 1 >\"$ws/layout-version\"\n",
        );
        push_line(
            &mut text,
            &[
                "    printf '%s\\n' 'cargo-offload stale tree'\n    exit 0\n  fi\n  \
                 printf '%s\\n' 1 >\"$ws/layout-version\"\n  break\nfi\ndone",
            ],
        );
        let guard_redirects = match &self.source_apply {
            Some(source) => {
                let repository = source.repository.as_str();
                push_line(&mut text, &["mkdir -p -- ", repository]);
                push_line(
                    &mut text,
                    &["exec 6>>", repository, "/", RemoteScript::LOCK_FILE],
                );
                text.push_str(&lock_kind_step(6, "repository", LockKind::Shared));
                " 6>&- 9>&-"
            }
            None => " 9>&-",
        };
        push_steps(&mut text, &self.guards, guard_redirects);

        // Read the pack; nothing else may write to standard output before
        // the status line.
        if let Some(reader) = &self.pack_reader {
            reader.push_to(&mut text);
            text.push_str(" >/dev/null 9>&-\n");
        }
        if let Some(source) = &self.source_apply {
            push_steps(&mut text, slice::from_ref(&source.step), " >/dev/null 9>&-");
            text.push_str("exec 6>&-\n");
        }
        push_steps(&mut text, &self.after_pack, " >/dev/null 9>&-");
        if let Some(paths) = &self.same_paths {
            paths.push_selection(&mut text);
        }
        push_line(&mut text, &["cd -- ", self.work_dir.as_str()]);
        CargoBuildEnv::push_unsets(&mut text);

        // Reset the heartbeat count, then report `ready`. The client starts
        // the heartbeat only after this line.
        push_line(
            &mut text,
            &["hb=\"$ws/", RemoteScript::HEARTBEAT_FILE, "\""],
        );
        text.push_str(": >\"$hb\"\n");
        match &self.same_paths {
            Some(paths) => paths.push_status(&mut text),
            None => push_status_line(&mut text, Status::Ready(None)),
        }

        // Run the command with its watcher and watchdog, and exit with its
        // exit code. The script waits for the watchdog, which waits for its
        // tick, so no process outlives the call.
        let command = match &self.target_report {
            Some(report) => {
                report.push_call_start(&mut text);
                report.command(&self.command)
            }
            None => self.command.clone(),
        };
        text.push_str("exec 3<&0\n");
        let redirects = " </dev/null 9>&-";
        match &self.same_paths {
            Some(paths) => {
                paths.push_launch(
                    &mut text,
                    self.command_prefix.as_ref(),
                    self.progress,
                    &self.cargo_build_env,
                    &command,
                    redirects,
                );
            }
            None => {
                push_command_line(
                    &mut text,
                    self.command_prefix.as_ref(),
                    self.progress,
                    &self.cargo_build_env,
                    None,
                    &command,
                );
                text.push_str(redirects);
                text.push_str(" &\n");
            }
        }
        text.push_str("c=$!\n");
        text.push_str(WATCHER);
        self.push_watchdog(&mut text);
        text.push_str(
            "exec 3<&-\nset +e\nwait \"$c\"\nrc=$?\n\
             kill \"$w\" 2>/dev/null\nkill -s USR1 \"$d\" 2>/dev/null\nwait \"$d\"\n",
        );
        if let Some(report) = &self.target_report {
            let namespace_worktree = self
                .same_paths
                .as_ref()
                .and_then(SamePaths::namespace_worktree);
            report.push_report(&mut text, namespace_worktree);
        }
        push_steps(&mut text, &self.after_command, " >/dev/null 9>&-");
        text.push_str("exit \"$rc\"\n");
        RemoteScript {
            text,
            reads_pack: self.pack_reader.is_some(),
            report_marker: self.target_report.map(|report| report.marker().clone()),
        }
    }

    /// Compares the heartbeat count after each tick, and stops the process
    /// group after the agreed number of ticks without a change (D-027).
    ///
    /// The tick runs in the background, so that a signal to the watchdog
    /// interrupts `wait` at once. On `SIGUSR1` from the script, the trap
    /// stops the running tick and waits for it, so no tick outlives the
    /// call. `$!` is the newest tick even when the signal arrives right
    /// after its start; before the first tick it is the watcher, which the
    /// script stops anyway.
    ///
    /// The trap is on `SIGUSR1` and not on `SIGTERM`: a child forked while
    /// a trap is set keeps the trap handler until it resets it, and drops a
    /// signal that arrives in between. With no `SIGTERM` trap, the tick
    /// takes `SIGTERM` with the default action at every moment, also from
    /// `kill -TERM 0`.
    ///
    /// The loop inherits `set -e`, but no command in it can end it: a failed
    /// tick, and a heartbeat file that is missing or does not give a count,
    /// count as a quiet tick. The count is compared with `[`, not in
    /// `$((...))`, because an arithmetic error ends `sh` at once.
    fn push_watchdog(&self, text: &mut String) {
        text.push_str(
            "(\n  trap 'kill -s TERM \"$!\" 2>/dev/null || :; wait \"$!\" || :; exit 0' USR1\n  \
             seen=0\n  quiet=0\n  while :; do\n    ",
        );
        self.watchdog_tick.push_to(text);
        text.push_str(" &\n    wait \"$!\" || :\n");
        text.push_str(
            "    if n=$(wc -l <\"$hb\") && [ \"$n\" -ne \"$seen\" ]; then seen=$n; quiet=0; \
             else quiet=$((quiet + 1)); fi\n",
        );
        push_line(
            text,
            &[
                "    if [ \"$quiet\" -ge ",
                &WATCHDOG_QUIET_TICKS.to_string(),
                " ]; then kill -TERM 0; fi",
            ],
        );
        text.push_str("  done\n) </dev/null >/dev/null 2>&1 9>&- &\nd=$!\n");
    }
}

/// The text of one remote script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteScript {
    text: String,
    reads_pack: bool,
    report_marker: Option<ReportMarker>,
}

impl RemoteScript {
    /// Name of the lock file in the workspace folder.
    pub const LOCK_FILE: &str = "lock";

    /// Name of the heartbeat count file in the workspace folder. The
    /// watcher adds one line for each heartbeat.
    pub const HEARTBEAT_FILE: &str = "heartbeats";

    /// Starts a script that runs `command` in `work_dir`.
    ///
    /// `workspace` is the folder of the lock and the heartbeat count; the
    /// script creates it. A relative path is relative to the home folder of
    /// the remote user, where SSH starts the login shell.
    pub fn builder(
        workspace: ShellWord,
        work_dir: ShellWord,
        command: ScriptCommand,
    ) -> ScriptBuilder {
        ScriptBuilder {
            workspace,
            work_dir,
            command,
            pack_reader: None,
            guards: Vec::new(),
            after_pack: Vec::new(),
            command_prefix: None,
            same_paths: None,
            progress: ProgressWidth::WITHOUT_TERMINAL,
            cargo_build_env: CargoBuildEnv::default(),
            watchdog_tick: ScriptCommand::new(ShellWord::quote("sleep").expect("no NUL byte"))
                .arg(ShellWord::quote(&WATCHDOG_TICK.as_secs().to_string()).expect("no NUL byte")),
            target_report: None,
            source_apply: None,
            after_command: Vec::new(),
        }
    }

    /// A script of `text` of this crate that runs no command of the
    /// caller and reads no pack, such as the script of `cargo offload gc`.
    /// The caller makes sure that `text` holds only fixed text and
    /// [`ShellWord`] values.
    pub(crate) const fn trusted(text: String) -> Self {
        Self {
            text,
            reads_pack: false,
            report_marker: None,
        }
    }

    /// The script text.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether the script reads a pack before its status line. The client
    /// sends a pack exactly then.
    #[inline]
    #[must_use]
    pub const fn reads_pack(&self) -> bool {
        self.reads_pack
    }

    /// The marker of the target report, when the script prints one.
    #[inline]
    #[must_use]
    pub const fn report_marker(&self) -> Option<&ReportMarker> {
        self.report_marker.as_ref()
    }

    /// The start of standard input for [`BOOTSTRAP_COMMAND`]: the script
    /// length in bytes as decimal digits, a newline, and the script. The
    /// pack follows when the script reads one; after it the client writes
    /// only heartbeat lines, and only after the status line `ready`.
    #[must_use]
    pub fn stdin_prefix(&self) -> Vec<u8> {
        debug_assert!(
            is_fish_safe(BOOTSTRAP_COMMAND),
            "docs/transport.md: the bootstrap holds no backslash and no single quote \
             inside its single quotes, so fish reads it as POSIX sh does"
        );
        let len = self.text.len().to_string();
        let mut prefix = Vec::with_capacity(len.len() + 1 + self.text.len());
        prefix.extend_from_slice(len.as_bytes());
        prefix.push(b'\n');
        prefix.extend_from_slice(self.text.as_bytes());
        prefix
    }
}

#[cfg(test)]
#[path = "remote_script_tests.rs"]
mod tests;
