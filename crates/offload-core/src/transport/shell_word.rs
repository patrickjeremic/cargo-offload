//! Quoting of one argument for the remote POSIX `sh` script.
//!
//! See `docs/transport.md`, section "Remote script": every argument goes
//! into the script text in single quotes. Inside single quotes `sh` takes
//! every byte literally, except the single quote itself. An embedded single
//! quote therefore becomes `'\''`: close the quote, an escaped quote, open
//! the quote again.

use std::{
    error::Error,
    ffi::OsStr,
    fmt::{self, Display, Formatter},
};

/// One argument, quoted for POSIX `sh`.
///
/// The text is a single shell word that `sh` reads back as exactly the
/// original string: empty strings, spaces, newlines, `$`, backslashes,
/// single quotes, and non-ASCII text included. A word from
/// [`ShellWord::home_path`] reads back as that path under `$HOME`. No
/// argument goes into the remote script text except through this type.
///
/// ```
/// use offload_core::ShellWord;
///
/// let word = ShellWord::quote("it's $HOME")?;
/// assert_eq!(word.as_str(), r#"'it'\''s $HOME'"#);
/// assert_eq!(ShellWord::quote("")?.as_str(), "''");
/// # Ok::<(), offload_core::QuoteError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShellWord(String);

impl ShellWord {
    /// Quotes `value` as one `sh` word.
    ///
    /// # Errors
    ///
    /// [`QuoteError::Nul`] when `value` holds a NUL byte. A process
    /// argument is a C string, so `sh` cannot pass a NUL byte on.
    pub fn quote(value: &str) -> Result<Self, QuoteError> {
        if value.contains('\0') {
            return Err(QuoteError::Nul);
        }
        let quote_count = value.matches('\'').count();
        // Two outer quotes, plus three extra bytes for each `'` -> `'\''`.
        let mut text = String::with_capacity(value.len() + 2 + 3 * quote_count);
        text.push('\'');
        for part in value.split_inclusive('\'') {
            match part.strip_suffix('\'') {
                Some(head) => {
                    text.push_str(head);
                    text.push_str(r"'\''");
                }
                None => text.push_str(part),
            }
        }
        text.push('\'');
        Ok(Self(text))
    }

    /// Quotes an operating system string, for example a process argument
    /// or a path.
    ///
    /// The remote script is UTF-8 text, so a value that is not valid UTF-8
    /// is rejected instead of being changed.
    ///
    /// # Errors
    ///
    /// [`QuoteError::NotUtf8`] when `value` is not valid UTF-8, and
    /// [`QuoteError::Nul`] as in [`ShellWord::quote`].
    pub fn quote_os(value: &OsStr) -> Result<Self, QuoteError> {
        let value = value.to_str().ok_or(QuoteError::NotUtf8)?;
        Self::quote(value)
    }

    /// A path relative to the home folder of the remote user, as one word
    /// that `sh` reads back as `$HOME/<rel>`: `"$HOME"/'<rel>'`, with `rel`
    /// quoted as in [`ShellWord::quote`].
    ///
    /// The word names the same file after any `cd` of the script, so this
    /// is the form for every remote path under the home folder.
    ///
    /// ```
    /// use offload_core::ShellWord;
    ///
    /// let word = ShellWord::home_path(".cache/cargo-offload")?;
    /// assert_eq!(word.as_str(), r#""$HOME"/'.cache/cargo-offload'"#);
    /// assert!(ShellWord::home_path("/etc").is_err());
    /// # Ok::<(), offload_core::QuoteError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`QuoteError::EmptyHomePath`] when `rel` is empty,
    /// [`QuoteError::AbsoluteHomePath`] when it starts with `/`, and
    /// [`QuoteError::Nul`] as in [`ShellWord::quote`].
    pub fn home_path(rel: &str) -> Result<Self, QuoteError> {
        if rel.is_empty() {
            return Err(QuoteError::EmptyHomePath);
        }
        if rel.starts_with('/') {
            return Err(QuoteError::AbsoluteHomePath);
        }
        let rel = Self::quote(rel)?;
        Ok(Self(format!("\"$HOME\"/{}", rel.0)))
    }

    /// The quoted text, ready to go into the script.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for ShellWord {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A value that cannot go into the remote script as one `sh` word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuoteError {
    /// The value holds a NUL byte.
    Nul,
    /// The value is not valid UTF-8.
    NotUtf8,
    /// A path under the home folder is empty, so it would name the home
    /// folder itself.
    EmptyHomePath,
    /// A path under the home folder is absolute.
    AbsoluteHomePath,
}

impl Display for QuoteError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nul => f.write_str("argument contains a NUL byte"),
            Self::NotUtf8 => f.write_str("argument is not valid UTF-8"),
            Self::EmptyHomePath => f.write_str("a path under the home folder is empty"),
            Self::AbsoluteHomePath => f.write_str("a path under the home folder must be relative"),
        }
    }
}

impl Error for QuoteError {}

#[cfg(test)]
#[path = "shell_word_tests.rs"]
mod tests;
