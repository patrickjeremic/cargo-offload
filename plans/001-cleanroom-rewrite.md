# Cleanroom Rewrite of cargo-offload

Status: Approved
Target workflow: agent-orchestration

## User Requirements

- Rewrite cargo-offload from first principles, in this repository (D-001).
- Run the whole workspace on the remote host. Do not intercept rustc (D-002).
- Use the project flake dev shell when the project has one. Use plain mode with rustup otherwise (D-003).
- The remote host needs almost no setup: SSH, git, rsync, and Nix in Nix mode (D-004).
- The remote side is one generated POSIX `sh` script for each call (D-005).
- Version 1 supports a Linux client with a Linux host. Cross-system use is a deferred follow-up (D-006, D-025).
- Version 1 compiles remotely and runs binaries locally (D-007).
- A remote build counts as a local build: the remote target state syncs into the local `target/`, with no separate artifact folder (D-015).
- `test` and `nextest` run on the remote host (D-016).
- The remote Cargo uses the local paths: crate folder and work tree in a Linux mount namespace, else the local crate path directly, else a warning (D-026).
- Build our own tool and borrow ideas from others (D-020).
- In Nix mode, start with the last known dev shell and check it in parallel (D-021).
- Parallel builds from several worktrees of the same repository share all work: no repeated upload, download, realisation, or compilation of the same content (D-019).
- Sync the sources as git snapshots. Require git (D-009).
- Forward the SSH agent on the Cargo call, for private git dependencies (D-010).
- Design for internet latency (D-011).
- Ask `[y/N]` before plain mode installs rustup on the remote host (D-012).
- Keep the SSH connection open 60 minutes after the last call (D-013).
- `cargo offload gc` deletes remote workspaces that are unused for 30 days (D-014).

## Constraints

- Follow the architecture docs: [architecture](../docs/architecture.md), [sync](../docs/sync.md), [environment](../docs/environment.md), [transport](../docs/transport.md), [target sync](../docs/target-sync.md).
- `offload-core` has no I/O. All process calls live in `cargo-offload`.
- No argument goes into the remote script text without quoting by the core crate.
- The exit code of Cargo, and of a locally run binary, passes through unchanged.
- The tool never changes the refs, the index, or the object store of the user repository.
- The tool never adds `--target` by itself.
- Agree each new limit with the user before it goes into code. Agreed so far: D-013, D-014, D-024, D-027, D-028, D-029. Still open: rustup download timeouts.
- Tests need no network and no remote host. Shell tests run the generated script locally with `sh` in a temporary folder.
- Before each commit, run `dlint --staged` and fix each rule finding in the cleanroom code under `crates/` (D-018). The old code is exempt. Subagents run `dlint --diff` before they hand off and report its output.
- Keep the old root package working until the cutover slice.

## Non-Goals

- Remote run, port forwarding, and a generic `exec` command (D-008).
- rustc interception (D-002).
- Pulling the mbx cache of the remote host to the local machine.
- A background sync watcher.
- macOS binaries from a Linux host (D-006).
- Cross-system use in version 1 (D-025).
- A user configuration file for hosts. Version 1 uses `--host` and `CARGO_OFFLOAD_HOST`.

## Relevant Context

- Old implementation: `src/main.rs`, `src/offload.rs`, `src/cli.rs`, `src/args.rs`, `src/toolchain.rs`.
- `flake.nix`: rust-overlay toolchain from `rust-toolchain.toml`. The package wraps the binary with `rsync` and `openssh`.
- Prototypes of 2026-11-27, recorded in the docs: git snapshot and thin pack, `nix develop` with a store derivation, `nix eval` for another system, rsync delta sizes.
- mbx 1.31.0 on the development machine. mbx stops caching when another rustc wrapper is set.

## Slice Plan

