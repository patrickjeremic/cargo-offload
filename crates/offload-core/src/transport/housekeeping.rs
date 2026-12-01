//! The housekeeping of the remote state folder: the script of
//! `cargo offload gc`, and the free-space floor that each Cargo call checks
//! in the background (D-014, D-024, D-048).
//!
//! See `docs/architecture.md`, sections "Command surface" and "Remote
//! layout", and `docs/target-sync.md`, section "Free-space floor". The
//! scripts are POSIX `sh` with GNU `find -printf`, as the target report;
//! every value goes into the text as a [`ShellWord`], and the rest is fixed
//! text of this module. The locks use the descriptors of the call script
//! for the same files: 9 for a workspace or dev shell lock, 6 for a
//! repository lock, and 5 for the lock of the floor check.

use super::remote_script::{LockKind, RemoteScript, ScriptStep, lock_kind_step};
use crate::{
    ShellWord,
    limits::{FREE_FLOOR_MAX, FREE_FLOOR_MIN, FREE_FLOOR_PERCENT, GC_UNUSED_AGE},
};

/// What `cargo offload gc` does with what it finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcRun {
    /// Deletes and prunes, and prints what it deleted and the freed size.
    Delete,
    /// Only lists what a [`GcRun::Delete`] would delete. It takes no lock
    /// that waits, and changes no file.
    DryRun,
}

/// The clock that gives the age of a workspace or a dev shell profile in
/// `cargo offload gc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostClock {
    /// The clock of the remote host, `date +%s`, which also gave the file
    /// times.
    Host,
    /// A fixed time in seconds since the Unix epoch, for tests.
    At(u64),
}

/// The housekeeping of the remote state folder `root`.
///
/// ```
/// use offload_core::{GcRun, HostClock, Housekeeping, ShellWord};
///
/// let housekeeping = Housekeeping::new(ShellWord::home_path(".cache/cargo-offload")?);
/// let gc = housekeeping.gc_script(GcRun::DryRun, HostClock::Host);
/// assert!(gc.as_str().contains("hk_run=list"));
/// assert!(!gc.reads_pack());
/// # Ok::<(), offload_core::QuoteError>(())
/// ```
#[derive(Clone, Debug)]
pub struct Housekeeping {
    root: ShellWord,
}

impl Housekeeping {
    /// The record of a floor that the last check could not reach, in the
    /// state folder: the free space and the floor in KiB.
    pub const BELOW_FLOOR_FILE: &str = "below-floor-v1";

    /// The lock of the floor check, in the state folder. One check runs at
    /// a time; a check that finds it held ends, and `cargo offload gc`
    /// waits for it.
    pub const FLOOR_LOCK_FILE: &str = "floor-lock";

    /// The housekeeping of the state folder `root`. A
    /// [`ShellWord::home_path`] stays valid after any `cd` of a script.
    #[must_use]
    pub const fn new(root: ShellWord) -> Self {
        Self { root }
    }

    /// The script of `cargo offload gc`. It prints one line for each thing
    /// that it deletes, or would delete in a [dry run](GcRun::DryRun), and
    /// the freed size last.
    ///
    /// 1. Workspaces whose `last-use` is older than [`GC_UNUSED_AGE`]
    ///    (D-014), the least recently used first. A workspace without
    ///    `last-use` counts from the time of its folder. A workspace whose
    ///    lock another process holds stays: a call uses it.
    /// 2. Dev shell profiles `envs/v1/<hash>` whose `last-use` is older than
    ///    that, unless a build holds their lock. Each call that enters a
    ///    profile updates its `last-use`.
    /// 3. In each repository, under its lock taken exclusive, so after
    ///    every running sync: the refs of the workspaces that are gone,
    ///    then `git gc --prune=now`. The lock keeps the syncs out, so the
    ///    two weeks of `git gc --auto` (D-024), which protect a pack until
    ///    its ref update in a parallel sync, are not needed here. A
    ///    repository without a ref goes whole, except its lock file.
    /// 4. The free-space floor of [`floor_step`](Self::floor_step), with
    ///    no current workspace.
    #[must_use]
    pub fn gc_script(&self, run: GcRun, clock: HostClock) -> RemoteScript {
        let mut text = prelude(LockKind::Exclusive);
        text.push_str("hk_repo_lock() {\n");
        text.push_str(&lock_kind_step(6, "repository", LockKind::Exclusive));
        text.push_str("}\n");

        // The settings of the run, then the state folder as a physical
        // path, as the target records name it.
        text.push_str(match run {
            GcRun::Delete => "hk_run=delete\n",
            GcRun::DryRun => "hk_run=list\n",
        });
        match clock {
            HostClock::Host => text.push_str("hk_now=$(date +%s)\n"),
            HostClock::At(seconds) => text.push_str(&format!("hk_now={seconds}\n")),
        }
        text.push_str(&format!("hk_idle={}\n", GC_UNUSED_AGE.as_secs()));
        text.push_str(&format!(
            "root=$(CDPATH= cd -- {} 2>/dev/null && pwd -P) || {{\n  \
             echo 'nothing to collect: the remote host has no state folder of cargo-offload'\n  \
             exit 0\n}}\n",
            self.root
        ));

        text.push_str(GC_MAIN);
        text.push_str(GC_REPOSITORIES);
        text.push_str(GC_FLOOR);
        RemoteScript::trusted(text)
    }

