//! The remote steps of Nix mode: the dev shell guard, its realisation, and
//! the command prefix.
//!
//! See `docs/environment.md`, section "Realisation on the remote host". The
//! host keeps one profile for each dev shell derivation in
//! `<root>/envs/v1/<derivation hash>/profile`, shared by all workspaces
//! (D-019). Every value goes into the step text as a [`ShellWord`]; the rest
//! is fixed text of this module.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
};

use crate::{
    QuoteError, Repair, ScriptCleanup, ScriptCommand, ScriptStep, ShellWord, WorktreeKey,
    transport::{lock_exec_step, lock_holds_file, lock_step},
};

/// Length of the hash part of a store path name, in nix-base32 characters
/// (160 bits, 5 bits each).
const HASH_LEN: usize = 32;

/// The nix-base32 alphabet: digits and lowercase letters without `e`, `o`,
/// `u`, and `t`.
const NIX_BASE32: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

/// Bytes besides ASCII letters and digits that a store path name may hold.
const NAME_PUNCTUATION: &[u8] = b"+-._?=";

/// A store derivation path, for example the dev shell of a flake:
/// `<store dir>/<hash>-<name>.drv`.
///
/// ```
/// use offload_core::StoreDerivation;
///
/// let drv = StoreDerivation::parse("/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell.drv")?;
/// assert_eq!(drv.hash(), "0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc");
/// assert!(StoreDerivation::parse("nix-shell.drv").is_err());
/// # Ok::<(), offload_core::DerivationPathError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreDerivation {
    path: String,
    /// Byte index of the file name, which starts with the hash.
    name_start: usize,
}

impl StoreDerivation {
    /// Checks a store derivation path, as `nix path-info --derivation`
    /// prints it.
    ///
    /// # Errors
    ///
    /// [`DerivationPathError`] when `path` is not absolute, holds white
    /// space or a control character, or its file name is not
    /// `<nix-base32 hash>-<store name>.drv`.
    pub fn parse(path: &str) -> Result<Self, DerivationPathError> {
        let invalid = || DerivationPathError {
            path: path.to_owned(),
        };
        if !path.starts_with('/') || path.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(invalid());
        }
        let name_start = path.rfind('/').map_or(0, |index| index + 1);
        let (hash, rest) = path[name_start..]
            .split_at_checked(HASH_LEN)
            .ok_or_else(invalid)?;
        let name = rest
            .strip_prefix('-')
            .and_then(|rest| rest.strip_suffix(".drv"))
            .ok_or_else(invalid)?;
        let valid = hash.bytes().all(|byte| NIX_BASE32.contains(&byte))
            && !name.is_empty()
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || NAME_PUNCTUATION.contains(&byte));
        if !valid {
            return Err(invalid());
        }
        Ok(Self {
            path: path.to_owned(),
            name_start,
        })
    }

    /// The path.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.path
    }

    /// The hash part of the file name. It names the remote profile folder.
    #[inline]
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.path[self.name_start..self.name_start + HASH_LEN]
    }
}

impl Display for StoreDerivation {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path)
    }
}

/// A text that is not a store derivation path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DerivationPathError {
    path: String,
}

impl Display for DerivationPathError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "not a store derivation path: {:?}", self.path)
    }
}

impl Error for DerivationPathError {}