- [x] Slice 1: Prove the open protocol assumptions on a real remote host
  Goal: Remove the `[INFERENCE]` items before product code depends on them.
  Acceptance: A written result in the owning docs for each item: (a) a client that stops closes the standard input of an SSH call without a TTY, and the remote script can stop the Cargo process group; (b) `-A` works on a multiplexed connection; (c) a thin pack against a commit without a shared history sends only new objects; (d) `nix copy --derivation --to ssh-ng://` and `nix develop <drv> --profile` work on the remote host, through `NIX_SSHOPTS` with the shared connection; (e) two remote workspaces of the same commit get mbx cache hits; (f) a portable lock primitive for Linux and macOS remote hosts; (g) one fixed SSH command line that starts the script under any login shell, including fish, and leaves the pack bytes on standard input exactly after the script; (h) `git index-pack --stdin` stops at the end of the pack while standard input stays open; (i) a remote Nix-mode build with the mirrored crate path, synced into a local `target/`, is 100% `Fresh` for local Cargo; (j) the same with mbx on both sides, including file modes, a later local edit and build, and the check lanes of mbx; (k) the snapshot-time rule for file times keeps local Cargo `Fresh` and rebuilds only after later local edits, and its cost for the rsync quick check; (l) the minimal set of target paths to sync, with the bytes of the first and of an incremental transfer. Throwaway scripts stay outside the repository.
  Verification: The commands and their outputs, recorded in `docs/transport.md`, `docs/sync.md`, `docs/environment.md`, and `docs/target-sync.md`.
  Depends on: none
  Parallel: no - design slice; it runs first and alone.

- [x] Slice 2: Workspace skeleton and core crate
  Goal: Add `crates/offload-core` and `crates/cargo-offload` next to the old root package.
  Acceptance: The root `Cargo.toml` becomes a workspace with members `crates/*`, and the old package still builds. `cargo-offload` parses `cargo offload <args>`, `--host`, and `CARGO_OFFLOAD_HOST` with clap derive. `offload-core` has the argument quoting for the remote script and the workspace key derivation, with unit tests. `rust-toolchain.toml` pins the latest stable release with `clippy` and `rust-src`.
  Verification: `nix develop -c cargo nextest run -p offload-core`; `nix develop -c cargo build -p cargo-offload`.
  Depends on: Slice 1
  Parallel: no - all later slices build on it.

- [x] Slice 3: SSH session, remote script runner, and status line
  Goal: Run one generated script on the remote host over the shared connection.
  Acceptance: The tool owns one `ControlMaster` for each host, opened with `ForwardAgent=yes`, with `ControlPersist` 60 minutes (D-013), `ConnectTimeout=30` (D-029), and `ServerAliveInterval=15`, `ServerAliveCountMax=4` (D-028); it checks for a running master with `ssh -O check` and opens one with `-fN` when needed. Every `ssh` call puts `--` before the host (D-030). The client creates a random `ClientId` once and stores it in its local state folder. The core crate generates the script and its bootstrap stream (`docs/transport.md`: Bootstrap, Workspace lock, Terminal) and parses the status line (`ready`, `stale tree`, `stale env`, `missing rustup`). The exit code passes through. Color and progress environment come from the local terminal. The stdin watcher stops the remote process group at end of file, and the heartbeat watchdog stops it after 60 s without a heartbeat line; the client writes a heartbeat every 15 s after `ready` (D-027). The binary keeps its placeholder for Cargo commands until a remote workspace exists.
  Verification: Core unit tests for the script text, the bootstrap stream, and status parsing. Shell tests run the generated script locally with `sh` in a temporary folder: streamed output, exit code 101, and the stdin watcher. The watchdog test uses no real time: the core generates the watchdog with an injectable tick command (production: `sleep 15`), and the test drives the ticks through a FIFO and asserts the stop after the fourth tick without a heartbeat. A manual run against `hetzner` with a throwaway driver outside the repository: streamed output, exit code 101, Ctrl-C stops the remote child, and a frozen master (SIGSTOP) leads to a stopped remote child within the watchdog time.
  Depends on: Slice 2
  Parallel: no - Track A and Track B both need the runner.