    /// The step after each Cargo call (D-048): it prints one warning line
    /// on standard error when the last floor check could not reach the
    /// floor, then starts the floor check detached and returns at once.
    ///
    /// The check runs in a new session (`setsid`, else `nohup` on a host
    /// without it) with standard input, output, and error on `/dev/null`
    /// and every other descriptor of the script closed, so it neither
    /// delays the exit of the script nor keeps the SSH session open, holds
    /// no lock of the call, and a stop of the call does not reach it.
    ///
    /// The check reads the free space of the disk of the state folder with
    /// `df -P -k`. Below the floor (10 % of the capacity, at least 5 GiB,
    /// at most 50 GiB), it deletes the target folder of the last report of
    /// the other workspaces, the least recently used first by `last-use`,
    /// and measures again after each one, until the floor holds. It skips
    /// the workspace of the call and each workspace whose lock it cannot
    /// take at once, and holds the lock while it deletes. A floor that it
    /// cannot reach goes into [`BELOW_FLOOR_FILE`](Self::BELOW_FLOOR_FILE)
    /// for the next call; a floor that holds removes the record.
    #[must_use]
    pub fn floor_step(&self) -> ScriptStep {
        let mut check = prelude(LockKind::Try);
        check.push_str(FLOOR_CHECK_MAIN);
        let check = ShellWord::quote(&check).expect("fixed text holds no NUL byte");
        ScriptStep::trusted(format!(
            "hk_root={root}\n{KIB_FUNCTION}{FLOOR_WARNING}\
             if command -v setsid >/dev/null 2>&1; then hk_detach=setsid; else hk_detach=nohup; fi\n\
             \"$hk_detach\" sh -c {check} sh \"$hk_root\" \"${{ws##*/}}\" \
             </dev/null >/dev/null 2>&1 3>&- 4>&- 5>&- 6>&- 7>&- 8>&- 9>&- &\n",
            root = self.root,
        ))
    }
}

/// `set -eu`, the shell functions of the floor and of the workspace list
/// with the floor of D-048 in KiB, and `hk_floor_lock`, which takes the
/// lock of the floor check with `floor_lock`.
fn prelude(floor_lock: LockKind) -> String {
    const BYTES_PER_KIB: u64 = 1024;
    let mut text = String::from("set -eu\n");
    text.push_str(KIB_FUNCTION);
    text.push_str(&format!(
        "hk_measure() {{\n  \
         hk_df=$(df -P -k -- \"$root\" 2>/dev/null | awk -v p={FREE_FLOOR_PERCENT} \
         -v lo={lo} -v hi={hi} '{MEASURE_AWK}')\n  \
         [ -n \"$hk_df\" ] || return 1\n  \
         hk_free=${{hk_df% *}}\n  \
         hk_floor=${{hk_df#* }}\n}}\n",
        lo = FREE_FLOOR_MIN / BYTES_PER_KIB,
        hi = FREE_FLOOR_MAX / BYTES_PER_KIB,
    ));
    // A dry run creates no lock file: a missing one has no holder.
    text.push_str(
        "hk_try_lock() {\n  \
         if [ ! -e \"$1\" ] && [ \"$hk_run\" = list ]; then return 0; fi\n  \
         ( : >>\"$1\" ) 2>/dev/null || return 1\n  exec 9>>\"$1\"\n",
    );
    text.push_str(&lock_kind_step(9, "workspace or dev shell", LockKind::Try));
    text.push_str("}\nhk_floor_lock() {\n");
    text.push_str(&lock_kind_step(5, "free space floor", floor_lock));
    text.push_str("}\n");
    text.push_str(FUNCTIONS);
    text
}

