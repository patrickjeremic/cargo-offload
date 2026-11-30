# Architecture

## Overview

cargo-offload compiles a Rust workspace on a remote host over SSH. Local Cargo then treats the remote build as its own build (D-015).

This document describes the design of the cleanroom rewrite (D-001). The plan is [plans/001-cleanroom-rewrite.md](../plans/001-cleanroom-rewrite.md). Until the cutover slice, the old code at the repository root still exists.

Other parts of the design:

- [Source sync](sync.md): git snapshots and thin packs.
- [Environment](environment.md): Nix mode and plain mode.
- [Transport](transport.md): the SSH session, the remote script, and the call protocol.
- [Target sync](target-sync.md): the remote target state in the local `target/`, the same paths, and local runs.
- [Decision ledger](decisions.md).

## Execution model

The unit of remote work is the whole workspace (D-002). One command does these steps:

1. Take a git snapshot of the local working tree.
2. Send only the objects that the remote host does not have.
3. Enter the project environment on the remote host.
4. Run Cargo on the remote host and stream its output.
5. Sync the remote target state into the local `target/`, as rsync deltas (D-015).
6. For `run`, run `cargo run` locally. Local Cargo finds every unit fresh.

Build scripts, proc macros, linking, and tests run on the remote host. The local machine does not intercept rustc.

## Crate layout

The repository is a Cargo workspace with all crates under `crates/`.

| Crate | Owns | I/O |
|---|---|---|
| `offload-core` | Remote script generation, argument quoting, the status-line protocol, workspace keys, selection of the path method, selection of the target folders to sync | None |
| `cargo-offload` | The binary: clap command line, SSH, git, Nix, and rsync processes, local state files | All |

The core crate is pure. Its unit tests need no network and no remote host. The tests of the shell crate run the generated remote script locally with `sh` in a temporary folder.

Each commit passes `dlint --staged` (D-018). Its rules limit file length, directory width, and inline test modules, so unit tests live in sibling `<module>_tests.rs` files.

## Command surface

Version 1 compiles remotely and continues locally (D-007, D-015).

| Command | Effect |
|---|---|
| `cargo offload <cargo subcommand> [args]` | Runs the Cargo subcommand on the remote host. Streams the output, syncs the target state, and returns the exit code of Cargo. `test` and `nextest` run the tests on the remote host (D-016). |
| `cargo offload run [args] [-- program args]` | Runs `cargo build` on the remote host, syncs the target state, and runs `cargo run` locally. |
| `cargo offload gc` | Deletes remote workspaces that are unused for 30 days (D-014). |
| `cargo offload doctor` | Checks the SSH connection and the tools on the remote host. |
| `cargo offload skill` | Prints a usage guide for coding agents in skill format (D-036). |

`gc`, `doctor`, and `skill` are reserved names. All other subcommands go to Cargo unchanged.

The host comes from `--host` or from the `CARGO_OFFLOAD_HOST` variable. Both accept the forms of `ssh`, so `~/.ssh/config` host aliases work.

