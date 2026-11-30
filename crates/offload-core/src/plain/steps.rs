//! The remote steps of plain mode: the rustup guard, the installation of
//! rustup into the folder of the tool, and the toolchain of the project.
//!
//! See `docs/environment.md`, section "Plain mode". Every value goes into
//! the step text as a [`ShellWord`]; the rest is fixed text of this module.

use crate::{
    QuoteError, Repair, ScriptStep, ShellWord,
    limits::{RUSTUP_CONNECT_TIMEOUT, RUSTUP_STALL_TIMEOUT},
    transport::lock_step,
};

/// The phase line of the rustup installation on standard error. The
/// client reads it as the phase `rustup` of the dashboard (D-042).
pub const RUSTUP_PHASE_LINE: &str =
    "cargo-offload: installing rustup on the remote host (first use of plain mode there)";

/// The phase line of a toolchain installation on standard error. The
/// client reads it as the phase `toolchain` of the dashboard (D-042).
pub const TOOLCHAIN_PHASE_LINE: &str =
    "cargo-offload: installing the Rust toolchain of the project on the remote host";

/// The folder of the rustup of the tool, below the remote root. It holds
/// `home/` (`RUSTUP_HOME`: the toolchains and the settings), `cargo/bin/`
/// (rustup and its proxies; the `CARGO_HOME` of the installer only), and
/// the lock of the installation.
const RUSTUP_DIR: &str = "rustup";

/// Where the toolchain of a call comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolchainSource {
    /// `rust-toolchain.toml` or `rust-toolchain` in the work folder or a
    /// folder above it in the worktree: rustup reads the file.
    ProjectFile,
    /// No toolchain file: the toolchain `stable`.
    Stable,
}

/// What a call does when the remote host has no rustup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RustupInstall {
    /// Answer `missing rustup`, so the client asks the user (D-012).
    Ask,
    /// Install rustup into the folder of the tool: the user said yes.
    Approved,
}

/// Whether the local user can answer the `[y/N]` prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terminal {
    /// Standard input and standard error are a terminal.
    Interactive,
    /// No terminal, as for an agent or a script.
    Absent,
}

/// The decision of the `[y/N]` prompt for the rustup installation (D-012).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RustupDecision {
    /// The user answered yes.
    Install,
    /// The user answered no, nothing, or something else: no is the
    /// default.
    Declined,
    /// There is nobody to ask. The user runs the command once in a
    /// terminal.
    NoTerminal,
}

impl RustupDecision {
    /// Asks with `ask` when `terminal` is interactive. `ask` shows the
    /// question and returns the answer line; only `y` and `yes`, in any
    /// case and with white space around them, mean yes. An empty answer,
    /// for example at the end of input, means no.
    ///
    /// ```
    /// use offload_core::{RustupDecision, Terminal};
    ///
    /// let decide = |answer: &str| {
    ///     RustupDecision::decide(Terminal::Interactive, || Ok::<_, ()>(answer.to_owned()))
    /// };
    /// assert_eq!(decide("Y\n"), Ok(RustupDecision::Install));
    /// assert_eq!(decide("\n"), Ok(RustupDecision::Declined));
    /// assert_eq!(
    ///     RustupDecision::decide(Terminal::Absent, || -> Result<String, ()> { unreachable!() }),
    ///     Ok(RustupDecision::NoTerminal),
    /// );
    /// ```
    ///
    /// # Errors
    ///
    /// The error of `ask`.
    pub fn decide<E>(
        terminal: Terminal,
        ask: impl FnOnce() -> Result<String, E>,
    ) -> Result<Self, E> {
        match terminal {
            Terminal::Absent => Ok(Self::NoTerminal),
            Terminal::Interactive => {
                let answer = ask()?;
                Ok(match answer.trim().to_ascii_lowercase().as_str() {
                    "y" | "yes" => Self::Install,
                    _ => Self::Declined,
                })
            }
        }
    }
}