/// `hk_kib <KiB>` prints a size for people.
const KIB_FUNCTION: &str = r#"hk_kib() {
  awk -v k="$1" 'BEGIN { split("KiB MiB GiB TiB", u, " "); i = 1; while (k >= 1024 && i < 4) { k /= 1024; i++ } printf "%.1f %s\n", k, u[i] }'
}
"#;

/// The second line of `df -P -k` gives the capacity (field 2) and the
/// free space for the user (field 4) in KiB; the floor is 10 % of the
/// capacity, at least `lo` and at most `hi` KiB. `%.0f`, because some awk
/// print `%d` through a 32-bit integer.
const MEASURE_AWK: &str = "NR == 2 && $2 ~ /^[0-9]+$/ && $4 ~ /^[0-9]+$/ { f = int($2 / 100) * p; \
                           if (f < lo) f = lo; if (f > hi) f = hi; printf \"%.0f %.0f\\n\", $4, f }";

/// The functions that the floor check and `cargo offload gc` share.
///
/// - `hk_name <name> <length>`: the name is a key or a hash of the tool:
///   `length` lowercase letters and digits (64 for a workspace or
///   repository key, 32 for a derivation hash). The housekeeping never
///   touches another folder.
/// - `hk_size <folder>`: its size in KiB, 0 when it is gone.
/// - `hk_workspaces`: `<time> <key>` for each workspace, the least recently
///   used first: the file time of its `last-use`, else of its folder.
/// - `hk_target <workspace>`: the target folder that its last report named,
///   when it lies inside its work tree; the record holds the physical path
///   of the work tree, as `root` does.
/// - `hk_alive <key>`: the workspace exists, and this run has not deleted
///   it, or would not in a dry run (`hk_gone`).
/// - `hk_floor <current key>`: the floor of D-048. `hk_run` is `check` for
///   the detached check, which prints nothing and measures no size,
///   `delete`, or `list` for a dry run, which adds the size that the run
///   would free (`hk_freed`) to the free space.
const FUNCTIONS: &str = r#"hk_name() {
  case $1 in *[!0-9a-z]*) return 1 ;; esac
  [ "${#1}" -eq "$2" ]
}
hk_size() {
  du -sk -- "$1" 2>/dev/null | awk 'NR == 1 { s = $1 } END { print s + 0 }'
}
hk_workspaces() {
  for hk_w in "$root"/ws/*; do
    hk_name "${hk_w##*/}" 64 && [ -d "$hk_w" ] || continue
    hk_t=$(find "$hk_w/last-use" "$hk_w" -prune -printf '%T@\n' 2>/dev/null | head -n 1)
    printf '%s %s\n' "${hk_t%.*}" "${hk_w##*/}"
  done | sort -n
}
hk_target() {
  hk_t=$(cat -- "$1/target" 2>/dev/null) && hk_t=$(CDPATH= cd -- "$hk_t" 2>/dev/null && pwd -P) || return 1
  case $hk_t in "$1"/src/?*) printf '%s\n' "$hk_t" ;; *) return 1 ;; esac
}
hk_alive() {
  [ -d "$root/ws/$1" ] || return 1
  case $hk_gone in *" $1 "*) return 1 ;; esac
}
hk_floor() {
  hk_measure || return 0
  if [ "$hk_run" = list ]; then hk_free=$((hk_free + hk_freed)); fi
  if [ "$hk_free" -ge "$hk_floor" ]; then
    if [ "$hk_run" != list ]; then rm -f -- "$root/below-floor-v1"; fi
    return 0
  fi
  if [ "$hk_run" != check ]; then
    echo "free space $(hk_kib "$hk_free") is below the floor $(hk_kib "$hk_floor")"
  fi
  hk_list=$(hk_workspaces)
  while read -r hk_time hk_key; do
    if [ -z "$hk_key" ] || [ "$hk_key" = "$1" ] || ! hk_alive "$hk_key"; then continue; fi
    hk_w=$root/ws/$hk_key
    hk_target "$hk_w" >/dev/null || continue
    if ! hk_try_lock "$hk_w/lock"; then
      exec 9>&-
      if [ "$hk_run" != check ]; then echo "kept the target folder of workspace $hk_key: in use"; fi
      continue
    fi
    if hk_dir=$(hk_target "$hk_w"); then
      case $hk_run in
      check)
        rm -rf -- "$hk_dir"
        hk_measure || hk_free=$hk_floor
        ;;
      delete)
        hk_size=$(hk_size "$hk_dir")
        rm -rf -- "$hk_dir"
        hk_freed=$((hk_freed + hk_size))
        echo "deleted the target folder of workspace $hk_key: $(hk_kib "$hk_size")"
        hk_measure || hk_free=$hk_floor
        ;;
      list)
        hk_size=$(hk_size "$hk_dir")
        hk_freed=$((hk_freed + hk_size))
        hk_free=$((hk_free + hk_size))
        echo "would delete the target folder of workspace $hk_key: $(hk_kib "$hk_size")"
        ;;
      esac
    fi
    exec 9>&-
    if [ "$hk_free" -ge "$hk_floor" ]; then break; fi
  done <<EOF