- [x] Slice 4 (Track A): Git snapshot and thin pack sync
  Goal: Sync the working tree as described in `docs/sync.md`.
  Acceptance: The snapshot uses one tool object folder in the common git dir (`git rev-parse --git-common-dir`), shared by all worktrees, and one tool index for each worktree. The record of confirmed snapshots is shared by all worktrees of the repository. The user repository stays unchanged. The remote host keeps one bare repository for each repository and one work tree, index, and ref for each worktree (D-019). The pack uses a helper commit with one parent for each confirmed snapshot of the repository, so changed files go as deltas. The pack goes on the standard input of the Cargo call. The remote script applies it with `git read-tree --reset -u` and the index of the worktree, under the workspace lock, and never with `git reset --hard`. It then runs `git gc --auto` in the shared repository. `stale tree` causes one full pack and one repeat. A second `stale tree` is an error. The LFS filter is off for the snapshot. Each call updates `last-use`.
  Verification: Shell tests with a local `sh` remote in temporary folders: an unchanged file keeps its file time; a deleted file is removed; a missing base gives `stale tree`, then success; the first sync of a second worktree sends only the objects that differ from the first worktree; two worktrees sync at the same time without a failure; after a snapshot with staged, unstaged, renamed, deleted, and untracked changes, the refs, the index, and the object store of the user repository are unchanged (compare `git for-each-ref`, `git ls-files -s`, and the object folder before and after).
  Depends on: Slice 3
  Parallel: yes - touches only the sync modules; Track B touches only the environment modules.

- [x] Slice 5 (Track C): Submodules and path dependencies outside the repository
  Goal: Sync inputs that the plain snapshot does not contain.
  Acceptance: Submodule content reaches the remote work tree. Path dependencies outside the repository, found with `cargo metadata`, reach the remote host with the same relative layout. The snapshot takes the raw file content with no git attributes applied, so no clean filter (for example git-crypt) and no line-ending conversion changes what the remote host builds.
  Verification: Shell tests with a fixture repository that has one submodule and one outside path dependency.
  Depends on: Slice 12d
  Parallel: yes - touches only the sync modules; Slice 7 touches only the environment modules.

- [x] Slice 6 (Track B): Nix mode
  Goal: Run Cargo in the project dev shell on the remote host, as described in `docs/environment.md`.
  Acceptance: The remote system is detected once and cached for each host. The client finds `devShells.<remote system>.default.drvPath` locally with `nix path-info --derivation`. It starts the call with the last known path and checks it in parallel; on a different path it closes the call and repeats it with the new path, and it starts the target sync only after the check (D-021). The script keeps one profile for each derivation on the host, shared by all workspaces, under a lock for each derivation (D-019). It enters that profile, realises it from the derivation, or answers `stale env`. On `stale env`, the client runs `nix copy --derivation` over the shared connection and repeats once. `+toolchain` is refused in Nix mode.
  Verification: Core tests for the environment step of the script. A manual run against the test host: the first call realises the profile, the second call enters it without evaluation on the remote host.
  Depends on: Slice 3
  Parallel: yes - touches only the environment modules.

- [x] Slice 7 (Track D): Plain mode with the rustup prompt
  Goal: Run Cargo through rustup when the project has no flake.
  Acceptance: The script uses `rustup` from the remote `PATH`. Without it, the script answers `missing rustup`. The client asks `[y/N]` with no as the default (D-012). On yes, the repeated call installs rustup into `~/.cache/cargo-offload/rustup`; the download of `rustup-init` has a connect timeout of 30 s, stops after 60 s without progress, and has no total limit (D-049). Without an interactive terminal, the tool stops with an error that tells the user to run the command interactively. The rustup installation publishes its phase to the dashboard (D-042).
  Verification: Core tests for the script step and the prompt decision. A shell test with a local `sh` remote and no `rustup` on `PATH` gives `missing rustup`.
  Depends on: Slice 12d
  Parallel: yes - touches only the environment modules; Slice 5 touches only the sync modules.

