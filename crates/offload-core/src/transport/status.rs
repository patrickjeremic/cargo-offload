//! The status line: the first line of standard output of each remote call.
//!
//! See `docs/transport.md`, section "Status line". The remote script states
//! whether the assumptions of the client held. The client parses the first
//! line only; the rest of standard output belongs to Cargo.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
};

use crate::paths::PathMethod;

/// The answer of the remote script.
///
/// `ready` carries the path method of the call when the script mirrors the
/// local paths (`docs/target-sync.md`, section "Same paths").
///
/// ```
/// use offload_core::{NamespaceRefusal, PathMethod, Repair, Status};
///
/// assert_eq!(Status::parse(b"cargo-offload ready\n"), Ok(Status::Ready(None)));
/// assert_eq!(
///     Status::parse(b"cargo-offload ready namespace\n"),
///     Ok(Status::Ready(Some(PathMethod::Namespace))),
/// );
/// assert_eq!(
///     Status::parse(b"cargo-offload ready none mount\n"),
///     Ok(Status::Ready(Some(PathMethod::Unmirrored(NamespaceRefusal::Mount)))),
/// );
/// assert_eq!(
///     Status::parse(b"cargo-offload stale tree\n"),
///     Ok(Status::Repair(Repair::StaleTree)),
/// );
/// assert!(Status::parse(b"Welcome to the host\n").is_err());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// All assumptions held. The rest of the output is Cargo's. `None`
    /// when the script does not mirror the local paths.
    Ready(Option<PathMethod>),
    /// An assumption failed. The client repairs it and repeats the call.
    Repair(Repair),
}

/// An assumption of the client that the remote host did not meet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Repair {
    /// The confirmed snapshot is missing, or the workspace of another
    /// layout version was replaced (D-055).
    StaleTree,
    /// The dev shell derivation is missing on the remote host.
    StaleEnv,
    /// The remote work tree has not had the local file times of all its
    /// files yet, and the call carries only the changed ones (D-043).
    StaleTimes,
    /// Plain mode and no `rustup` on the remote host.
    MissingRustup,
}

impl Repair {
    const ALL: [Self; 4] = [
        Self::StaleTree,
        Self::StaleEnv,
        Self::StaleTimes,
        Self::MissingRustup,
    ];

    /// The status line of the repair, without the newline.
    #[must_use]
    pub const fn line(self) -> &'static str {
        match self {
            Self::StaleTree => "cargo-offload stale tree",
            Self::StaleEnv => "cargo-offload stale env",
            Self::StaleTimes => "cargo-offload stale times",
            Self::MissingRustup => "cargo-offload missing rustup",
        }
    }
}

impl Status {
    /// The status line `ready` without a path method, and the start of
    /// every `ready` line.
    pub const READY: &str = "cargo-offload ready";

    /// Bytes of the longest status line, with its newline. A reader of the
    /// first line never needs more bytes than this.
    pub const MAX_LINE_LEN: usize = {
        // `ready`, a space, the longest path method.
        let mut max = Self::READY.len() + 1 + PathMethod::MAX_LEN;
        let mut index = 0;
        while index < Repair::ALL.len() {
            let len = Repair::ALL[index].line().len();
            if len > max {
                max = len;
            }
            index += 1;
        }
        max + 1
    };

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
        let unknown = || StatusError::Unknown(first_line.to_vec());
        let text = first_line.strip_suffix(b"\n").ok_or_else(unknown)?;
        if let Some(rest) = text.strip_prefix(Self::READY.as_bytes()) {
            if rest.is_empty() {
                return Ok(Self::Ready(None));
            }
            return rest
                .strip_prefix(b" ")
                .and_then(PathMethod::parse)
                .map(|method| Self::Ready(Some(method)))
                .ok_or_else(unknown);
        }
        Repair::ALL
            .into_iter()
            .find(|repair| text == repair.line().as_bytes())
            .map(Self::Repair)
            .ok_or_else(unknown)
    }
}

impl Display for Status {
    /// The line text, without the newline.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready(None) => f.write_str(Self::READY),
            Self::Ready(Some(method)) => write!(f, "{} {method}", Self::READY),
            Self::Repair(repair) => f.write_str(repair.line()),
        }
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