$hk_list
EOF
  if [ "$hk_free" -ge "$hk_floor" ]; then
    if [ "$hk_run" != list ]; then rm -f -- "$root/below-floor-v1"; fi
    return 0
  fi
  if [ "$hk_run" != list ]; then
    printf '%s %s\n' "$hk_free" "$hk_floor" >"$root/below-floor-v1.$$"
    mv -f -- "$root/below-floor-v1.$$" "$root/below-floor-v1"
  fi
  if [ "$hk_run" != check ]; then
    echo "free space $(hk_kib "$hk_free") stays below the floor $(hk_kib "$hk_floor")"
  fi
}
"#;

/// The detached floor check: `sh -c <check> sh <root> <current key>`.
const FLOOR_CHECK_MAIN: &str = r#"root=$(CDPATH= cd -- "$1" 2>/dev/null && pwd -P) || exit 0
hk_run=check
hk_freed=0
hk_gone=' '
exec 5>>"$root/floor-lock"
hk_floor_lock || exit 0
hk_floor "$2"
"#;

/// The warning of the call after a check that could not reach the floor.
const FLOOR_WARNING: &str = r#"if [ -f "$hk_root/below-floor-v1" ] && read -r hk_free hk_floor <"$hk_root/below-floor-v1"; then
  echo "cargo-offload: the disk of the remote host has $(hk_kib "$hk_free") free, below the floor of $(hk_kib "$hk_floor"); deleting the target folders of the other workspaces did not free enough" >&2
fi
"#;

/// Workspaces and dev shell profiles of `cargo offload gc`, after
/// `hk_run`, `hk_now`, `hk_idle`, and `root`.
const GC_MAIN: &str = r#"hk_freed=0
hk_gone=' '
hk_profiles=0
if [ "$hk_run" = list ]; then echo 'dry run: nothing is deleted'; fi
hk_list=$(hk_workspaces)
while read -r hk_time hk_key; do
  [ -n "$hk_key" ] || continue
  hk_age=$((hk_now - hk_time))
  [ "$hk_age" -gt "$hk_idle" ] || continue
  hk_what="workspace $hk_key, unused for $((hk_age / 86400)) days"
  hk_w=$root/ws/$hk_key
  if ! hk_try_lock "$hk_w/lock"; then
    exec 9>&-
    echo "kept $hk_what: in use"
    continue
  fi
  hk_size=$(hk_size "$hk_w")
  if [ "$hk_run" = delete ]; then
    rm -rf -- "$hk_w"
    echo "deleted $hk_what: $(hk_kib "$hk_size")"
  else
    echo "would delete $hk_what: $(hk_kib "$hk_size")"
  fi
  exec 9>&-
  hk_freed=$((hk_freed + hk_size))
  hk_gone="$hk_gone$hk_key "
