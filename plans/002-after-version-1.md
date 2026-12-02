# After Version 1 of cargo-offload

Status: Draft
Target workflow: undecided

This plan is the backlog after version 1. It collects every follow-up that the cleanroom rewrite ([plan 001](001-cleanroom-rewrite.md)) deferred, with its origin, its gate, and its open questions. It is not approved. Before work starts, the user selects the items, and each selected item gets a design with slices, acceptance criteria, and agreed limits.

## User Requirements

- The user test-drives version 1 first. Findings from the test drive come before the items below.
- Each item below that the user selects becomes a slice plan in this file or in its own numbered plan.

## Constraints

- All decisions in [`docs/decisions.md`](../docs/decisions.md) stay binding. An item that changes a recorded decision supersedes or amends its entry first.
- Every new limit needs the agreement of the user, with a ledger entry.
- Formats that outlive one binary follow D-055: each carries a version, and a binary replaces data of another version and never migrates it.
- Every change keeps local Cargo `Fresh` after a remote call whose target syncs. A lightweight remote-only call deliberately leaves the local target untouched (D-060). The end-to-end matrix of plan 001 (Slice 14), with `--sync-target` where needed, is the regression check for changes to the sync, the paths, or the environment.

## Non-Goals

- macOS binaries from a Linux host (D-006).
- rustc interception (D-002).
- Pulling the mbx cache of the remote host to the local machine.
- A background sync watcher.

## Relevant Context

- State at the end of version 1: `main` at `9701bd7`, the tool installed from `741d048` (same tree). 396 tests and 47 doc tests pass, locally and on `hetzner`.
- The final end-to-end run passed every command in every setup of the matrix, with and without `CI`. The only expected rebuild: a local `cargo clippy` after the direct fallback in plain mode (D-026 amendment).
- Test host: `hetzner`, Arch Linux, x86_64, 32 cores, fish login shell, remote user `ko1N`. Its mbx has one machine-wide scheduler, so builds can queue behind other projects there.
- Architecture: [`docs/architecture.md`](../docs/architecture.md) and the files it links.

## Backlog

Each item names its origin and its gate. The items are not ordered by priority; the user chooses the order.

### Commands

- [ ] **`cargo offload run-remote` with port forwarding** (D-008 with its 2026-12-01 amendment).
  What: build on the remote host and run the program there, with output and input through the local terminal, on every client system. Forward ports between this machine and the remote host while the program runs, as `-L` of the old `offload` did. When `run` cannot start the program locally because the systems differ, its error names `cargo offload run-remote` with the same arguments; the tool never runs on the remote host without being asked.
  Open questions: the syntax of the forward option; a terminal (`ssh -t`) or a pipe, and how a program without a terminal behaves; how Ctrl-C reaches the remote program; whether `run-remote` also syncs the target; the name and shape of a generic `exec` command.
  Gate: none; testable on `hetzner`.

- [ ] **A user configuration file with named hosts.**
  What: a local file that names hosts, so that `--host` or `CARGO_OFFLOAD_HOST` is not needed for each call, for example a default host for each project.
  Open questions: the location and format; the precedence between the file, `CARGO_OFFLOAD_HOST`, and `--host`; whether the file can also hold per-host settings. The file is a stored format (D-055).
  Gate: none.

### Platforms

- [ ] **macOS client with a Linux host** (D-025, 2026-12-01 amendment).
  What: `check`, `clippy`, `test`, `nextest`, and `run-remote` work. No target syncs, because the local machine cannot use Linux artifacts. `run` names `run-remote` (see above).
  Known work: the dashboard reads process start times from `/proc`; local locks, the runtime folder, and the rsync options need macOS variants; Nix mode evaluates the dev shell of the remote system.
  Gate: a macOS client to test on.

- [ ] **macOS client with a remote Mac** (D-025, 2026-11-30 amendment).
  What: the same system on both sides, so the target syncs and `run` works locally.
  Known work: the remote script needs macOS support without Linux namespaces, so it uses the direct path method; macOS `lockf` has no shared mode, and the shared repository lock then uses perl (`docs/transport.md`); the gate of D-025 checks whether a synced `target/<triple>/` stays `Fresh`.
  Gate: a remote Mac to test on.

