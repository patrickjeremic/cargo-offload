---
name: cargo-offload
description: Run Cargo commands of a Rust workspace on a remote build host over SSH and continue locally with the result. Use it for builds, checks, clippy, and tests that would load this machine.
---

# cargo-offload

`cargo offload <cargo args>` runs a Cargo command on a remote host over SSH. It sends the sources, runs Cargo there, prints its output, and, for `build`, `run`, and `doc`, copies the remote target state into the local `target/`. Local Cargo then treats the remote build as its own: a local `cargo build` or `cargo run` afterwards finds the units fresh and compiles nothing.

## When to use it

- Use it for `build`, `check`, `clippy`, `test`, `nextest`, `doc`, and `run` when the build would load this machine or the host is faster.
- `build`, `run`, and `doc` sync the target back by default. `check`, `clippy`, `test`, `nextest`, and `bench` leave it on the host, so a later local Cargo command can rebuild; pass `--sync-target` before Cargo's first `--` to sync the target instead.
- Tests run on the remote host, with its CPUs and its environment.
- Do not use it for commands that only read local state, such as `cargo metadata` or `cargo fmt`; run those locally.

## Commands

| Command | Effect |
|---|---|
| `cargo offload <cargo subcommand> [args]` | Runs the Cargo subcommand on the host. `build` and `b`, `run` and `r`, `doc` and `d`, and other commands sync the target state into the local `target/`; `check` and `c`, `clippy`, `test` and `t`, `nextest`, and `bench` leave it on the host unless `--sync-target` is given before or after the subcommand, but before Cargo's first `--`. |
| `cargo offload run [args] [-- program args]` | Builds on the host, syncs, checks that this machine can start the program, then runs `cargo run` locally. |
| `cargo offload tui` | Shows the running and recently finished calls of this machine in a full-screen view. Needs a terminal. |
| `cargo offload gc [--dry-run]` | Deletes the remote workspaces and dev shells that no call used for 30 days, prunes the remote repositories, and frees disk space when the host is low on it. `--dry-run` only lists what it would delete. |
| `cargo offload doctor` | Checks this machine, the SSH connection, and the host, one line for each check. |
| `cargo offload skill` | Prints this guide. |

`gc`, `doctor`, `skill`, and `tui` are reserved names; every other subcommand goes to Cargo.

The host comes from `--host <HOST>` before the subcommand, or from the variable `CARGO_OFFLOAD_HOST`. Any destination that `ssh` accepts works in both modes, including `ssh://user@host:port` and aliases of `~/.ssh/config`; an alias can set `Port`:

```sh
cargo offload --host buildbox nextest run --workspace
CARGO_OFFLOAD_HOST=buildbox cargo offload clippy --all-targets -- -D warnings
```

Run the command from the folder where you would run Cargo; the remote Cargo starts in the same folder relative to the worktree.

## Exit codes

| Code | Meaning |
|---|---|
| The code of Cargo | Cargo ran on the host. A test failure gives 101, as with local Cargo. For `run`, the code of the local program. |
| 255 | The SSH connection failed or broke, or the remote watchdog stopped the call. Nothing synced. |
| 74 | Cargo finished, but target finalization failed: the target sync of a synced call, or the target metadata of a lightweight call. The error follows the Cargo output. |
| 1 | An error of the tool before or around Cargo, for example no host, a refused `+toolchain`, a failed dev shell evaluation, or a missing loader for `run`. |

`cargo offload doctor` exits with 1 when a check found an error, and with 0 otherwise; warnings keep 0.

## Output

- Cargo's standard output and standard error arrive on the same streams as with local Cargo.
- The tool writes its own lines on standard error, each starting with `cargo-offload: `. They tell the phase, for example that the host builds the dev shell while the sources upload, that rustup or the toolchain installs, that the dev shell changed and the call runs again, or that a lock is held. They are not Cargo output.
- When a stream is not a terminal, as for an agent or a script, it gets plain output: no color codes and no progress lines, the same text as Cargo without colors. A terminal gets the colors and the progress bar. `--color` still goes to the remote Cargo. On Ctrl-C, a held unfinished plain line is written before the client exits.

## What syncs

The sources go as a git snapshot of the files on disk:

- Synced: tracked files, including those that an ignore rule matches, and untracked files that git does not ignore, with uncommitted changes; initialized submodules and other nested repositories; path dependencies outside the worktree, including `[patch]` entries with a `path`.
- Not synced: untracked files that git ignores (for example an untracked `.env`), Cargo target folders, and submodules without a checkout. A file that the build needs must therefore be tracked or not ignored.
- The git refs, the index, and the staging area of the repository stay unchanged.

For a synced command, the profile folders of the remote target (`debug/`, `release/`, ...), `doc/`, and the outputs sync into the local `target/` afterwards. `incremental/` does not sync. A target folder outside the worktree stays on the host. When the host has another system than this machine, the target stays on the host and `run` is refused. A lightweight command downloads none of this and leaves the local `target/` untouched, so the next local Cargo command can rebuild; its units still track for a later sync.

## Environment

- The local machine needs rsync 3.1.3 or later. A synced call checks it once before the target sync; an older version stops the sync with exit 74 and an error naming the found and required versions. A lightweight call runs no rsync and no such probe.
- SHA-1 and SHA-256 repositories are supported. Every remote git folder uses the local repository's object format; SHA-256 needs git 2.29 or later on both machines. Nix cannot evaluate a flake in a SHA-256 git repository, so SHA-256 currently works in plain mode only.
- A project with `flake.nix` at the top of the worktree runs Cargo in the default dev shell of the flake on the host (Nix mode). The host needs Nix with flakes; it builds the dev shell once.
- A project without a flake runs Cargo through rustup with the toolchain of `rust-toolchain.toml` (plain mode). Pin an exact version there, so both machines use the same release; `stable` can differ.
- `+toolchain` arguments are refused in both modes: the project owns the toolchain.
- Remote Cargo sees the local `CARGO_HOME` path and the local worktree path in a mount namespace on Linux hosts. In plain mode with a rustup Cargo, it also mirrors `RUSTUP_HOME` so local `clippy` stays fresh. Without the namespace, or with a non-rustup Cargo, plain-mode `clippy` warns once per host that local `cargo clippy` rebuilds the workspace crates; `cargo offload doctor` names the path reason.
- Remote Cargo receives local `CI`, `CARGO_INCREMENTAL`, and `CARGO_PROFILE_*` values; names unset locally are unset remotely.

## Limits

- A new SSH connection gives up after 30 s. A connection that stops answering ends the call after 60 s with 255, and the host stops the remote build 60 s after the last heartbeat.
- The shared SSH connection stays open 60 minutes after the last call, so later calls start fast.
- The host keeps 10 % of its disk free (at least 5 GiB, at most 50 GiB): below that, a call deletes whole target folders of other remote workspaces of the same user, least recently used first, and the next call in such a workspace builds its target again. When the floor cannot be reached, the next call prints one warning line.
- Remote workspaces stay until `cargo offload gc` deletes those unused for 30 days.
- Only one call runs at a time in a worktree; a second call waits for the lock of the first.

## Fixes for common problems

- No host: pass `--host <HOST>` or set `CARGO_OFFLOAD_HOST`.
- Exit code 255 or "cannot open the SSH connection": run `ssh <HOST> true` in a terminal. A security key (YubiKey) or a smartcard can need a touch or a PIN, which needs a terminal; an agent that refuses the key shows `agent refused operation`. Unlock or touch the key, or load the key with `ssh-add`, then repeat.
- Private git dependencies fail on the host: the login shell of the host can replace the forwarded agent (`SSH_AUTH_SOCK`). `cargo offload doctor` says so; keep the forwarded `SSH_AUTH_SOCK` in the start-up files of that shell.
- "has no rustup" in plain mode: the tool asks `[y/N]` before it installs rustup on the host, and the question needs a terminal. Without one it stops with 1. Run one call in a terminal and answer `y`, or install rustup on the host.
- `run` stops because the loader of the program is missing (plain mode on a NixOS client): enable `programs.nix-ld`, or give the project a flake.
- Local Cargo rebuilds after a sync and the tool printed that a variable differs (for example `CPATH`, `LIBRARY_PATH`, `PKG_CONFIG_PATH`, `OPENSSL_*`): a build script tracks that variable, and its value differs between the host and this shell. Give it the same value on both, or remove it from the global shell environment. The tool names the variable, never its value.
- With mbx in the dev shell and a host without the mount namespace, the local `target/` must be managed by mbx (`mbx adopt <worktree>`), else synced build scripts fail locally. `cargo offload doctor` checks this.
- A protocol or sync error that persists: run `cargo offload doctor` and fix its errors first.
