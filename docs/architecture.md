# Architecture

## Overview

cargo-offload compiles a Rust workspace on a remote host over SSH. Local Cargo then treats a synced remote build as its own build (D-015).

This document describes the design of the tool. It replaced an older tool in a cleanroom rewrite (D-001).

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
5. For a command with target sync, copy the remote target state into the local `target/` as rsync deltas (D-015). A remote-only command skips this step by default (D-060).
6. For `run`, run `cargo run` locally. Local Cargo finds every unit fresh.

Build scripts, proc macros, linking, and tests run on the remote host. The local machine does not intercept rustc.

## Crate layout

The repository is a Cargo workspace with all crates under `crates/`.

| Crate | Owns | I/O |
|---|---|---|
| `offload-core` | Remote script generation, argument quoting, the status-line protocol, workspace keys, selection of the path method, selection of the target folders to sync, the call state of the dashboard and its file format | None |
| `cargo-offload` | The binary: clap command line, SSH, git, Nix, and rsync processes, local state files, the dashboard | All |

The core crate is pure. Its unit tests need no network and no remote host. The tests of the shell crate run the generated remote script locally with `sh` in a temporary folder.

Each commit passes `dlint --staged` (D-018). Its rules limit file length, directory width, and inline test modules, so unit tests live in sibling `<module>_tests.rs` files.

## Command surface

Version 1 compiles remotely and continues locally (D-007, D-015).