/// The plain mode steps of one call.
///
/// `root` is the remote state folder relative to the home folder,
/// `.cache/cargo-offload` in production; the rustup of the tool lives in
/// `<root>/rustup` (`docs/architecture.md`, section "Remote layout").
/// `work_dir` is the folder where Cargo starts, as a home path.
///
/// The steps find rustup, resolve the toolchain outside the namespace of
/// the path method, and put its `bin` folder first on `PATH`, so the
/// command runs the `cargo` of the toolchain itself, not a rustup proxy. A
/// proxy in `~/.cargo/bin` can be hidden in the namespace, because the
/// local `CARGO_HOME` path covers it there (D-026).
///
/// ```
/// use offload_core::{
///     PlainSteps, RemoteScript, RustupInstall, ScriptCommand, ShellWord, ToolchainSource,
/// };
///
/// let work_dir = ShellWord::home_path(".cache/cargo-offload/ws/0123/src")?;
/// let plain = PlainSteps::new(
///     ".cache/cargo-offload",
///     work_dir.clone(),
///     ToolchainSource::Stable,
///     RustupInstall::Ask,
/// )?;
/// let script = RemoteScript::builder(
///     ShellWord::home_path(".cache/cargo-offload/ws/0123")?,
///     work_dir,
///     ScriptCommand::new(ShellWord::quote("cargo")?).arg(ShellWord::quote("build")?),
/// )
/// .guard(plain.guard())
/// .after_pack(plain.rustup())
/// .after_pack(plain.toolchain())
/// .build();
/// assert!(script.as_str().contains("'cargo-offload missing rustup'"));
/// # Ok::<(), offload_core::QuoteError>(())
/// ```
#[derive(Clone, Debug)]
pub struct PlainSteps {
    /// `<root>/rustup`.
    rustup_dir: ShellWord,
    work_dir: ShellWord,
    toolchain: ToolchainSource,
    install: RustupInstall,
}

impl PlainSteps {
    /// The steps under `root` for a Cargo call in `work_dir`.
    ///
    /// # Errors
    ///
    /// The [`QuoteError`] of [`ShellWord::home_path`] when `root` is empty,
    /// absolute, or holds a NUL byte.
    pub fn new(
        root: &str,
        work_dir: ShellWord,
        toolchain: ToolchainSource,
        install: RustupInstall,
    ) -> Result<Self, QuoteError> {
        Ok(Self {
            rustup_dir: ShellWord::home_path(&format!("{root}/{RUSTUP_DIR}"))?,
            work_dir,
            toolchain,
            install,
        })
    }

    /// Guard: uses `rustup` from the `PATH` of the remote host, else the
    /// rustup of the tool. When neither exists, it answers `missing
    /// rustup`, unless the user approved the installation; the
    /// [rustup step](Self::rustup) then installs it after the pack read.
    #[must_use]
    pub fn guard(&self) -> ScriptStep {
        let missing = match self.install {
            RustupInstall::Ask => {
                let line = ShellWord::quote(Repair::MissingRustup.line())
                    .expect("status lines hold no NUL byte");
                format!(
                    "  if [ ! -x \"$plain_rustup/cargo/bin/rustup\" ]; then\n    \
                     printf '%s\\n' {line}\n    exit 0\n  fi\n"
                )
            }
            RustupInstall::Approved => String::new(),
        };
        ScriptStep::trusted(format!(
            "plain_rustup={dir}
plain_own=
if ! command -v rustup >/dev/null 2>&1; then
  plain_own=1
{missing}fi
",
            dir = self.rustup_dir,
        ))
    }

