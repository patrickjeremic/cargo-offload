//! The path method that the remote script selected, as the status line
//! `ready` reports it.

use std::fmt::{self, Display, Formatter};

/// How the remote Cargo of one call sees the local paths
/// (`docs/target-sync.md`, section "Same paths").
///
/// ```
/// use offload_core::{NamespaceRefusal, PathMethod};
///
/// let method = PathMethod::Direct(NamespaceRefusal::UserNamespace);
/// assert_eq!(method.to_string(), "direct userns");
/// assert_eq!(PathMethod::parse(b"direct userns"), Some(method));
/// assert_eq!(PathMethod::parse(b"namespace"), Some(PathMethod::Namespace));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathMethod {
    /// A private mount namespace shows the crate folder at the local
    /// `CARGO_HOME` path and the work tree at the local worktree path.
    Namespace,
    /// No namespace; `CARGO_HOME` is the local path on the host itself, and
    /// the work tree keeps its remote path.
    Direct(NamespaceRefusal),
    /// No local path; local Cargo rebuilds what depends on them.
    Unmirrored(NamespaceRefusal),
}

impl PathMethod {
    /// The word of [`PathMethod::Namespace`] in the status line.
    pub(crate) const NAMESPACE: &str = "namespace";
    /// The word of [`PathMethod::Direct`] in the status line.
    pub(crate) const DIRECT: &str = "direct";
    /// The word of [`PathMethod::Unmirrored`] in the status line.
    pub(crate) const UNMIRRORED: &str = "none";

    /// Bytes of the longest text of a method.
    pub(crate) const MAX_LEN: usize = {
        let method = if Self::DIRECT.len() > Self::UNMIRRORED.len() {
            Self::DIRECT.len()
        } else {
            Self::UNMIRRORED.len()
        };
        let with_reason = method + 1 + NamespaceRefusal::MAX_WORD_LEN;
        if with_reason > Self::NAMESPACE.len() {
            with_reason
        } else {
            Self::NAMESPACE.len()
        }
    };

    /// Parses the text of a method, as [`Display`] writes it.
    #[must_use]
    pub fn parse(text: &[u8]) -> Option<Self> {
        if text == Self::NAMESPACE.as_bytes() {
            return Some(Self::Namespace);
        }
        let (method, reason) = text.split_at(text.iter().position(|&byte| byte == b' ')?);
        let refusal = NamespaceRefusal::parse(&reason[1..])?;
        if method == Self::DIRECT.as_bytes() {
            Some(Self::Direct(refusal))
        } else if method == Self::UNMIRRORED.as_bytes() {
            Some(Self::Unmirrored(refusal))
        } else {
            None
        }
    }

    /// Why the namespace was not used, or `None` for the namespace.
    #[must_use]
    pub const fn refusal(self) -> Option<NamespaceRefusal> {
        match self {
            Self::Namespace => None,
            Self::Direct(refusal) | Self::Unmirrored(refusal) => Some(refusal),
        }
    }
}

impl Display for PathMethod {
    /// `namespace`, `direct <reason>`, or `none <reason>`, with the
    /// [word](NamespaceRefusal::word) of the reason.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Namespace => f.write_str(Self::NAMESPACE),
            Self::Direct(refusal) => write!(f, "{} {}", Self::DIRECT, refusal.word()),
            Self::Unmirrored(refusal) => write!(f, "{} {}", Self::UNMIRRORED, refusal.word()),
        }
    }
}

/// Why the remote script did not run Cargo in the mount namespace. The
/// script finds it by an attempt of each step, not by a system setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamespaceRefusal {
    /// The host has no `unshare` command.
    NoUnshare,
    /// `unshare` cannot create a user and mount namespace.
    UserNamespace,
    /// A mount step in the namespace failed, as on Ubuntu 24.04, where
    /// `unshare` works and the mounts are denied.
    Mount,
    /// An existing part of a local path is a symbolic link or a file on
    /// the host.
    HostPath,
    /// `unshare --map-user` cannot return to the remote user in the new
    /// root; it needs util-linux 2.38.
    MapUser,
    /// Two of the local paths (the local `CARGO_HOME`, the local worktree,
    /// the folders of the outside paths) lie inside each other.
    NestedPaths,
}

impl NamespaceRefusal {
    pub(crate) const ALL: [Self; 6] = [
        Self::NoUnshare,
        Self::UserNamespace,
        Self::Mount,
        Self::HostPath,
        Self::MapUser,
        Self::NestedPaths,
    ];

    const MAX_WORD_LEN: usize = {
        let mut max = 0;
        let mut index = 0;
        while index < Self::ALL.len() {
            let len = Self::ALL[index].word().len();
            if len > max {
                max = len;
            }
            index += 1;
        }
        max
    };

    /// The word of the reason in the status line.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::NoUnshare => "no-unshare",
            Self::UserNamespace => "userns",
            Self::Mount => "mount",
            Self::HostPath => "host-path",
            Self::MapUser => "map-user",
            Self::NestedPaths => "nested-paths",
        }
    }

    /// The reason for the user, as the end of a sentence.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::NoUnshare => "the host has no `unshare` command",
            Self::UserNamespace => "the host refuses unprivileged user namespaces",
            Self::Mount => {
                "the host refuses mounts in an unprivileged user namespace, as Ubuntu 24.04 \
                 does by default"
            }
            Self::HostPath => "a part of a local path is a symbolic link or a file on the host",
            Self::MapUser => {
                "`unshare --map-user` failed in the namespace; it needs util-linux 2.38 or later"
            }
            Self::NestedPaths => {
                "two of the local CARGO_HOME, the worktree, and the outside path folders lie \
                 inside each other"
            }
        }
    }

    fn parse(word: &[u8]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|refusal| refusal.word().as_bytes() == word)
    }
}