- Cargo runs in the remote work tree, in the same folder relative to the worktree as the current local folder. A local folder that holds no tracked file is created in the remote work tree.
- When `ssh` exits with 255, the connection failed or broke, or the remote watchdog stopped the call. The tool then reports a connection error and exits with 255, and does not sync the target.
- When the target sync fails, the tool prints the error after the output of Cargo and exits with 74 (see [Exit code](target-sync.md#exit-code)).

What works now, during the rewrite:

- `cargo offload <cargo subcommand> [args]` in Nix mode: the source sync, the dev shell with the parallel check of D-021, the repairs, the output, the exit code of Cargo, and the target sync into the local `target/`, so local Cargo continues from the remote build.
- `cargo offload run [args] [-- program args]` and its alias `r`: the remote build, the target sync, and the local `cargo run`.
- A project without `flake.nix` stops with an error, because plain mode does not exist yet.
- `gc` and `doctor` stop with an error.

## Remote requirements

The remote host needs almost no setup (D-004).

| Mode | Remote host needs |
|---|---|
| Nix mode | SSH server, git, rsync, Nix with flakes |
| Plain mode | SSH server, git, rsync, a C compiler, and `rustup`. When `rustup` is absent, the tool can install it after a `[y/N]` prompt (D-012). |

The path method of D-026 uses `unshare` from util-linux and unprivileged user namespaces on Linux hosts. Without them, the remote build still runs, and the tool warns that local Cargo will rebuild.

The tool installs no agent and no service. In Nix mode, the toolchain, mbx, and the native libraries come from the project flake.

## Remote layout

All remote state lives under `~/.cache/cargo-offload/`. Shared parts serve all worktrees of a repository, so parallel worktrees never repeat a transfer or a realisation (D-019).

```text
~/.cache/cargo-offload/
  repos/<repository key>/
    repo.git/               bare repository: snapshot objects of all worktrees
    lock                    held by pruning; syncs take it shared
  ws/<worktree key>/
    git/                    git folder of the work tree: index, HEAD at the snapshot, objects of repo.git through alternates (D-043)
    src/                    work tree; Cargo runs here
      .git                  file that names git/ (D-043)
      target/               plain target folder, never an mbx-managed target (D-045)
    calls/                  call markers of the calls since the last finished sync (D-039)
    settled, settled-units  calls whose units have their T, and each such unit with its T (D-043)
    target                  target folder of the last report (D-043)
    version                 the work tree has had the local times of all files (D-043)
    env -> ../../envs/<derivation hash>/profile
    lock                    serializes calls on this worktree
    root/                   empty mount point of the namespace root (D-026)
    last-use                time of the last call
  envs/<derivation hash>/
    profile                 Nix profile of the dev shell (GC root)
    last-use                time of the last call that used it
  cargo-home/               crate folder at the local CARGO_HOME path (D-026)
  hashes/                   content hash cache of the target sync
  rustup/                   plain-mode rustup, only after a yes (D-012)
```

- The repository key is a hash of a client ID and the absolute local path of the common git dir. All worktrees of a repository share it.
- The worktree key is a hash of the client ID and the absolute local worktree path. Each worktree has its own work tree, index, ref (`refs/offload/<worktree key>`), and lock.
- The client ID is random. The client stores it in its local state folder.
- mbx keeps compiled results in the mbx store of the remote user. All workspaces share them. When two builds start at the same time, dependency units compile once; build scripts and workspace crates can compile twice. Measured on `hetzner` on 2026-11-27: two parallel cold builds of a 43-unit project compiled 47 units, against 43 for one build.
- Cargo runs with two parts of mbx turned off: managed targets (`MBX_TARGET_VIEWS=0`) and the shared `OUT_DIR` (`MBX_SHARE_OUT_DIR=0`). The target folder of a workspace is a plain folder of the work tree, so the collection of mbx, which removes a managed target whose checkout path does not exist, never removes it; the checkout path exists only in the namespace (D-045). The compile cache and the scheduler of mbx stay on. See [Target folder](target-sync.md#target-folder).
- `cargo offload gc` deletes a worktree when its `last-use` is older than 30 days (D-014). It deletes an environment profile that no call used for 30 days. It prunes repository objects that no remaining worktree ref reaches. The mbx store keeps its own budget.
- All calls to one host share one SSH connection. Beyond the session limit of the SSH server, `ssh` opens an extra connection (D-023). See [SSH session](transport.md#ssh-session).

## Cross-system use

Version 1 supports a Linux client with a Linux host (D-025). Cross-system use, for example a macOS client with a Linux host, is a deferred follow-up with a gate. See [Cross-system use](target-sync.md#cross-system-use).

- Nix mode can evaluate the dev shell of another system on the local machine. Evaluation does not build.
- macOS binaries from a Linux host are a non-goal (D-006). A macOS remote host would serve macOS clients as a same-system setup.

## Future Cargo releases

The tool keeps three parts replaceable, because Cargo can take them over (D-020):

- The path method. Cargo 1.101 stabilises `profile.trim-paths`. A Cargo change planned for 1.102 removes absolute source paths from fingerprints when `trim-paths` is on (rust-lang/cargo#17556). The tool must not turn on `trim-paths` itself, because it changes the binaries.
- The timestamp rule. Cargo work on content-based freshness can replace it.
- The local deduplication across worktrees. The cross-workspace cache goal of Cargo for 2026 can replace parts of it.

## Non-goals

- Remote run, port forwarding, and a generic `exec` command in version 1 (D-008).
- rustc interception (D-002).
- Pulling the mbx cache of the remote host to the local machine.
- A background sync watcher. A snapshot without changes costs about 10 ms, so a watcher saves almost nothing.
- macOS binaries from a Linux host (D-006).
