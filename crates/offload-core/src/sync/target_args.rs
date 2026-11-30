//! The arguments of a Cargo command that decide its target folder (D-040).

use crate::{QuoteError, ShellWord};

/// The arguments of a Cargo command before its first `--` that move the
/// target folder or the workspace (D-040).
///
/// - `--manifest-path`, `--config`, and `-Z`, in both the two-word form and
///   the joined form (`--config=k=v`, `-Zflag`), go to `cargo metadata`, in
///   their order. Each `--config` counts, as Cargo merges them all.
/// - `--target-dir` names the folder itself, as `cargo metadata` has no
///   such option. A relative folder is relative to the folder of the call;
///   with more than one, the last counts.
///
/// ```
/// use offload_core::TargetArgs;
///
/// let args = TargetArgs::parse(
///     "crates/app",
///     ["build", "--config", "build.jobs=2", "--target-dir=out", "--", "-Zx"],
/// )?;
/// assert_eq!(args.metadata_args().len(), 2);
/// assert_eq!(args.target_dir(), Some("crates/app/out"));
/// # Ok::<(), offload_core::QuoteError>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetArgs {
    metadata: Vec<ShellWord>,
    target_dir: Option<String>,
}

impl TargetArgs {
    /// The options that take a value and go to `cargo metadata`.
    const METADATA_OPTIONS: [&str; 3] = ["--manifest-path", "--config", "-Z"];
    const TARGET_DIR: &str = "--target-dir";

    /// Reads the arguments `args` of a command that runs in `current`, the
    /// folder of the call relative to the worktree (empty at its top).
    /// An option without its value is left out; Cargo reports it.
    ///
    /// # Errors
    ///
    /// [`QuoteError::Nul`] when a forwarded argument holds a NUL byte.
    pub fn parse<'a>(
        current: &str,
        args: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, QuoteError> {
        debug_assert!(
            !current.starts_with('/'),
            "the folder of the call is relative to the worktree"
        );
        let mut parsed = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                break;
            }
            if let Some(dir) = Self::value_of(Self::TARGET_DIR, arg, &mut args) {
                parsed.target_dir = Some(Self::below(current, dir)?);
            } else if Self::METADATA_OPTIONS.contains(&arg) {
                if let Some(value) = args.next() {
                    parsed.metadata.push(ShellWord::quote(arg)?);
                    parsed.metadata.push(ShellWord::quote(value)?);
                }
            } else if Self::METADATA_OPTIONS
                .iter()
                .any(|option| Self::is_joined(option, arg))
            {
                parsed.metadata.push(ShellWord::quote(arg)?);
            }
        }
        Ok(parsed)
    }

    /// The value of `option` when `arg` is the option: the next argument,
    /// or the part after `=`.
    fn value_of<'a>(
        option: &str,
        arg: &'a str,
        rest: &mut impl Iterator<Item = &'a str>,
    ) -> Option<&'a str> {
        if arg == option {
            return rest.next();
        }
        arg.strip_prefix(option)?.strip_prefix('=')
    }

    /// Whether `arg` is `option` with its value joined: `--opt=value`, or
    /// `-Zvalue` for the short option.
    fn is_joined(option: &str, arg: &str) -> bool {
        arg.strip_prefix(option).is_some_and(|rest| {
            if option.starts_with("--") {
                rest.starts_with('=')
            } else {
                !rest.is_empty()
            }
        })
    }

    /// `dir` as Cargo resolves it from `current`: absolute as it is, else
    /// relative to the worktree.
    fn below(current: &str, dir: &str) -> Result<String, QuoteError> {
        let path = if dir.starts_with('/') || current.is_empty() {
            dir.to_owned()
        } else {
            format!("{current}/{dir}")
        };
        // Checked here, so the report step can quote it without a failure.
        ShellWord::quote(&path)?;
        Ok(path)
    }

    /// The quoted arguments for `cargo metadata`.
    #[inline]
    #[must_use]
    pub fn metadata_args(&self) -> &[ShellWord] {
        &self.metadata
    }

    /// The folder of `--target-dir`: absolute, or relative to the worktree.
    /// It may hold `.` and `..`.
    #[inline]
    #[must_use]
    pub fn target_dir(&self) -> Option<&str> {
        self.target_dir.as_deref()
    }
}

#[cfg(test)]
#[path = "target_args_tests.rs"]
mod tests;