- [x] Slice 8: End-to-end Cargo command (join gate)
  Goal: `cargo offload <cargo args>` runs Cargo in the remote work tree in Nix mode and returns its output and exit code.
  Acceptance: The binary drops its placeholder for Cargo commands. The client resolves the git dirs and the worktree, derives the repository and worktree keys from the `ClientId`, takes the snapshot, finds the dev shell derivation with the parallel check of D-021, and runs the script through the runner with the pack and the environment step, in the remote layout of `docs/architecture.md`. It repairs `stale tree` with a full pack and `stale env` with `nix copy --derivation`, one repeat each, and records the confirmed snapshot and derivation only after `ready`. When `write-tree` or `pack-objects` fails because `git gc` of the user removed an object that the tool index names, the client resets the tool index and the confirmed record of the host and sends one full pack. A project without `flake.nix` stops with a clear error until plain mode exists. `gc` and `doctor` keep a clear error until their slice.
  Verification: Shell tests end to end with the local `sh` transport. A manual run against `hetzner` in this repository: `cargo offload test` runs the tests remotely and passes the exit code through; a second run after a one-line edit sends a small pack; an edit of `flake.nix` that changes the dev shell restarts the call with the new derivation.
  Depends on: Slice 4, Slice 6
  Parallel: no - join gate of Track A and Track B.

- [x] Slice 8b: Dev shell build in parallel with the source upload
  Goal: A new dev shell builds on the remote host while the sources upload, with short phase lines (D-034).
  Acceptance: After `stale env` and `nix copy --derivation`, the repeated call starts the dev shell build in the background under the dev shell lock before the pack read, and the after-pack step waits for it and fails the call with the build's exit code when the build fails. A call that finds the profile starts nothing. The remote script prints phase lines on standard error: that the dev shell builds on this host while the sources upload (the first time for this dev shell), and that it is ready, with the elapsed time. The client prints one line when it sends the recipe. No Nix log format is parsed. The background build closes descriptors 8 and 9 and stops when the call stops before `ready`.
  Verification: Shell tests with the local `sh` transport and a fake `nix` that blocks on a FIFO: the pack is read while the build still runs; Cargo starts only after both; a failing build fails the call; two calls build once; the phase lines appear on standard error and the status line stays first on standard output. Manual on `hetzner` with a scratch flake project whose dev shell is new to the host: the phase lines, and a total time close to the longer one of the upload and the build.
  Depends on: Slice 8
  Parallel: no - changes the Nix steps and the remote script that the next slices use.

- [x] Slice 9: Same paths
  Goal: The remote Cargo sees the local `CARGO_HOME` path and the local worktree path, as described in `docs/target-sync.md` (D-026).
  Acceptance: The client sends both absolute paths. On Linux with unprivileged user namespaces, the script runs Cargo in a mount namespace with a `tmpfs` root and `pivot_root`, with `~/.cache/cargo-offload/cargo-home` at the local `CARGO_HOME` path and the remote work tree at the local worktree path. It never writes to the real filesystem at those paths. Otherwise it sets `CARGO_HOME` to the local path when the remote user can use it, without mirroring the work tree. Otherwise it runs Cargo with its normal `CARGO_HOME`, and the client prints one warning for each host that names the reason. Any failed namespace step selects the next method; an exit trap removes temporary folders. The script keeps one `EXIT` trap: the script builder owns it and runs the cleanup commands that steps register (today the dev shell build job of the Nix steps), because a shell keeps only one `EXIT` trap. The core crate selects the method from facts that the script reports.
  Verification: Core tests for the method selection. Manual calls against `hetzner` for a worktree under `/home`, one under `/tmp`, and a path with a missing top-level folder: inside the namespace, `pwd` and `CARGO_HOME` show the local paths, and the real filesystem of the host is unchanged.
  Depends on: Slice 8b
  Parallel: no - extends the end-to-end command.

- [x] Slice 10: Target sync and local run
  Goal: Local Cargo treats the remote build as its own, as described in `docs/target-sync.md` (D-015).
  Acceptance: After every remote Cargo command, also a failed one, the client syncs the remote target state into the local `target/` with rsync delta, compression, and `-H`, under the local Cargo build lock, with the path set and the timestamp rule of `docs/target-sync.md`. `cargo offload run` runs `cargo build` remotely, syncs, and runs `cargo run` locally with the same arguments. The exit codes of Cargo and of the program pass through.
  Verification: A manual run against `hetzner`: after `cargo offload build`, a local `cargo build -v` reports only `Fresh` units; after a local edit, only the edited crate and its dependents rebuild; `cargo offload run` starts the program without a local compile.
  Depends on: Slice 9
  Parallel: no - depends on the same paths.