| Command | Effect |
|---|---|
| `cargo offload <cargo subcommand> [args]` | Runs the Cargo subcommand on the remote host and streams its output. `check`, `clippy`, `test`, `nextest`, and `bench` leave the target on the host by default (D-060). `--sync-target` downloads it; `build`, `run`, and `doc` download it by default. Returns the exit code of Cargo unless target finalization fails (exit 74). |
| `cargo offload run [args] [-- program args]` | Runs `cargo build` on the remote host, syncs the target state, checks that this machine has the ELF interpreter of the program (D-054, see [Plain mode on NixOS clients](environment.md#plain-mode-on-nixos-clients)), and runs `cargo run` locally. |
| `cargo offload gc [--dry-run]` | Deletes remote workspaces and dev shell profiles that are unused for 30 days (D-014), prunes the remote repositories, and applies the free-space floor (D-048). Prints each deletion and the freed size; `--dry-run` only lists. See [Housekeeping](#housekeeping). |
| `cargo offload doctor` | Checks this machine, the SSH connection, and the remote host, and prints one line for each check with a mark and a fix hint. See [Doctor](#doctor). |
| `cargo offload skill` | Prints a usage guide for coding agents in skill format (D-036): one Markdown file with front matter, `crates/cargo-offload/src/skill.md`, embedded in the binary. It needs no host. |
| `cargo offload tui` | Shows the running and recently finished calls of this machine in a full-screen view (D-042). See [Dashboard](#dashboard). |

`gc`, `doctor`, `skill`, and `tui` are reserved names. All other subcommands go to Cargo unchanged.

The host comes from `--host` or from the `CARGO_OFFLOAD_HOST` variable. Both accept the forms of `ssh`, including `ssh://user@host:port` in both modes and `~/.ssh/config` host aliases; an alias can set `Port`. For `nix copy`, Nix mode changes an `ssh://` destination to `ssh-ng://`.

- Cargo runs in the remote work tree, in the same folder relative to the worktree as the current local folder. A local folder that holds no tracked file is created in the remote work tree.
- When `ssh` exits with 255, the connection failed or broke, or the remote watchdog stopped the call. The tool then reports a connection error and exits with 255, and does not sync the target.
- When target finalization fails, the tool prints the error after the output of Cargo and exits with 74 (see [Exit code](target-sync.md#exit-code)).

## Doctor

`cargo offload doctor` needs a host, as a Cargo command does. It prints one line for each check on standard output: `ok`, `info`, `warning`, or `error`, the subject, the finding, and after `fix:` a hint. It exits with 1 when a check found an error, else with 0; warnings keep 0. No line prints the value of an environment variable or an agent key.

The checks of this machine: `git`, `rsync` (3.1.3 or later, because the local side receives the target sync with `--modify-window=-1`), `ssh`, and `nix` when the project has a flake.

All facts of the host come from one probe script over the connection of a Cargo call, with agent forwarding (D-011, D-010): `uname -s -m`; the first line of `--version` of `git`, `rsync`, `nix`, `rustup`, the rustup of the tool, `cc`, `curl`, and `wget`, or that the tool is missing; the lock tool; the path method of D-026 with its reason, from the same selection as a call, for the current worktree and the local `CARGO_HOME`, without the outside paths; the size and the free space of the disk of `~/.cache/cargo-offload` from `df -Pk`; the key fingerprints of the agent that remote Cargo sees, from `ssh-add -l`; and the ELF interpreter of `/bin/sh`, read with `od` and `dd`, as the loader of a typical program of the host. The probe selects the path method in a scratch folder `~/.cache/cargo-offload/doctor/<random key>/` with its own work tree, which its single EXIT/HUP/INT/TERM trap removes.

From these facts and the project of the current folder, the client reports:

- The remote system, and that the target stays on the host when it differs from this machine.
- A missing `git`, `rsync`, or lock tool as an error; in Nix mode a missing `nix` as an error; in plain mode a missing `cc` as an error, and a missing rustup as a warning (the call asks to install it, which needs a terminal), or as an error without `curl` and `wget`. Outside a git worktree, Nix and rustup are information.
- The path method; without the namespace, a warning with the reason and a fix.
- The free space against the floor of D-048 as information, and as a warning below the floor.
- The agent (D-022): the fingerprints of the local agent, which the call forwards, compared with those of the agent that remote Cargo sees. Other keys or no keys there give a warning.
- In Nix mode without the namespace: a warning when the dev shell uses mbx (`MBX_TARGET_DIR` is set, or a local profile holds `.mbx-launcher-root`) and the local `target` is no link that `mbx adopt` left (D-026).
- In plain mode, when the systems match: whether this machine provides the loader of the host, with the check of `cargo offload run` (D-054), as a warning when it does not.
- The variables that the build-script fingerprints of the local target folders track and whose value differs here (D-046), one warning for each variable, by name.

## Dashboard

Each Cargo call publishes its state for `cargo offload tui` (D-042). No call has a switch for it, and the plain output, the exit codes, and Ctrl-C of each call stay the same.

The state files live in the runtime folder, the folder of the SSH control sockets: `$XDG_RUNTIME_DIR/cargo-offload/`, else `cargo-offload-<uid>` with mode `0700` in the temporary folder (see [SSH session](transport.md#ssh-session)).

```text
$XDG_RUNTIME_DIR/cargo-offload/
  <hash>                     SSH control socket of a host (%C)
  call-<pid>-<start>.json    state of one call
```

- The process ID and the start time of the process name each file, so a reused process ID is not mistaken for the call. On Linux, the start time is field 22 of `/proc/<pid>/stat`.
- A call writes the file from the moment it knows its worktree: to a temporary file next to it, then a rename, so a reader sees a whole state. It writes at most every 250 ms, and at once at each phase change and at the end (D-050). A writer thread does the writes, so the call never waits for the file. When the folder or a write fails, the call prints one warning line and goes on without the dashboard.
- The file is one JSON object with a format version (4): the process ID and start, the worktree path, the host, the Cargo command words, the start time, the phase, the bytes of its transfer, the last 1000 lines of Cargo output (D-050), the number of output lines before the first kept line, the numbers of `Compiling` and of `Checking` lines of Cargo so far, the `n/total` of Cargo's latest progress line, the bytes that the target sync copied from sibling worktrees, and at the end the exit code and the end time. A reader skips a file of another version. The call counts these lines over its whole output, so the counts stay right after lines leave the kept 1000; the escape sequences of Cargo's colors do not count as text.
- The phases are `snapshot`, `dev shell` (the dev shell recipe goes to the host), `upload` (the script and the pack go to the host, which applies the pack; it ends at `ready`), `build`, and `target sync`. Plain mode adds `rustup` (the client asks before the install, and the host installs rustup) and `toolchain` (the host installs the toolchain of the project); the host announces both with a phase line on standard error before `ready` (see [Remote script](transport.md#remote-script)), and the stepper shows them only while they run, between `upload` and `build`. The target sync adds `local copy` while it copies files from sibling worktrees (D-019, see [Content shared across worktrees](target-sync.md#content-shared-across-worktrees)); the stepper shows it only while it runs, before `target sync`. The list is open: the dashboard shows the name of a phase that it does not know. The repairs `stale tree` and `stale times` publish `snapshot` again.
- The upload counts the pack bytes that the client writes to the standard input of `ssh`; its total is the pack size. The local copy counts the bytes of the files that it copied; its total is the size of the files that it plans to copy, and its bytes move in no direction, so they count for no header speed. The target sync counts the bytes that `rsync --info=progress2` reports (see [What syncs](target-sync.md#what-syncs)): the bytes of the files that rsync updated, before compression, not the bytes on the wire. Its total is unknown; next to its bytes, it shows the bytes that came from sibling worktrees (`12.0 MiB + 120.5 MiB from worktrees`). The speed is the mean since the start of the transfer, so it needs no time window; the download speed of the header is therefore a speed of file bytes.
- The output is what the call receives of Cargo and of the remote script: both streams, with Cargo's colors and its progress bar, which remote Cargo always draws (D-052, see [Terminal](transport.md#terminal)). A carriage return starts the line again, as on a terminal: Cargo ends each drawing of its progress line with a carriage return and erases it with `ESC [ K` before its next message, so the copy holds only the latest drawing, in place. The `n/total` of a drawing (`Building [=====>   ] 61/140: app`) becomes the unit count of the call. The state file keeps at most 4 KiB (4096 bytes) of each line (D-051): the line is cut at a UTF-8 character boundary, the bytes after the cut are dropped until the next newline or carriage return, and the kept part ends with `…`. Only the dashboard copy is cut; the output of the call stays whole.
- The local output of a call gets the colors and the progress bar only on a terminal. Each stream decides for itself: a local standard output or standard error that is a terminal gets the bytes unchanged; one that is no terminal, as for an agent or a script, gets the plain output, which equals the output of the same Cargo call without colors and progress. A streaming filter (`PlainOutput`) removes the escape sequences (control sequences such as the colors and `ESC [ K`, operating system commands such as hyperlinks, and the other escapes) and the text that a carriage return overwrites; a carriage return right before a newline keeps its line. Chunks can split escape sequences and lines. The filter holds back the unfinished line until its end decides whether it stays, at most 4 KiB (4096 bytes, D-053): a longer line goes out at once, and a later carriage return no longer removes it. Cargo's progress line is at most the progress width, so it stays below the bound. The filter also applies to the output of a program or a test that writes escape sequences or carriage returns itself.
- A call of `run` finishes its state with the exit code of the remote part, before the local `cargo run` starts.

`cargo offload tui` reads all state files every 250 ms and redraws (D-050). It removes the file of a running call whose process is gone or whose process ID now has another start time, and the file of a call that finished more than 10 minutes ago (D-050). A state file that it cannot read, of another version or with broken JSON, it ignores, and removes once the process of its name (`call-<pid>-<start>.json`) is gone or has another start time and the file last changed more than 10 minutes ago (by its modification time), so a call of another version stays as long as its own dashboard shows it. Each call also removes such files when it starts, so the folder does not grow while no dashboard runs.

The view has its own look (D-052) in the style and the palette of the kvim editor: no area has a frame, thin straight lines and tinted bars separate them, and the dashboard paints its own background, so it looks the same on dark and light terminals. From top to bottom:

- A header bar with a tinted background: the title, the total upload and download speed of all running calls, each with a curve over the last 5 minutes, and the number of running and finished calls. The dashboard takes one sample of both totals at each read of the state files, every 250 ms, and keeps the samples of the last 5 minutes (D-052), so the curves start when the dashboard starts. Each column of a curve covers a fixed span of the clock, the 5 minutes divided by the width of the curve, counted from the Unix epoch, and shows the mean of the samples in its span, scaled to the highest sample of the window. A completed column therefore keeps its value from one redraw to the next, the curve moves one column to the left when a new span starts, and the column of the current span shows the mean of its samples so far.
- The running calls, the latest start first, each as a block of plain lines: the project (the last folder name of the worktree), the command, the host, and the elapsed time; a phase stepper with the done phases marked (●), the current phase highlighted (◉), and the later phases dim (○); and during the upload and the target sync a progress bar with the bytes, the speed, and the time left at the mean speed when the total is known, else the current line of Cargo (the last output line with visible text, with its colors; during a build, the live `Building [...] n/total` line) and the crate count: the `n/total` of Cargo's latest progress line when one came, else `n crates compiled` for the `Compiling` lines, `n crates checked` for the `Checking` lines, and both when a call has both, as `cargo check` and `cargo clippy` compile build scripts and proc macros. A blank line separates the blocks; a phase that the dashboard does not know shows alone, by its name.
- The finished calls, one line each: ✓ or ✗, the project, the command, the time, and the exit code.
- A thin rule with the project, the command, and the line numbers of the output, then the Cargo output of the selected call, with its colors. The view follows the latest line, as `tail -f` does. `PgUp` holds it: new lines then do not move it, and the rule shows `paused · End to follow`. `End`, or `PgDn` down to the latest page, follows again, and a new selection starts by following. The line numbers count from the start of the call, so a held view keeps its place while lines leave the kept 1000.
- A status bar with a tinted background: the keys, the number of the selected call, and `auto` or `pinned`. In `auto`, the selection follows the call with the latest start, so a new call takes the selection and its output starts by following. `↑`/`↓` pin the selection to the chosen call, so new calls do not move it; `Home` returns to `auto` and selects the newest call at once, and so does a read without the pinned call.

The selected call has a tinted band behind its first line. On a narrow screen, the parts of a line drop from the least to the most important: the host first, then the bytes, the speed, and the bar of a transfer, and the full names of the stepper give way to its symbols; the curves drop before the speeds. Below 50 columns, or when the calls get less than one block of height, each call takes one line. These widths follow from the content of the lines; they are no limits.

The keys follow `mbx tui`: `q`, `Esc`, or Ctrl-C quit, `↑`/`↓` or `k`/`j` select and pin a call, `Home` selects the newest call and follows the newest call from then on, `PgUp`/`PgDn` scroll its output, and `End` follows the latest output. Without a terminal on standard output, `cargo offload tui` prints one line and exits with 1. The terminal returns to its normal state on every exit, also after a panic.

## Remote requirements

The remote host needs almost no setup (D-004).

| Mode | Remote host needs |
|---|---|
| Nix mode | SSH server, git, rsync, Nix with flakes |
| Plain mode | SSH server, git, rsync, a C compiler, and `rustup`. When `rustup` is absent, the tool can install it after a `[y/N]` prompt (D-012); the installation needs `curl` or `wget`, `uname`, and a Linux or macOS host on x86-64 or 64-bit ARM. |

Both modes also need a lock tool (`flock` from util-linux on Linux, see [Workspace lock](transport.md#workspace-lock)) and GNU `find`, whose `-printf` the target report and `gc` use.

The path method of D-026 uses `unshare` from util-linux and unprivileged user namespaces on Linux hosts. Without them, the remote build still runs, and the tool warns that local Cargo will rebuild.

The tool installs no agent and no service. In Nix mode, the toolchain, mbx, and the native libraries come from the project flake.

## Remote layout

All remote state lives under `~/.cache/cargo-offload/`. Shared parts serve all worktrees of a repository, so parallel worktrees never repeat a transfer or a realisation (D-019).

```text
~/.cache/cargo-offload/
  repos/v1/<repository key>/
    repo.git/               bare repository: snapshot objects of all worktrees
    lock                    syncs take it shared, the prune of gc exclusive
  ws/<worktree key>/
    layout-version         remote workspace layout version (1); another version is replaced (D-055)
    git/                    git folder of the work tree: index, HEAD at the snapshot, objects of repo.git through alternates (D-043)
    src/                    work tree; Cargo runs here
      .git                  file that names git/ (D-043)
      target/               plain target folder, never an mbx-managed target (D-045)
    outside/                path dependencies outside the worktree, at their absolute local paths; index in git/outside-index
    calls/                  call markers of the calls since the last finished sync (D-039)
    settled, settled-units  calls whose units have their T, and each such unit with its T (D-043)
    target                  target folder of the last report (D-043)
    version                 the work tree has had the local times of all files (D-043)
    hashes                  content hash cache of the target sync: inode, size, and file time of each file of the target, with its SHA-256 (D-019)
    env -> ../../envs/v1/<derivation hash>/profile
    lock                    serializes calls on this worktree
    root/                   empty mount point of the namespace root (D-026)
    last-use                time of the last call
  envs/v1/<derivation hash>/
    profile                 Nix profile of the dev shell (GC root)
    last-use                time of the last call that used it
    lock                    held by the build of the profile
  floor-lock                held by the free-space floor check
  below-floor-v1            free space and floor of the last check that could not reach the floor (D-048)
  cargo-home/               crate folder at the local CARGO_HOME path (D-026)
  rustup/                   plain-mode rustup of the tool, only after a yes (D-012)
    home/                   RUSTUP_HOME: toolchains, settings, downloads
    cargo/bin/              rustup and its proxies; CARGO_HOME of the installer only
    lock                    held by the installation
  doctor/<random key>/      scratch folder of one `cargo offload doctor` run; its exit trap removes it
```

- The repository key is a hash of a client ID and the absolute local path of the common git dir. All worktrees of a repository share it.
- The worktree key is a hash of the client ID and the absolute local worktree path. Each worktree has its own work tree, index, ref (`refs/offload/<worktree key>`), and lock.
- The client ID is random. The client stores it in its local state folder.
- mbx keeps compiled results in the mbx store of the remote user. All workspaces share them. When two builds start at the same time, dependency units compile once; build scripts and workspace crates can compile twice. Measured on `hetzner` on 2026-11-27: two parallel cold builds of a 43-unit project compiled 47 units, against 43 for one build.
- Cargo runs with two parts of mbx turned off: managed targets (`MBX_TARGET_VIEWS=0`) and the shared `OUT_DIR` (`MBX_SHARE_OUT_DIR=0`). The target folder of a workspace is a plain folder of the work tree, so the collection of mbx, which removes a managed target whose checkout path does not exist, never removes it; the checkout path exists only in the namespace (D-045). The compile cache and the scheduler of mbx stay on. See [Target folder](target-sync.md#target-folder).
- `cargo offload gc` deletes what is unused for 30 days and prunes the repositories, and each Cargo call keeps the free-space floor; see [Housekeeping](#housekeeping). The mbx store keeps its own budget.
- All calls to one host share one SSH connection. Beyond the session limit of the SSH server, `ssh` opens an extra connection (D-023). See [SSH session](transport.md#ssh-session).

### Housekeeping

`cargo offload gc` runs one remote script over a transfer call, which forwards no agent (D-010). It prints one line for each thing that it deletes and the freed size last; `cargo offload gc --dry-run` prints the same list with `would`, takes no lock that waits, and changes no file. The script prints its own lines, and the tool passes them through and exits with the exit code of the script, or with 255 when the connection fails.

1. Workspaces: each `ws/<worktree key>` whose `last-use` is more than 30 days old by the clock of the host (D-014), the least recently used first. A workspace without `last-use` counts from the time of its folder. The script takes the workspace lock without a wait and holds it while it deletes the folder; a workspace whose lock another process holds stays, with a line that says it is in use.
2. Dev shell profiles: each `envs/v1/<derivation hash>` whose `last-use` is more than 30 days old, unless a build holds its lock. Each call that enters a profile updates its `last-use`, so this is a profile that no workspace used for 30 days. The deletion removes the Nix GC root; the Nix garbage collection of the host then frees the store paths.
3. Repositories: for each `repos/v1/<repository key>`, the script takes the repository lock exclusive and so waits for the running syncs (see [Shared and exclusive locks](transport.md#shared-and-exclusive-locks)). It removes the ref `refs/offload/<worktree key>` of each workspace that is gone, then runs `git gc --prune=now`, which removes every object that no remaining worktree ref reaches. The syncs run `git gc --auto` with the two weeks of git (D-024), because a pack stays unreferenced until the ref update of its sync; under the exclusive lock no sync is in flight, so the full prune is safe. A repository without a ref goes whole, except its lock file. The next sync of a worktree whose snapshot went answers `stale tree` and gets a full pack.
4. The free-space floor, as after a Cargo call, with no current workspace (see [Free-space floor](target-sync.md#free-space-floor)). gc waits for a floor check that runs.

Known limit: on a host without `setsid`, the `nohup` fallback leaves the detached floor check in the call's process group, so a signal to that group can reach it. Linux hosts normally provide `setsid`.

The script touches only folders whose name is a key or a derivation hash of the tool, and uses GNU `find -printf`, as the target report does.

gc deletes a workspace or a profile folder with its lock file. A call that waited for that lock in the moment would then hold the lock of a deleted file, and a later call would not wait for it. Each call therefore checks, after it took the workspace lock or the dev shell lock, that the locked file is still the file at its path (`[ "$ws/lock" -ef /dev/fd/9 ]`); if not, it creates the folder again and locks the new file. The loop needs no retry count: gc deletes only a folder unused for 30 days, and the folder that the call creates is new (see [Workspace lock](transport.md#workspace-lock)). A call that enters a profile in the moment that gc deletes it, after the lock, fails once; the next call builds the profile again.

## Local layout

The client keeps its state in `$XDG_STATE_HOME/cargo-offload/`, else `~/.local/state/cargo-offload/`:

```text
~/.local/state/cargo-offload/
  client-id-v1                    random ID of this client
  path-method/<host>              path method that the host reported last (D-026)
  nix-system/<host>               Nix system of the host
  nix-drv/                        last known dev shell derivation of each worktree and remote system (D-021)
  target-sync/<worktree key>      T of the last call whose sync finished (D-039)
  target-folder/<worktree key>    target folder of the last report, relative to the worktree (D-040)
  target-index/<repository key>/
    <worktree key>                files that the syncs left in the worktree, with size, time, and content hash (D-019)
    lock                          held while a sync reads the indexes or updates one
```

- The records and the indexes are written to a temporary file next to them and renamed, so a reader sees a whole file.
- An index that does not parse counts as missing, and the next sync of its worktree writes a new one; no older format migrates. The indexes grow with the files of the local targets: each update of an index drops the entries whose file changed, and the index of a removed worktree goes when a sibling reads it. See [Content shared across worktrees](target-sync.md#content-shared-across-worktrees).
- The git state of the snapshots lives in the git dir of the repository, in `cargo-offload/v1/` (see [Source sync](sync.md)).

## Stored format versions

Every format that outlives one binary carries a version and is replaced, never migrated, when another version appears (D-055). All of these records are caches or identities of caches; replacement loses no user data. Lock files contain no data. Cargo, git, Nix, and rustup own the formats of their own stores; the paths below version the tool's use of those stores.

| Format | Location | Version carrier | Behavior on another version |
|---|---|---|---|
| Dashboard call state | Runtime `call-<pid>-<start>.json` | JSON `"version": 4` | Ignore the file; remove it once its process is gone and it is older than the finished-call visibility. |
| Client identity | `client-id-v1` | Filename `v1` | Ignore the old identity and create a fresh random ID; repository and worktree cache keys therefore change. |
| Last path method | `path-method/<host>` | `cargo-offload path method 1` header | Treat as missing; warn and replace after the next path report. |
| Remote Nix system | `nix-system/<host>` | `cargo-offload nix state 1` header | Treat as missing, query the host, and replace. |
| Last known dev shell derivation | `nix-drv/<worktree key>/<system>` | `cargo-offload nix state 1` header | Treat as missing, evaluate locally, and replace after confirmation. |
| Last finished target sync | `target-sync/<worktree key>` | `cargo-offload target sync 1` header | Treat as no finished sync; replace after the next finished sync. |
| Last reported target folder | `target-folder/<worktree key>` | `cargo-offload target folder 1` header | Treat as missing; replace after the next target report. |
| Local target content index | `target-index/<repository key>/<worktree key>` | `cargo-offload target index 1` header | Discard the index; rebuild it from manifests and replace it during the next sync. |
| Snapshot indexes, source indexes, objects | `<git dir>/cargo-offload/v1/` and `<common git dir>/cargo-offload/v1/` | `v1` path component | Ignore the old tool state and take a fresh full snapshot; git's own object and index formats remain git-managed. |
| Confirmed snapshots | `<common git dir>/cargo-offload/v1/confirmed/<host>.snapshots` | `cargo-offload confirmed snapshots 1` header | Treat another version or a record that does not parse as no confirmations; the next ready call writes a fresh record and sends a full pack. |
| Remote workspace layout, including `git/`, `src/`, `outside/`, `calls/`, `settled`, `settled-units`, `target`, `hashes`, `env`, `heartbeats`, and `last-use` | `ws/<worktree key>/` | `ws/<worktree key>/layout-version` = `1` | Under the workspace lock, delete the whole workspace and create it fresh, answer `stale tree`, and let the next call do a full upload. No file moves or content conversion occurs. |
| Remote file-time state | `ws/<worktree key>/version` | File content `1` | Within the current layout, answer `stale times`; replace the marker and every source time with a full time sync. This is also recovery when a current workspace loses its marker while the client still has a confirmation. |
| Remote shared repository and refs | `repos/v1/<repository key>/repo.git` | `repos/v1/` path component | Ignore the old repository and initialize a fresh bare repository; missing assumptions cause a full pack. |
| Remote dev shell profiles | `envs/v1/<derivation hash>/` | `envs/v1/` path component | Ignore the old profile and realise a fresh profile under its own lock. |
| Free-space floor result | `below-floor-v1` | Filename `v1` | Ignore the old result; the next floor check writes the current result or removes it when the floor holds. |

The old `ws/<worktree key>/index` to `ws/<worktree key>/git/index` move is intentionally absent. A layout replacement removes that old file with the rest of the workspace instead of migrating it.

## Cross-system use

Version 1 supports a Linux client with a Linux host (D-025). macOS clients are a deferred follow-up with a gate: a macOS client to test on. See [Cross-system use](target-sync.md#cross-system-use).

- A macOS client with a remote Mac, the same system, gets local binaries and `run`. The remote script then needs macOS support without Linux namespaces.
- A macOS client with a Linux host gets `check`, `clippy`, `test`, `nextest`, and `cargo offload run-remote` (D-008 amendment). No target syncs, because the local machine cannot use Linux artifacts.
- Nix mode can evaluate the dev shell of another system on the local machine. Evaluation does not build.
- macOS binaries from a Linux host are a non-goal (D-006).

## Future Cargo releases

The tool keeps three parts replaceable, because Cargo can take them over (D-020):

- The path method. Cargo 1.101 stabilises `profile.trim-paths`. A Cargo change planned for 1.102 removes absolute source paths from fingerprints when `trim-paths` is on (rust-lang/cargo#17556). The tool must not turn on `trim-paths` itself, because it changes the binaries.
- The timestamp rule. Cargo work on content-based freshness can replace it.
- The local deduplication across worktrees. The cross-workspace cache goal of Cargo for 2026 can replace parts of it.

## Non-goals

- `cargo offload run-remote` with port forwarding, and a generic `exec` command, in version 1 (D-008). They are a follow-up after version 1. When `run` cannot start the program locally because the systems differ, its error will name `run-remote` with the same arguments.
- rustc interception (D-002).
- Pulling the mbx cache of the remote host to the local machine.
- A background sync watcher. A snapshot without changes costs about 10 ms, so a watcher saves almost nothing.
- macOS binaries from a Linux host (D-006).
