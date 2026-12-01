//! The program that `cargo offload run` starts on this machine after the
//! sync (D-054): its path from the JSON messages of Cargo, and the ELF
//! interpreter that it needs.
//!
//! A program that the remote host linked against a dynamic loader that
//! this machine does not have cannot start here, for example a program of
//! a plain-mode host on a NixOS client. The client checks the interpreter
//! before the local `cargo run`, so it can name the cause. The caller reads
//! the file; this module only interprets its bytes and paths.

use std::path::{Component, Path};

use serde_json::Value;

/// The path of the program that `cargo run` starts, from the JSON messages
/// of `cargo build --message-format=json` with the same arguments: the one
/// executable of a `bin` or `example` target.
///
/// `None` when the messages name no such executable, or several: `cargo
/// run` then picks by `default-run` or refuses, and the caller does not
/// guess. Lines that are no JSON message are skipped.
///
/// ```
/// use offload_core::run_program;
///
/// let messages = br#"{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"app"},"executable":"/w/target/debug/app","fresh":true}
/// {"reason":"build-finished","success":true}
/// "#;
/// assert_eq!(run_program(messages).as_deref(), Some("/w/target/debug/app"));
/// ```
#[must_use]
pub fn run_program(messages: &[u8]) -> Option<String> {
    let mut found: Option<String> = None;
    for line in messages.split(|&byte| byte == b'\n') {
        let Ok(message) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let runnable = message["reason"] == "compiler-artifact"
            && message["target"]["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin" || kind == "example"));
        let Some(executable) = message["executable"].as_str().filter(|_| runnable) else {
            continue;
        };
        match &found {
            None => found = Some(executable.to_owned()),
            Some(path) if path == executable => {}
            Some(_) => return None,
        }
    }
    found
}

/// The program header type of the interpreter segment (`PT_INTERP`).
const PT_INTERP: u32 = 3;

/// `e_phnum` when the real count of program headers lives in the first
/// section header (`PN_XNUM`). Programs never need it; the reader gives up.
const PN_XNUM: u16 = 0xffff;

/// The longest interpreter path, with its NUL, that Linux starts: `execve`
/// refuses a `PT_INTERP` segment longer than `PATH_MAX` (4096) or shorter
/// than 2 bytes (`load_elf_binary` in `fs/binfmt_elf.c`). A longer segment
/// is no program that could start anywhere, so the reader gives up.
pub(crate) const INTERP_MAX: usize = 4096;

/// The word size of an ELF file (`EI_CLASS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Elf32,
    Elf64,
}

impl Class {
    /// Bytes of one program header.
    const fn header_size(self) -> usize {
        match self {
            Self::Elf32 => 32,
            Self::Elf64 => 56,
        }
    }
}

/// The byte order of an ELF file (`EI_DATA`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn read(self, bytes: &[u8], at: usize, len: usize) -> Option<u64> {
        let field = bytes.get(at..at.checked_add(len)?)?;
        let mut value = 0_u64;
        let mut push = |byte: &u8| value = (value << 8) | u64::from(*byte);
        match self {
            Self::Big => field.iter().for_each(&mut push),
            Self::Little => field.iter().rev().for_each(&mut push),
        }
        Some(value)
    }
}

/// A part of a file: `len` bytes from `offset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileRange {
    pub offset: u64,
    pub len: usize,
}

/// Where the program headers of an ELF file lie, from its ELF header.
///
/// ```
/// use offload_core::ElfLayout;
///
/// assert!(ElfLayout::parse(b"#!/bin/sh\necho hi\n").is_none());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ElfLayout {
    class: Class,
    endian: Endian,
    program_headers: FileRange,
}

impl ElfLayout {
    /// Bytes of the start of a file that [`parse`](Self::parse) needs: the
    /// ELF header of a 64-bit file. The header of a 32-bit file has 52.
    pub const HEADER_LEN: usize = 64;

