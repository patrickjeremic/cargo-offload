//! Plain mode on the client: where the toolchain of a call comes from, and
//! the `[y/N]` prompt before the remote host gets rustup (D-012).
//!
//! See `docs/environment.md`, section "Plain mode". The remote steps come
//! from [`offload_core::PlainSteps`].

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    fs,
    io::{self, BufRead, ErrorKind, IsTerminal, Stderr, StdinLock, Write},
    path::{Path, PathBuf},
};

use offload_core::{RustupDecision, Terminal, ToolchainSource};

use crate::cli::Host;

/// The toolchain files that rustup reads, in each folder from the current
/// one up.
const TOOLCHAIN_FILES: [&str; 2] = ["rust-toolchain.toml", "rust-toolchain"];

/// Where the toolchain of a call in `current_dir` comes from: a toolchain
/// file in `current_dir` or in a folder above it, up to `worktree`, as
/// rustup looks for it; else stable. The remote work tree has the same
/// files, and rustup there looks the same way from the same folder.
///
/// A toolchain file above the worktree selects the local toolchain, but
/// does not reach the remote host, so the remote host uses stable.
pub fn toolchain_source(
    worktree: &Path,
    current_dir: &Path,
) -> Result<ToolchainSource, PlainError> {
    debug_assert!(
        current_dir.starts_with(worktree),
        "the Cargo command checks that the current folder is in the worktree"
    );
    for dir in current_dir.ancestors() {
        for name in TOOLCHAIN_FILES {
            let path = dir.join(name);
            match fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => return Ok(ToolchainSource::ProjectFile),
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(source) => return Err(PlainError::ToolchainFile { path, source }),
            }
        }
        if dir == worktree {
            break;
        }
    }
    Ok(ToolchainSource::Stable)
}

/// The local side of the `[y/N]` prompt: the question goes to `output`,
/// the answer comes from `input`.
pub struct RustupPrompt<R, W> {
    terminal: Terminal,
    input: R,
    output: W,
}

impl RustupPrompt<StdinLock<'static>, Stderr> {
    /// Standard input and standard error of this process. They are an
    /// interactive terminal when both are terminals.
    pub fn stdio() -> Self {
        let (input, output) = (io::stdin(), io::stderr());
        let terminal = if input.is_terminal() && output.is_terminal() {
            Terminal::Interactive
        } else {
            Terminal::Absent
        };
        Self::new(terminal, input.lock(), output)
    }
}

impl<R: BufRead, W: Write> RustupPrompt<R, W> {
    pub const fn new(terminal: Terminal, input: R, output: W) -> Self {
        Self {
            terminal,
            input,
            output,
        }
    }

    /// Asks whether rustup may go into `~/.cache/cargo-offload/rustup` on
    /// `host`. No is the default (D-012).
    ///
    /// # Errors
    ///
    /// [`PlainError::Declined`] for any answer but yes,
    /// [`PlainError::NoTerminal`] without a terminal, and
    /// [`PlainError::Prompt`] when the question or the answer fails.
    pub fn ask(&mut self, host: &Host) -> Result<(), PlainError> {
        let host = host.as_str();
        let decision = RustupDecision::decide(self.terminal, || {
            write!(
                self.output,
                "cargo-offload: {host} has no rustup. Install rustup into \
                 ~/.cache/cargo-offload/rustup on {host}? [y/N] "
            )?;
            self.output.flush()?;
            let mut answer = String::new();
            self.input.read_line(&mut answer)?;
            Ok(answer)
        })
        .map_err(PlainError::Prompt)?;
        match decision {
            RustupDecision::Install => Ok(()),
            RustupDecision::Declined => Err(PlainError::Declined(host.to_owned())),
            RustupDecision::NoTerminal => Err(PlainError::NoTerminal(host.to_owned())),
        }
    }
}

/// A plain mode step of the client that failed.
#[derive(Debug)]
pub enum PlainError {
    /// The user did not answer yes. It holds the host.
    Declined(String),
    /// No terminal to ask on. It holds the host.
    NoTerminal(String),
    /// The question or the answer of the prompt failed.
    Prompt(io::Error),
    /// A toolchain file cannot be checked.
    ToolchainFile { path: PathBuf, source: io::Error },
}

impl Display for PlainError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Declined(host) => write!(
                f,
                "{host} has no rustup, and the installation was declined; install rustup on \
                 {host}, or run the command again and answer y"
            ),
            Self::NoTerminal(host) => write!(
                f,
                "{host} has no rustup, and cargo offload installs it there only after a yes \
                 on a terminal; run the command once in a terminal and answer y, or install \
                 rustup on {host}"
            ),
            Self::Prompt(_) => f.write_str("cannot ask whether to install rustup"),
            Self::ToolchainFile { path, .. } => {
                write!(f, "cannot check the toolchain file {}", path.display())
            }
        }
    }
}

impl Error for PlainError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Prompt(source) | Self::ToolchainFile { source, .. } => Some(source),
            Self::Declined(_) | Self::NoTerminal(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "prompt_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "script_tests.rs"]
mod script_tests;