    /// After-pack step: when the call uses the rustup of the tool, installs
    /// it if the user approved that and it is still missing, then puts it
    /// first on `PATH` with its `RUSTUP_HOME`.
    ///
    /// The installation prints [`RUSTUP_PHASE_LINE`] on standard error,
    /// downloads `rustup-init` for the system of the host with `curl`, else
    /// `wget`, and runs it without a change of the shell profiles and
    /// without a toolchain; the [toolchain step](Self::toolchain) installs
    /// the toolchain. It holds the lock `rustup/lock` on descriptor 8 with
    /// the lock tools of the workspace lock, and checks for rustup again
    /// under the lock, so two calls install once.
    ///
    /// The download has the limits of D-049 and no other: curl gives up the
    /// connection after `--connect-timeout`, and stops when the speed stays
    /// below `--speed-limit` 1 byte per second for `--speed-time`, so after
    /// that time without progress (<https://curl.se/docs/manpage.html>).
    /// wget gives up the connection after `--connect-timeout`, stops after
    /// `--read-timeout` without data, and `--tries=1` turns off its retries
    /// (<https://www.gnu.org/software/wget/manual/wget.html#Download-Options>).
    #[must_use]
    pub fn rustup(&self) -> ScriptStep {
        let install = match self.install {
            RustupInstall::Ask => String::new(),
            RustupInstall::Approved => format!(
                "  if [ ! -x \"$plain_rustup/cargo/bin/rustup\" ]; then
    mkdir -p -- \"$plain_rustup\"
    {{
{lock}      if [ ! -x \"$plain_rustup/cargo/bin/rustup\" ]; then
{download}      fi
    }} 8>>\"$plain_rustup/lock\"
  fi
",
                lock = indented(&lock_step(8, "rustup"), "      "),
                download = indented(&download_text(), "        "),
            ),
        };
        ScriptStep::trusted(format!(
            "if [ -n \"$plain_own\" ]; then
{install}  RUSTUP_HOME=$plain_rustup/home
  PATH=$plain_rustup/cargo/bin:$PATH
  export RUSTUP_HOME PATH
fi
"
        ))
    }

    /// After-pack step, after the work folder exists: selects the toolchain
    /// in the work folder, installs it with rustup when it is missing, and
    /// puts its `bin` folder first on `PATH`.
    ///
    /// The probe sets `RUSTUP_AUTO_INSTALL=0`, so rustup 1.28 and later
    /// report a missing toolchain instead of installing it; the step then
    /// prints [`TOOLCHAIN_PHASE_LINE`] and runs `rustup toolchain install`,
    /// which installs the toolchain of the toolchain file when it names
    /// none. Older rustup installs the toolchain in the probe, without the
    /// phase line. `--no-self-update` keeps the rustup of the host as it
    /// is. Without a toolchain file, `RUSTUP_TOOLCHAIN=stable` selects
    /// stable; with one, the step removes `RUSTUP_TOOLCHAIN` of the host,
    /// so the file decides.
    #[must_use]
    pub fn toolchain(&self) -> ScriptStep {
        let (select, install) = match self.toolchain {
            ToolchainSource::ProjectFile => ("unset RUSTUP_TOOLCHAIN\n", ""),
            ToolchainSource::Stable => (
                "RUSTUP_TOOLCHAIN=stable\nexport RUSTUP_TOOLCHAIN\n",
                " stable",
            ),
        };
        ScriptStep::trusted(format!(
            "plain_dir={dir}
{select}if ! plain_cargo=$(cd -- \"$plain_dir\" && RUSTUP_AUTO_INSTALL=0 rustup which cargo 2>/dev/null); then
  echo {phase} >&2
  (cd -- \"$plain_dir\" && rustup toolchain install --no-self-update{install}) </dev/null
  plain_cargo=$(cd -- \"$plain_dir\" && rustup which cargo)
fi
PATH=${{plain_cargo%/*}}:$PATH
export PATH
",
            dir = self.work_dir,
            phase = phase_word(TOOLCHAIN_PHASE_LINE),
        ))
    }
}

/// The download and the installation of rustup, at the start of a line.
fn download_text() -> String {
    let connect = RUSTUP_CONNECT_TIMEOUT.as_secs();
    let stall = RUSTUP_STALL_TIMEOUT.as_secs();
    format!(
        "echo {phase} >&2
case $(uname -s) in
  Linux) plain_os=unknown-linux-gnu ;;
  Darwin) plain_os=apple-darwin ;;
  *) echo \"cargo-offload: rustup-init has no build for the system $(uname -s) of the remote host\" >&2; exit 1 ;;
esac
case $(uname -m) in
  x86_64 | amd64) plain_cpu=x86_64 ;;
  aarch64 | arm64) plain_cpu=aarch64 ;;
  *) echo \"cargo-offload: rustup-init has no build for the processor $(uname -m) of the remote host\" >&2; exit 1 ;;
esac
plain_url=https://static.rust-lang.org/rustup/dist/$plain_cpu-$plain_os/rustup-init
plain_init=$plain_rustup/rustup-init
rm -f -- \"$plain_init\"
if command -v curl >/dev/null 2>&1; then
  curl --proto =https --tlsv1.2 --fail --silent --show-error --location --connect-timeout {connect} --speed-limit 1 --speed-time {stall} --output \"$plain_init\" -- \"$plain_url\" </dev/null 8>&-
elif command -v wget >/dev/null 2>&1; then
  wget --quiet --connect-timeout={connect} --read-timeout={stall} --tries=1 --output-document=\"$plain_init\" -- \"$plain_url\" </dev/null 8>&-
else
  echo 'cargo-offload: the installation of rustup needs curl or wget on the remote host' >&2
  exit 1
fi
chmod +x -- \"$plain_init\"
RUSTUP_HOME=$plain_rustup/home CARGO_HOME=$plain_rustup/cargo \"$plain_init\" -y --no-modify-path --default-toolchain none </dev/null 8>&-
rm -f -- \"$plain_init\"
",
        phase = phase_word(RUSTUP_PHASE_LINE),
    )
}

/// `line` as a single-quoted word for `echo`.
fn phase_word(line: &str) -> ShellWord {
    debug_assert!(
        !line.contains(['\'', '\\', '\n']),
        "phase lines are fixed text that `echo` prints as it is"
    );
    ShellWord::quote(line).expect("phase lines hold no NUL byte")
}

/// `text` with `indent` before each line.
fn indented(text: &str, indent: &str) -> String {
    text.lines()
        .map(|line| format!("{indent}{line}\n"))
        .collect()
}

#[cfg(test)]
#[path = "steps_tests.rs"]
mod tests;