- [x] Slice 10c: Local `Fresh` in real projects
  Goal: After a sync, local Cargo keeps the units of real projects, not only of a small scratch project.
  Acceptance: (1) All files of a unit that a call wrote get T, not only its fingerprint files: in the 1.100 layout `build/<pkg>/<hash>/**`, in the old layout all files with that hash (D-039 amendment), so files that a build script generates in `OUT_DIR` and `run/stdout` stay `Fresh`. (2) In the namespace, the script sets `MBX_SHARE_OUT_DIR=0`, so `OUT_DIR` stays in the synced target (D-044). (3) The remote target folder is a plain folder in the tool workspace, never an mbx-managed target, so the mbx collection on the remote host cannot remove it (D-045). (4) After a sync, the client compares the environment values that the synced build-script fingerprints track (`rerun-if-env-changed`) with its own environment and prints one line for each differing variable; `doctor` shows the same check later (D-046).
  Verification: Tests for each part. A manual run on `hetzner`: a scratch project whose build script generates an included `OUT_DIR` file stays `Fresh` locally; the dlint repository (after the user removed the global variables of D-046) stays `Fresh` locally except the units of Slice 10d; a differing tracked variable prints its line.
  Depends on: Slice 10
  Parallel: no - changes the target sync that the next slices extend.

- [x] Slice 10d: The remote host works in the local file times
  Goal: Units whose fingerprint holds the newest source file time (doc units, build-script runs without `rerun-if` lines) stay `Fresh` locally after a sync (D-043).
  Acceptance: The snapshot carries the local file times in nanoseconds for each new or changed file; the client reads the time before the content, so a race can only cause a rebuild. The remote work tree gets these times. It has a `.git` file that points to a per-worktree git folder with the tool index, so remote Cargo lists the package files as local Cargo does, ties included. After the remote Cargo call, and for an interrupted call at the start of the next one, all files of the units that a call wrote get T on the remote host too, through the call markers. The docs describe that build scripts that call git see the helper commit.
  Verification: Tests of the time transfer and of the `.git` file. A manual run on `hetzner`: a scratch project with a `build.rs` without `rerun-if` lines, and `cargo doc`, stays `Fresh` locally; an edit made during an earlier remote build is not missed by the remote Cargo; the dlint repository stays `Fresh` locally after `cargo offload build --release -p dlint`.
  Depends on: Slice 10c
  Parallel: no - changes the sync and the target sync that the next slices extend.

- [x] Slice 10e: The remote host follows the local mbx check lane
  Goal: A local `cargo check` or `cargo clippy` after a remote one stays `Fresh` when the local target is mbx-managed.
  Acceptance: mbx puts `check` and `clippy` into the lane `<workspace root>/target/check` when it places the target, lanes are on, no target folder or build folder is set, and the arguments name no `--target-dir` (mbx 1.31.0, `check_lane` in `cli/cargo.rs`). The client finds out whether local mbx would use the lane for this command, and then the remote call uses `--target-dir <target>/check` and the sync follows it. Without local mbx, nothing changes. Decide whether `.mbx-launcher-root` and `.mbx-build-script-shims/` still sync, now that the remote target is a plain folder (D-045).
  Verification: A manual run on `hetzner` with an mbx-managed local target: `cargo offload clippy`, then a local `cargo clippy -v` reports only `Fresh`.
  Depends on: Slice 10d
  Parallel: no - changes the target sync that the next slices extend.

- [x] Slice 11: Shared target content across worktrees
  Goal: A second worktree of the same repository downloads only the target content that no local worktree has (D-019).
  Acceptance: The remote script lists the target files to sync with their size and content hash, from a hash cache keyed by inode, size, and file time. The client keeps a local index of the files that earlier syncs wrote into each worktree, with their hashes. Files with a known hash are copied locally from a sibling worktree after a size and time check, with a reflink where the filesystem supports it and never with a hard link. rsync transfers only the remaining files, with delta and compression. Parallel syncs of different worktrees do not corrupt the index. The local copy publishes its phase and bytes to the dashboard (D-042).
  Verification: A manual run against `hetzner` with two local worktrees: the first sync of the second worktree transfers only the differing files, and local Cargo is `Fresh` in both worktrees. Core tests for the manifest parsing and the copy decision.
  Depends on: Slice 5, Slice 7
  Parallel: no - join gate of Track C and Track D; extends the target sync.

