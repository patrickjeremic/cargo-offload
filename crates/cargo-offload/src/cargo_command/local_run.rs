//! `cargo offload run [args] [-- program args]`: build on the remote host,
//! then run locally (D-007). After the target sync, local Cargo finds every
//! unit fresh and starts the program without a compile. Before that, the
//! client checks that the program can start on this machine (D-054).

use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use offload_core::{ElfLayout, FileRange, interpreter_path, is_stub_loader, run_program};

/// The arguments of `cargo offload run`.
#[derive(Debug, PartialEq, Eq)]
pub struct LocalRun {
    /// The Cargo arguments, before the first `--`.
    cargo_args: Vec<OsString>,
    /// The arguments of the program, after the first `--`. `None` without
    /// a `--`.
    program_args: Option<Vec<OsString>>,
}

impl LocalRun {
    /// Splits `args` (`run` or its alias `r`, then its arguments) at the
    /// first `--`. `None` for any other subcommand.
    pub fn split(args: &[OsString]) -> Option<Self> {
        let (subcommand, rest) = args.split_first()?;
        if subcommand != "run" && subcommand != "r" {
            return None;
        }
        Some(match rest.iter().position(|arg| arg == "--") {
            Some(dash) => Self {
                cargo_args: rest[..dash].to_vec(),
                program_args: Some(rest[dash + 1..].to_vec()),
            },
            None => Self {
                cargo_args: rest.to_vec(),
                program_args: None,
            },
        })
    }

    /// The remote command: `build` with the Cargo arguments.
    pub fn remote_args(&self) -> Vec<OsString> {
        let mut args = Vec::with_capacity(self.cargo_args.len() + 1);
        args.push(OsString::from("build"));
        args.extend(self.cargo_args.iter().cloned());
        args
    }

    /// The local command: `cargo run` with the Cargo arguments, then `--`
    /// and the program arguments when the call had a `--`. `cargo` comes
    /// from `PATH`, so a dev shell with mbx runs it through mbx, as the
    /// local target expects.
    pub fn command(&self) -> Command {
        let mut command = Command::new("cargo");
        command.arg("run").args(&self.cargo_args);
        if let Some(program_args) = &self.program_args {
            command.arg("--").args(program_args);
        }
        command
    }

    /// `cargo build --message-format=json` with the Cargo arguments: the
    /// build that `cargo run` does first. After the sync it finds every
    /// unit fresh, and its messages name the program that `cargo run`
    /// starts.
    pub fn program_query(&self) -> Command {
        let mut command = Command::new("cargo");
        command
            .arg("build")
            .arg("--message-format=json")
            .args(&self.cargo_args);
        command
    }
}

/// Checks that the program which the JSON messages of `query` name can
/// start on this machine: that its ELF interpreter is a working loader
/// here (D-054). A program of a host without Nix, for example, needs
/// `/lib64/ld-linux-x86-64.so.2`, which a NixOS client lacks or provides
/// only as the stub of [`is_stub_loader`].
///
/// The check passes when it cannot decide: `query` fails or names no
/// single program (see [`run_program`]), the program cannot be read, or it
/// is no ELF file. `cargo run` then reports its own error. A statically
/// linked program, which has no interpreter, passes. `query` runs without
/// output, so a local compile, which happens only when the sync left a
/// unit stale, shows its messages once, in `cargo run`.
pub fn check_interpreter(mut query: Command) -> Result<(), MissingInterpreter> {
    let output = query.stdin(Stdio::null()).stderr(Stdio::null()).output();
    let Some(program) = output
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| run_program(&output.stdout))
    else {
        return Ok(());
    };
    let program = PathBuf::from(program);
    match interpreter_of(&program) {
        Ok(Some(interpreter)) if !provides_loader(&interpreter) => Err(MissingInterpreter {
            program,
            interpreter,
        }),
        Ok(_) | Err(_) => Ok(()),
    }
}

/// Whether this machine provides `interpreter` as a working loader: the
/// path resolves through its links, and not to the stub loader of NixOS. A
/// loader of `programs.nix-ld` passes.
pub fn provides_loader(interpreter: &Path) -> bool {
    fs::canonicalize(interpreter).is_ok_and(|resolved| !is_stub_loader(&resolved))
}

/// The ELF interpreter of `program`, or `None` for a file that is no ELF
/// file or has no interpreter. Reads the ELF header, the program headers,
/// and the interpreter path, not the whole file.
fn interpreter_of(program: &Path) -> io::Result<Option<PathBuf>> {
    let mut file = File::open(program)?;
    let header = read_range(
        &mut file,
        FileRange {
            offset: 0,
            len: ElfLayout::HEADER_LEN,
        },
    )?;
    let Some(layout) = ElfLayout::parse(&header) else {
        return Ok(None);
    };
    let headers = read_range(&mut file, layout.program_headers())?;
    let Some(segment) = layout.interpreter(&headers) else {
        return Ok(None);
    };
    let path = read_range(&mut file, segment)?;
    Ok(Some(PathBuf::from(OsStr::from_bytes(interpreter_path(
        &path,
    )))))
}

/// At most `range.len` bytes from `range.offset`; fewer at the end of the
/// file.
fn read_range(file: &mut File, range: FileRange) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(range.offset))?;
    let mut bytes = Vec::with_capacity(range.len);
    file.by_ref()
        .take(u64::try_from(range.len).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// A program of `cargo offload run` whose ELF interpreter this machine
/// does not have (D-054).
#[derive(Debug, PartialEq, Eq)]
pub struct MissingInterpreter {
    pub program: PathBuf,
    pub interpreter: PathBuf,
}

impl Display for MissingInterpreter {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the program {} needs the loader {}, which this machine does not provide (it is \
             missing, or only the stub of NixOS), so `cargo run` cannot start it; on NixOS, \
             enable programs.nix-ld, or give the project a flake so the remote host builds \
             in Nix mode",
            self.program.display(),
            self.interpreter.display()
        )
    }
}

impl Error for MissingInterpreter {}

#[cfg(test)]
#[path = "local_run_tests.rs"]
mod tests;