### Sync and freshness

- [ ] **A path method with `profile.trim-paths`.**
  What: when a project turns on `trim-paths` and Cargo removes absolute paths from fingerprints (rust-lang/cargo#17556, planned for Cargo 1.102), the tool can skip the namespace for that project.
  Constraint: the tool must not turn on `trim-paths` itself, because it changes the binaries (`docs/architecture.md`, Future Cargo releases).
  Gate: a Cargo release with the change.

- [ ] **An include list for ignored files that a build needs.**
  What: today, files that git ignores never reach the host (`docs/sync.md`). A project could name ignored files that the snapshot takes anyway.
  Open questions: where the list lives; how it interacts with secrets such as `.env` (never sent by default).
  Gate: none.

- [ ] **Follow `include =` of Cargo configuration files.**
  What: a `[patch]` path that appears only in an included configuration file is not found as an outside path today (`docs/sync.md`, known limit).
  Gate: none.

- [ ] **Mirrored paths that contain `,` or `:`.**
  What: the overlay mount options cannot hold them today, so the namespace falls back with the reason `mount` (`docs/target-sync.md`, known limit).
  Gate: none.

### Remote host

- [ ] **Opt-in push of the local dev shell closure** (D-035).
  What: for fast upload links, push the local closure instead of letting the host build or download it.
  Gate: the user selects it; the default stays the host building and downloading (D-034).

- [ ] **Share build-script output across checkouts on the remote host** (D-044).
  What: D-044 turns off the `OUT_DIR` sharing of mbx in calls of the tool. Find a way to keep it without breaking the local continuation.
  Gate: none.

- [ ] **Adopt the ideas of mbx that fit the tool** (D-045).
  What: for example, share build content between workspaces on the remote host, without depending on mbx in the dev shell and without full vertical integration.
  Gate: none.

- [ ] **Build hosts with several users** (D-048).
  What: think through a size budget for the targets, a system configuration file, and how users share the disk. D-048 keeps only the free-space floor; D-047 (superseded) holds the earlier design.
  Gate: a shared build host to test on.

- [ ] **Hosts without `setsid`.**
  What: the `nohup` fallback leaves the detached free-space check in the call's process group (`docs/architecture.md`, known limit). Linux hosts normally provide `setsid`; this matters for a macOS host.
  Gate: comes with the remote Mac item.

### Dashboard and editors

- [ ] **A dashboard for all calls on a remote host** (D-042).
  What: also show the calls of other machines on the same host, through the workspace heartbeats.
  Gate: none.

- [ ] **rust-analyzer integration.**
  What: `cargo offload check --message-format=json` as the check command of rust-analyzer. With the same paths of D-026, the diagnostics need no path rewrite.
  Open questions: how the editor finds the host; the cost of one remote call for each save.
  Gate: none.

### Project process

- [ ] **Review D-037 after the test drive.**
  What: D-037 makes the local checks the authority at the commit gate "until the local continuation of the target sync has agreed with them for some slices". Version 1 agreed on every slice since Slice 10, so the user can decide whether the remote checks alone may gate a commit.
  Gate: the user's decision after the test drive.

## Risks And Questions

- The mbx scheduler on `hetzner` is machine-wide. A build can wait behind other projects there; this is not a defect of the tool, but it shows up as slow calls.
- The fish login shell on `hetzner` replaces the forwarded SSH agent (D-022). `doctor` warns about it.
- Ubuntu 24.04 and later restrict unprivileged user namespaces by default, so hosts with Ubuntu fall back to the direct path method (D-026).

## Handoff Notes

- Pick up here after the test drive. First record the findings of the test drive as items above, or as defects.
- For each selected item: run the `planning` workflow, record the decisions, agree the limits, then implement through `agent-orchestration`.
- Keep the remote checks of D-037 during development, and rerun the end-to-end matrix of plan 001 when a change touches the sync, the paths, or the environment.

## Open Items / Follow-ups

- None outside the backlog above.