- [x] Slice 12: `gc`, `doctor`, `skill`, and the free-space floor
  Goal: Remote housekeeping, diagnosis, and a usage guide for coding agents.
  Acceptance: `cargo offload gc` lists and deletes remote workspaces with `last-use` older than 30 days (D-014). It deletes environment profiles that no workspace used for 30 days, and prunes the objects of each shared repository that no remaining worktree ref reaches. Syncs take the repository lock shared and pruning takes it exclusive, so pruning never runs during a sync; the shared mode needs a portable primitive (macOS `lockf -s` means silent, not shared). Free-space floor (D-048): after each Cargo call, the remote host starts a detached background check; while the free space of the disk is below the floor (10 % of the capacity, at least 5 GiB, at most 50 GiB), it deletes whole target folders of other workspaces of the same user, least recently used first; it never deletes the target of the current call or of a workspace whose lock is held; when it cannot reach the floor, the next call prints one warning line. `cargo offload gc` applies the same rule at once. The remote script also runs its cleanup on TERM, INT, and HUP, so a shell such as dash that skips the EXIT trap on a signal leaves no `/var/tmp/cargo-offload.*` folder behind (D-038). `cargo offload doctor` checks the connection, the remote system, git, rsync, and Nix or rustup, and names each missing tool. It reports the path method of the host and the free space. It warns when the agent that remote Cargo sees differs from the forwarded agent (D-022), when the path method is not the namespace while the dev shell uses mbx and the local `target/` is not mbx-managed (D-026), and when a plain-mode project builds programs whose loader the local machine does not have, as on NixOS without `programs.nix-ld` (D-054). `cargo offload skill` prints the agent guide of D-036 from one embedded Markdown file: front matter with name and description, when to use the tool, the commands, exit codes, phase lines, what syncs and what does not, the limits, and fixes for common problems.
  Verification: Shell tests with a local `sh` remote and workspaces with set file times. A manual `doctor` against the test host. A test that `cargo offload skill` prints the embedded text with its front matter.
  Depends on: Slice 11
  Parallel: no - small slice at the end of the chain.

- [x] Slice 12b: Dashboard (`cargo offload tui`)
  Goal: A full-screen terminal view of all running calls of this machine (D-042).
  Acceptance: Every call publishes its state to a file in `$XDG_RUNTIME_DIR/cargo-offload/`, at most every 250 ms (D-050): project, host, command, phase (snapshot, dev shell, upload, build, target sync), bytes and speed of the source upload and of the target sync, and its last 1000 lines of Cargo output. At the end, the call marks its file as finished with its exit code; the dashboard shows a finished call for 10 minutes and then removes its file, and it removes the files of dead processes. `cargo offload tui` redraws every 250 ms, lists the running and recently finished calls with their state, progress bars, and speeds, shows a summary line with the total upload and download speed of all calls, and shows the Cargo output of the selected call. The layout and the keys follow `mbx tui`, so that both tools feel the same; study it before the design. `cargo offload tui` with no terminal prints one line and exits non-zero. The plain output, exit codes, and Ctrl-C of each call are unchanged. `tui` is a reserved name like `gc`, `doctor`, and `skill`. `docs/architecture.md` describes the dashboard; the README describes it at the cutover. The phase list is open for the phases that later slices add.
  Verification: Unit tests of the published state and of the view state from a recorded event sequence (no terminal). A test that two calls publish two files and that a dead call's file is ignored. A manual run with two parallel calls against the test host, with a capture shown to the user before the commit.
  Depends on: Slice 10e
  Parallel: no - touches the output path of every command.