/// The Nix mode steps of one call: one dev shell derivation for one
/// workspace.
///
/// `root` is the remote state folder relative to the home folder,
/// `.cache/cargo-offload` in production. The workspace is
/// `<root>/ws/<worktree key>` (`docs/architecture.md`, section "Remote
/// layout"). Every path is a [`ShellWord::home_path`], so it stays valid
/// after the script changes to the work folder.
///
/// ```
/// use std::path::Path;
///
/// use offload_core::{
///     ClientId, NixSteps, RemoteScript, ScriptCommand, ShellWord, StoreDerivation, WorktreeKey,
/// };
///
/// let worktree = WorktreeKey::new(ClientId::from_bytes([7; 16]), Path::new("/home/me/project"))?;
/// let drv = StoreDerivation::parse("/nix/store/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc-nix-shell.drv")?;
/// let nix = NixSteps::new(".cache/cargo-offload", &worktree, &drv)?;
/// let workspace = format!(".cache/cargo-offload/ws/{}", worktree.as_str());
/// let script = RemoteScript::builder(
///     ShellWord::home_path(&workspace)?,
///     ShellWord::home_path(&format!("{workspace}/src"))?,
///     ScriptCommand::new(ShellWord::quote("cargo")?).arg(ShellWord::quote("build")?),
/// )
/// .guard(nix.guard())
/// .after_pack(nix.realise())
/// .command_prefix(nix.command_prefix())
/// .build();
/// assert!(script.as_str().contains(
///     r#"'nix' 'develop' "$HOME"/'.cache/cargo-offload/envs/v1/0c8k3gdsx5h4ac0pnbgk1f8w0rsckkxc/profile' '-c' 'env' 'MBX_SHARE_OUT_DIR=0' 'MBX_TARGET_VIEWS=0' 'CARGO_TERM_COLOR=always' 'CARGO_TERM_PROGRESS_WHEN=always' 'CARGO_TERM_PROGRESS_WIDTH=100' 'cargo' 'build'"#
/// ));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct NixSteps {
    /// `<root>/envs/v1/<derivation hash>`: the profile, its lock, and its
    /// last-use time.
    env_dir: ShellWord,
    /// `<root>/envs/v1/<derivation hash>/profile`.
    profile: ShellWord,
    drv: ShellWord,
    /// `<root>/ws/<worktree key>/env`.
    env_link: ShellWord,
    /// Target of the environment link, relative to the workspace folder.
    link_target: ShellWord,
}

impl NixSteps {
    /// The steps for `drv` in the workspace of `worktree` under `root`.
    ///
    /// # Errors
    ///
    /// The [`QuoteError`] of [`ShellWord::home_path`] when `root` is empty,
    /// absolute, or holds a NUL byte.
    pub fn new(
        root: &str,
        worktree: &WorktreeKey,
        drv: &StoreDerivation,
    ) -> Result<Self, QuoteError> {
        let hash = drv.hash();
        let env_dir = format!("{root}/envs/v1/{hash}");
        Ok(Self {
            env_dir: ShellWord::home_path(&env_dir)?,
            profile: ShellWord::home_path(&format!("{env_dir}/profile"))?,
            drv: ShellWord::quote(drv.as_str())?,
            env_link: ShellWord::home_path(&format!("{root}/ws/{}/env", worktree.as_str()))?,
            link_target: ShellWord::quote(&format!("../../envs/v1/{hash}/profile"))?,
        })
    }

