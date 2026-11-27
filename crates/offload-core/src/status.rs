//! The status line: the first line of standard output of each remote call.
//!
//! See `docs/transport.md`, section "Status line". The remote script states
//! whether the assumptions of the client held. The client parses the first
//! line only; the rest of standard output belongs to Cargo.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
};

/// The answer of the remote script.
///
/// ```
/// use offload_core::{Repair, Status};
///
/// assert_eq!(Status::parse(b"cargo-offload ready\n"), Ok(Status::Ready));
/// assert_eq!(
///     Status::parse(b"cargo-offload stale tree\n"),
///     Ok(Status::Repair(Repair::StaleTree)),
/// );
/// assert!(Status::parse(b"Welcome to the host\n").is_err());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// All assumptions held. The rest of the output is Cargo's.
    Ready,
    /// An assumption failed. The client repairs it and repeats the call.
    Repair(Repair),
}

/// An assumption of the client that the remote host did not meet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repair {
    /// The confirmed snapshot is missing on the remote host.
    StaleTree,
    /// The dev shell derivation is missing on the remote host.
    StaleEnv,
    /// Plain mode and no `rustup` on the remote host.
    MissingRustup,
}

impl Status {
    const ALL: [Self; 4] = [
        Self::Ready,
        Self::Repair(Repair::StaleTree),
        Self::Repair(Repair::StaleEnv),
        Self::Repair(Repair::MissingRustup),
    ];

    /// Bytes of the longest status line, with its newline. A reader of the
    /// first line never needs more bytes than this.
    pub const MAX_LINE_LEN: usize = {
        let mut max = 0;
        let mut index = 0;
        while index < Self::ALL.len() {
            let len = Self::ALL[index].line().len() + 1;
            if len > max {
                max = len;
            }
            index += 1;
        }
        max
    };

    /// The line text, without the newline.
    #[must_use]
    pub const fn line(self) -> &'static str {
        match self {
            Self::Ready => "cargo-offload ready",
            Self::Repair(Repair::StaleTree) => "cargo-offload stale tree",
            Self::Repair(Repair::StaleEnv) => "cargo-offload stale env",
            Self::Repair(Repair::MissingRustup) => "cargo-offload missing rustup",
        }
    }

    /// Parses the first line of standard output, with its newline.
    ///
    /// # Errors
    ///
    /// [`StatusError::Missing`] when standard output closed before its
    /// first byte, and [`StatusError::Unknown`] for any other text, a line
    /// without its newline included.
    pub fn parse(first_line: &[u8]) -> Result<Self, StatusError> {
        if first_line.is_empty() {
            return Err(StatusError::Missing);
        }
        let text = first_line.strip_suffix(b"\n");
        Self::ALL
            .into_iter()
            .find(|status| text == Some(status.line().as_bytes()))
            .ok_or_else(|| StatusError::Unknown(first_line.to_vec()))
    }
}

/// A first line that is not a status line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusError {
    /// Standard output closed before the first byte.
    Missing,
    /// The first line is not one of the status lines. It holds the bytes
    /// that were read, at most [`Status::MAX_LINE_LEN`].
    Unknown(Vec<u8>),
}

impl Display for StatusError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("the remote script printed no status line"),
            Self::Unknown(line) => write!(
                f,
                "unexpected first line from the remote script: {:?}",
                String::from_utf8_lossy(line)
            ),
        }
    }
}

impl Error for StatusError {}

#[cfg(test)]
#[path = "status_tests.rs"]
mod tests;