    /// Reads the ELF header at the start of a file. `None` for a file that
    /// is no ELF file of a known class and byte order, or whose program
    /// headers this reader does not handle.
    #[must_use]
    pub fn parse(header: &[u8]) -> Option<Self> {
        if header.get(..4)? != b"\x7fELF" {
            return None;
        }
        let class = match header.get(4)? {
            1 => Class::Elf32,
            2 => Class::Elf64,
            _ => return None,
        };
        let endian = match header.get(5)? {
            1 => Endian::Little,
            2 => Endian::Big,
            _ => return None,
        };
        // e_phoff, e_phentsize, e_phnum.
        let (offset, entry_size, count) = match class {
            Class::Elf32 => (
                endian.read(header, 0x1c, 4)?,
                endian.read(header, 0x2a, 2)?,
                endian.read(header, 0x2c, 2)?,
            ),
            Class::Elf64 => (
                endian.read(header, 0x20, 8)?,
                endian.read(header, 0x36, 2)?,
                endian.read(header, 0x38, 2)?,
            ),
        };
        let count = u16::try_from(count).expect("a field of 2 bytes fits in u16");
        if count == PN_XNUM || usize::try_from(entry_size).ok()? != class.header_size() {
            return None;
        }
        Some(Self {
            class,
            endian,
            program_headers: FileRange {
                offset,
                len: usize::from(count) * class.header_size(),
            },
        })
    }

    /// Where the program headers lie in the file.
    #[inline]
    #[must_use]
    pub const fn program_headers(&self) -> FileRange {
        self.program_headers
    }

    /// Where the interpreter path lies in the file, from the program
    /// headers that [`program_headers`](Self::program_headers) names.
    /// `None` for a statically linked program, which has no `PT_INTERP`
    /// segment, and for a segment that Linux would refuse.
    #[must_use]
    pub fn interpreter(&self, program_headers: &[u8]) -> Option<FileRange> {
        let size = self.class.header_size();
        let entry = program_headers
            .chunks_exact(size)
            .find(|entry| self.endian.read(entry, 0, 4) == Some(u64::from(PT_INTERP)))?;
        // p_offset and p_filesz.
        let (offset, len) = match self.class {
            Class::Elf32 => (
                self.endian.read(entry, 4, 4)?,
                self.endian.read(entry, 16, 4)?,
            ),
            Class::Elf64 => (
                self.endian.read(entry, 8, 8)?,
                self.endian.read(entry, 32, 8)?,
            ),
        };
        let len = usize::try_from(len).ok()?;
        (2..=INTERP_MAX)
            .contains(&len)
            .then_some(FileRange { offset, len })
    }
}

/// The interpreter path in the bytes of the `PT_INTERP` segment: the bytes
/// before the first NUL.
#[must_use]
pub fn interpreter_path(segment: &[u8]) -> &[u8] {
    segment
        .iter()
        .position(|&byte| byte == 0)
        .map_or(segment, |end| &segment[..end])
}

/// Bytes of the hash part of a store path name (nix-base32, 160 bits).
const STORE_HASH_LEN: usize = 32;

/// Whether `resolved`, an interpreter path with its links resolved, is the
/// stub loader of NixOS. NixOS puts a stub at the usual loader paths
/// (`environment.stub-ld`, on by default), for example
/// `/lib64/ld-linux-x86-64.so.2` →
/// `/nix/store/<hash>-stub-ld-x86_64-unknown-linux-musl`. The stub only
/// prints `Could not start dynamically linked executable` and fails, so
/// the interpreter exists but starts no program. `programs.nix-ld`
/// replaces it with a working loader.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::is_stub_loader;
///
/// assert!(is_stub_loader(Path::new(
///     "/nix/store/x3s75zb4sv65p0m8cs5mhgy4ai6ci474-stub-ld-x86_64-unknown-linux-musl"
/// )));
/// assert!(!is_stub_loader(Path::new("/usr/lib/ld-linux-x86-64.so.2")));
/// ```
#[must_use]
pub fn is_stub_loader(resolved: &Path) -> bool {
    resolved.components().any(|component| {
        let Component::Normal(name) = component else {
            return false;
        };
        let Some((hash, name)) = name.to_str().and_then(|name| name.split_once('-')) else {
            return false;
        };
        hash.len() == STORE_HASH_LEN
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase())
            && (name == "stub-ld" || name.starts_with("stub-ld-"))
    })
}

#[cfg(test)]
#[path = "program_tests.rs"]
mod tests;