done <<EOF
$hk_list
EOF
for hk_e in "$root"/envs/v1/*; do
  hk_name "${hk_e##*/}" 32 && [ -d "$hk_e" ] || continue
  hk_time=$(find "$hk_e/last-use" "$hk_e" -prune -printf '%T@\n' 2>/dev/null | head -n 1)
  [ -n "$hk_time" ] || continue
  hk_age=$((hk_now - ${hk_time%.*}))
  [ "$hk_age" -gt "$hk_idle" ] || continue
  hk_what="dev shell profile ${hk_e##*/}, unused for $((hk_age / 86400)) days"
  if ! hk_try_lock "$hk_e/lock"; then
    exec 9>&-
    echo "kept $hk_what: in use"
    continue
  fi
  hk_size=$(hk_size "$hk_e")
  if [ "$hk_run" = delete ]; then
    rm -rf -- "$hk_e"
    echo "deleted $hk_what: $(hk_kib "$hk_size")"
  else
    echo "would delete $hk_what: $(hk_kib "$hk_size")"
  fi
  exec 9>&-
  hk_freed=$((hk_freed + hk_size))
  hk_profiles=$((hk_profiles + 1))
done
"#;

/// The repositories of `cargo offload gc`, with `hk_repo_lock`.
const GC_REPOSITORIES: &str = r#"for hk_r in "$root"/repos/v1/*; do
  hk_name "${hk_r##*/}" 64 || continue
  hk_git=$hk_r/repo.git
  [ -d "$hk_git" ] || continue
  if [ "$hk_run" = delete ]; then
    exec 6>>"$hk_r/lock"
    hk_repo_lock
  fi
  hk_kept=0
  hk_refs=$(git --git-dir="$hk_git" for-each-ref --format='%(refname)' refs/offload/)
  for hk_ref in $hk_refs; do
    hk_key=${hk_ref#refs/offload/}
    if hk_alive "$hk_key"; then
      hk_kept=$((hk_kept + 1))
    elif [ "$hk_run" = delete ]; then
      git --git-dir="$hk_git" update-ref -d "$hk_ref"
      echo "removed the ref of workspace $hk_key from repository ${hk_r##*/}"
    else
      echo "would remove the ref of workspace $hk_key from repository ${hk_r##*/}"
    fi
  done
  hk_size=$(hk_size "$hk_git")
  if [ "$hk_kept" -eq 0 ]; then
    if [ "$hk_run" = delete ]; then
      rm -rf -- "$hk_git"
      echo "deleted repository ${hk_r##*/}, no workspace left: $(hk_kib "$hk_size")"
    else
      echo "would delete repository ${hk_r##*/}, no workspace left: $(hk_kib "$hk_size")"
    fi
    hk_freed=$((hk_freed + hk_size))
  elif [ "$hk_run" = delete ]; then
    git --git-dir="$hk_git" gc --prune=now --quiet
    hk_after=$(hk_size "$hk_git")
    echo "pruned repository ${hk_r##*/}: $(hk_kib "$hk_size") to $(hk_kib "$hk_after")"
    hk_freed=$((hk_freed + hk_size - hk_after))
  else
    echo "would prune repository ${hk_r##*/}"
  fi
  if [ "$hk_run" = delete ]; then exec 6>&-; fi
done
"#;

/// The floor and the summary of `cargo offload gc`, with `hk_floor_lock`.
const GC_FLOOR: &str = r#"if [ "$hk_run" = delete ]; then
  exec 5>>"$root/floor-lock"
  hk_floor_lock
fi
hk_floor ''
if [ "$hk_run" = delete ]; then
  exec 5>&-
  echo "freed $(hk_kib "$hk_freed")"
  if [ "$hk_profiles" -gt 0 ]; then
    echo 'the Nix garbage collection of the host frees the store paths of the deleted dev shell profiles'
  fi
else
  echo "would free $(hk_kib "$hk_freed"), and more by the prune of the repositories"
fi
"#;