- [x] Slice 12c: Dashboard design
  Goal: The dashboard gets its own look, as the user chose from a mockup (D-052).
  Acceptance: Keys stay as in `mbx tui`. The look follows kvim (D-052 amendment): no boxed or rounded containers, thin straight separator lines, a tinted header bar and a tinted status bar with the key hints, the selected call as a highlighted line, kvim's palette. Each running call is a block: project, command, host, elapsed time; a phase stepper (done phases marked, the current phase highlighted, later phases dim); the current Cargo line and the count of `Compiling` lines; during the upload and the target sync a progress bar with bytes, speed, and the time left when the total is known. The header shows the total upload and download speed with curves over the last 5 minutes. Finished calls are one line each with ✓ or ✗, the command, the time, and the exit code. The selected call's output stays below and follows the newest line; scrolling up pauses that, End resumes it, and a newly selected call starts at the newest line. The layout adapts to narrow terminals.
  Verification: Rendering tests with ratatui's TestBackend for running, finished, narrow, and empty states; tests of the speed history and the crate count. A capture of two parallel calls in a real terminal, with colors, shown to the user before the commit.
  Depends on: Slice 12b
  Parallel: no - changes the dashboard that the next slices publish to.

- [x] Slice 12d: Colored and live output
  Goal: The dashboard shows Cargo's colors and its live progress bar for every call, also for calls of agents (D-052 amendment).
  Acceptance: Remote Cargo always runs with colors and its progress bar (`CARGO_TERM_COLOR=always`, `CARGO_TERM_PROGRESS_WHEN=always`, a progress width taken from the local terminal or a fixed display width without one). The dashboard copy keeps the colors and replaces the progress line in place; the crate count uses Cargo's `n/total` when the progress line gives it. When the local stdout or stderr is a terminal, the call passes the bytes through unchanged. When it is not a terminal, the client removes color codes and progress lines, so the plain output equals the output of Cargo without colors and progress. The exit code and Ctrl-C do not change.
  Verification: Tests of the removal with recorded colored Cargo and rustc output, including a progress line, a warning, and an error: the result equals the plain output of the same build. A capture of the dashboard with colored output and a moving progress line, shown to the user before the commit.
  Depends on: Slice 12c
  Parallel: no - changes the output path of every call.

- [x] Slice 13: Cutover
  Goal: Replace the old tool.
  Acceptance: The old root package and `src/` are removed. The root `Cargo.toml` is a virtual workspace. The flake package builds `cargo-offload` and wraps it with `git`, `rsync`, and `openssh`. The README describes the new tool, its remote requirements, and its commands.
  Verification: `nix build`; `nix develop -c cargo nextest run --workspace`.
  Depends on: Slice 12
  Parallel: no - removes the old code.

- [ ] Slice 14: Closeout and cleanup
  Goal: Release-grade verification and record reconciliation.
  Acceptance: The main agent reviews the full cumulative diff against this plan. The `test-cleanup` skill runs. The files that the plan changed are scanned for implicit state machines, as `rust-style` defines. `docs/` and `docs/decisions.md` match the final implementation. `AGENTS.md` matches the final layout, commands, and dlint rule. The text of `cargo offload skill` matches the final behavior. No test leaves a process behind when nextest kills it at its 60 s limit: two stand-in Cargo processes of `the_copy_waits_for_local_cargo_in_cargo_lock_order` waited on a FIFO for 21 hours after guard-proof runs; tests that start shell helpers kill their process group on drop. The remote workspace migration of the file-time slice (`ws/<wk>/index` moved into `ws/<wk>/git/index`, and the `stale times` repair for a workspace without the version marker) is removed, because no migration is kept before the release (D-052 amendment), unless it also serves a case that is not a migration. An end-to-end run against the test host covers check, clippy, test, nextest, doc, build, and run, and for each, a local `cargo … -v` afterwards reports only `Fresh`, in this setup matrix: a Nix flake with mbx in the dev shell and an mbx-managed local target; a Nix flake without mbx and a plain local target; a plain project without Nix (rustup) with and without local mbx; a repository with a submodule and a path dependency outside it; two worktrees of one repository; the namespace path method and a forced fallback (direct). The dashboard shows each call. Release gate: before the release, decide with the user the compatibility rule for the formats that outlive one binary (the dashboard state file, the local state records, the remote workspace layout and its version marker), because after the release a format change without a rule hides or breaks the data of an older version (D-052 amendment).
  Verification: `nix build`; `nix develop -c cargo clippy --all-targets --all-features --workspace -- -D warnings -D clippy::all`; `nix develop -c cargo nextest run --workspace`; `nix develop -c cargo test --doc --workspace`; the end-to-end run.
  Depends on: Slice 13
  Parallel: no - final slice.