    /// Guard: nothing when the profile of the derivation exists. Otherwise,
    /// when the derivation is not valid in the remote store, the repair
    /// status `stale env`; the client then copies the derivation and
    /// repeats the call. Otherwise it prints a phase line on standard error
    /// and starts the dev shell build as a background job, so the build
    /// runs while the pack uploads (D-034). [`realise`](Self::realise)
    /// waits for the job.
    ///
    /// The job holds the dev shell lock `envs/v1/<hash>/lock` on descriptor 8,
    /// with the lock tools of the workspace lock, and checks for the profile
    /// again under the lock, so a dev shell builds once, also when calls of
    /// several workspaces start together (D-019). It reads `/dev/null`,
    /// because the pack follows the script on standard input, and it closes
    /// descriptor 9. Its standard output goes to `/dev/null`, so the status
    /// line stays the first line; Nix writes its build log to standard
    /// error. Only the job itself and the lock tools keep descriptor 8.
    /// `nix develop --profile` creates the profile link only after success,
    /// so a failed build leaves no profile behind.
    ///
    /// `cargo offload gc` deletes a profile folder unused for 30 days with
    /// its lock file, holding the lock. A job that waited for that lock
    /// then holds the lock of a deleted file, so after the lock it checks
    /// that the lock file is still the one at its path; if not, it creates
    /// the folder again and locks the new file, as [`realise`](Self::realise)
    /// does. The loop ends, because gc never deletes a folder that is new.
    ///
    /// When the script ends before the wait, for example because the pack
    /// read failed at the end of standard input, the
    /// [cleanup](ScriptCleanup) of this step sends `SIGUSR1` to the job
    /// and waits for it. The job then stops its running child, the lock
    /// tool or Nix, and waits for it, so no process outlives the call. The
    /// job runs each child in the background and waits for it, because a
    /// shell runs a trap only after its foreground child ends. `SIGUSR1`
    /// and not `SIGTERM` for the reason of the watchdog trap of the script
    /// builder. The wait in [`realise`](Self::realise) clears `nix_job`, so
    /// the cleanup then does nothing.
    #[must_use]
    pub fn guard(&self) -> ScriptStep {
        let stale =
            ShellWord::quote(Repair::StaleEnv.line()).expect("status lines hold no NUL byte");
        ScriptStep::trusted(format!(
            "nix_env={env}
nix_job=
if [ ! -e \"$nix_env/profile\" ]; then
  if ! command -v nix-store >/dev/null 2>&1; then
    echo 'cargo-offload: Nix mode needs nix-store on the PATH of the remote host' >&2
    exit 1
  fi
  if ! nix-store --check-validity {drv} </dev/null >/dev/null 2>&1; then
    printf '%s\\n' {stale}
    exit 0
  fi
  mkdir -p -- \"$nix_env\"
  echo 'cargo-offload: building the dev shell on the remote host while the sources upload (first use of this dev shell there)' >&2
  nix_start=$(date +%s)
  (
    trap 'kill -s TERM \"${{!:-}}\" 2>/dev/null || :; wait \"${{!:-}}\" 2>/dev/null || :; exit 1' USR1
    while :; do
      (
{lock}      ) &
      wait \"$!\"
      if {holds}; then break; fi
      mkdir -p -- \"$nix_env\"
      exec 8>>\"$nix_env/lock\"
    done
    if [ -e \"$nix_env/profile\" ]; then exit 0; fi
    nix develop {drv} --profile \"$nix_env/profile\" -c true </dev/null 8>&- &
    wait \"$!\"
  ) </dev/null >/dev/null 8>>\"$nix_env/lock\" 9>&- &
  nix_job=$!
fi
",
            env = self.env_dir,
            drv = self.drv,
            lock = lock_exec_step(8, "dev shell"),
            holds = lock_holds_file(8, "\"$nix_env/lock\""),
        ))
        .with_cleanup(ScriptCleanup::trusted(
            "if [ -n \"${nix_job:-}\" ]; then\n  kill -s USR1 \"$nix_job\" 2>/dev/null || :\n  \
             wait \"$nix_job\" 2>/dev/null || :\nfi\n"
                .to_owned(),
        ))
    }

    /// After-pack step: waits for the dev shell build that the
    /// [guard](Self::guard) started, if any, and prints a phase line with
    /// its time on standard error. A failed build ends the script with the
    /// exit code of Nix, before `ready`. Then it realises the profile when
    /// it is still missing, records the use, and points the environment
    /// link of the workspace to the profile.
    ///
    /// The realisation here holds the dev shell lock on descriptor 8 as the
    /// build job of the guard does, while the script holds the workspace
    /// lock on descriptor 9. It runs only when the profile went away after
    /// the guard, or when a script has no guard.
    #[must_use]
    pub fn realise(&self) -> ScriptStep {
        ScriptStep::trusted(format!(
            "nix_env={env}
if [ -n \"${{nix_job:-}}\" ]; then
  nix_rc=0
  wait \"$nix_job\" || nix_rc=$?
  nix_job=
  nix_time=$(( $(date +%s) - nix_start ))
  if [ \"$nix_rc\" -ne 0 ]; then
    echo \"cargo-offload: the dev shell build failed after ${{nix_time}}s\" >&2
    exit \"$nix_rc\"
  fi
  echo \"cargo-offload: dev shell ready after ${{nix_time}}s\" >&2
fi
if [ ! -e \"$nix_env/profile\" ]; then
  mkdir -p -- \"$nix_env\"
  {{
    while :; do
{lock}      if {holds}; then break; fi
      mkdir -p -- \"$nix_env\"
      exec 8>>\"$nix_env/lock\"
    done
    if [ ! -e \"$nix_env/profile\" ]; then
      nix develop {drv} --profile \"$nix_env/profile\" -c true </dev/null 8>&-
    fi
  }} 8>>\"$nix_env/lock\"
fi
touch -- \"$nix_env/last-use\"
rm -f -- {link}
ln -s -- {target} {link}
",
            env = self.env_dir,
            lock = lock_step(8, "dev shell"),
            holds = lock_holds_file(8, "\"$nix_env/lock\""),
            drv = self.drv,
            link = self.env_link,
            target = self.link_target,
        ))
    }

    /// Command prefix: enters the profile. The command starts in the work
    /// folder; the profile path is anchored at the home folder.
    #[must_use]
    pub fn command_prefix(&self) -> ScriptCommand {
        let word = |text| ShellWord::quote(text).expect("fixed words hold no NUL byte");
        ScriptCommand::new(word("nix"))
            .arg(word("develop"))
            .arg(self.profile.clone())
            .arg(word("-c"))
    }
}

#[cfg(test)]
#[path = "steps_tests.rs"]
mod tests;