## Risks And Questions

- The test host is `hetzner` (alias in the SSH configuration of the user): Arch Linux, x86_64, 32 cores, Nix 2.35.6 with flakes, git, rsync, flock, no mbx. Its login shell is fish. No macOS machine is available (D-025).
- Ubuntu 24.04 and later restrict unprivileged user namespaces by default. On such hosts, the path method falls back, and local Cargo can rebuild (D-026). Tested by simulation on `hetzner`: blocked `unshare` and blocked `mount` both select the fallback with a clear reason.
- The fish start-up on `hetzner` replaces the forwarded agent, so remote Cargo uses the keys of the host (D-022).
- An extra SSH connection beyond 10 sessions can ask for a smartcard PIN or a touch (D-023).
- One of six `cargo offload clippy` runs without changes on `hetzner` took 5.6 s instead of about 0.5 s; the local evaluation took 0.14 s. Watch for it during the target sync slice, with timing points around the call if it recurs.
- The first call of a `/home` worktree in namespace mode took 130 s on `hetzner`. Cause found in the target sync slice: mbx on `hetzner` has one machine-wide scheduler, and the compile waited behind the builds of other projects.
- The `tmpfs` root with `pivot_root` was tested for one path outside `/home` without a mirrored `CARGO_HOME`. Slice 9 tests the full layout.

## Handoff Notes

- Order (user decision, 2026-11-27): the Nix path first, so that the full flow is testable early. `cargo offload test` works after Slice 8; local continuation works after Slice 10.
- Track A (sync): Slice 4. Track B (environment): Slice 6. Both start after Slice 3 is merged and verified.
- Join gate: Slice 8 starts after Tracks A and B are merged into the integration branch and pass verification. Slices 9 and 10 follow.
- Track C (sync): Slice 5. Track D (environment): Slice 7. Both start after Slice 10. Slice 11 is their join gate.
- All other slices run one at a time, in order.
- Every limit value in code cites its ledger ID. Ask the user before any limit that has no ledger entry.
- The main agent runs `dlint --staged` after staging each slice and before the commit (D-018). Only findings in `crates/` block a commit; the old root package is exempt and the cutover slice removes it.

## Open Items / Follow-ups

- `cargo offload run-remote`: build on the remote host and run the program there, with output and input through the local terminal and optional port forwarding (as `-L` of the old `offload`); a generic `exec` command (D-008 amendment). When `run` cannot start the program locally because the systems differ, its error names `run-remote` with the same arguments.
- A user configuration file with named hosts.
- rust-analyzer integration: `cargo offload check --message-format=json` as the check command. With the same paths of D-026, the diagnostics need no path rewrite.
- macOS clients (D-025 amendments): with a remote Mac, the same system, for local binaries and `run`; with a Linux host for `check`, `clippy`, `test`, `nextest`, and `run-remote`, without a target sync. Gate: a macOS client to test on, and for a remote Mac a remote script without Linux namespaces.
- A first path method that uses `profile.trim-paths` when a project turns it on and Cargo removes absolute paths from fingerprints (rust-lang/cargo#17556).
- An include list for ignored files that a build needs.
- Opt-in push of the local dev shell closure for fast upload links (D-035).
- The dashboard for all calls on a remote host, also from other machines, through the workspace heartbeats (D-042).
- Keep the sharing of build-script output (`OUT_DIR`) across checkouts on the remote host, which D-044 turns off for calls of the tool.
- Take the ideas of mbx that fit the use case of the tool, for example sharing build content between workspaces on the remote host, without depending on mbx in the dev shell and without full vertical integration (D-045).
- Think through build hosts with several users: a size budget for the targets, a system configuration file, and how users share the disk (D-048 keeps only the free-space floor).
