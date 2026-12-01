# cargo-offload

`cargo offload` runs a Cargo command of your Rust workspace on a remote host over SSH. Then it copies the build state of the host into your local `target/`. Local Cargo continues from that build: a `cargo build` or `cargo run` after it compiles nothing.

Use it for `build`, `check`, `clippy`, `test`, `nextest`, `doc`, and `run` when a build is too heavy for this machine, or when the host is faster.

```sh
cargo offload --host buildbox build --release
cargo offload --host buildbox nextest run --workspace
cargo offload --host buildbox run -- --config app.toml
```

## How it works

1. The tool takes a git snapshot of your worktree, with your uncommitted changes. It does not change your git index or refs.
2. It sends only the git objects that the host does not have yet.
3. On the host, Cargo runs in the dev shell of your flake (Nix mode), or through rustup with the toolchain of `rust-toolchain.toml` (plain mode).
4. The output of Cargo comes back while it runs. The tool exits with the exit code of Cargo unless the target sync fails (exit 74).
5. The tool copies the remote target state into your local `target/` with rsync.
6. For `run`, local Cargo then runs the program. It finds every unit fresh.

Build scripts, proc macros, linking, and tests run on the host. On Linux hosts, remote Cargo sees your local worktree path and your local `CARGO_HOME` path in a mount namespace. Thus the local fingerprints of Cargo agree with the remote build.

## Install

With Nix, from the flake. The package wraps the binary so that it finds `git`, `rsync`, and `ssh`:

```sh
nix profile install github:patrickjeremic/cargo-offload
```

In a NixOS or Home Manager configuration, add the flake as an input and install its default package:

```nix
# flake.nix
inputs.cargo-offload.url = "github:patrickjeremic/cargo-offload";

# configuration
environment.systemPackages = [
  inputs.cargo-offload.packages.${pkgs.stdenv.hostPlatform.system}.default
];
```

With Cargo:

```sh
cargo install --locked --git https://github.com/patrickjeremic/cargo-offload cargo-offload
```

Cargo finds the binary `cargo-offload` on your `PATH` and runs it as `cargo offload`.

## Requirements

The tool supports a Linux client with a Linux host. Support for macOS (a macOS client with a macOS host) can come later.

This machine needs:

- `git`.
- `rsync` 3.1.3 or later. Each call checks the local version once before the target sync; an older version stops the sync with exit 74 and an error naming the found and required versions.
- The OpenSSH client, with access to the host without a password prompt (an SSH key or an agent).
- Cargo, for the local part of `run` and for your local builds.
- Nix with flakes, for projects with a `flake.nix`. The tool finds the dev shell of the host locally.

The remote host needs almost no setup. The tool installs no service and no agent on it.

| Project | Host needs |
|---|---|
| With `flake.nix` at the top of the worktree (Nix mode) | An SSH server, `git`, `rsync`, `flock` (util-linux), GNU `find`, and Nix with flakes. The toolchain and the native libraries come from the flake. |
| Without a flake (plain mode) | An SSH server, `git`, `rsync`, `flock` (util-linux), GNU `find`, a C compiler, and `rustup`. Without `rustup`, the tool asks `[y/N]` and can install it; the installation needs `curl` or `wget`. |

SHA-1 and SHA-256 repositories are supported. The remote git folders use the object format of the local repository; a SHA-256 repository needs git 2.29 or later on both machines and currently works in plain mode only (see [Limits](#limits)).

For the same paths on the host, the host needs `unshare` from util-linux and unprivileged user namespaces. Without them, the remote build still runs, but local Cargo can build again. `cargo offload doctor` tells you the reason. Ubuntu 24.04 and later restrict unprivileged user namespaces by default.

## Usage

Give the host with `--host` before the Cargo command, or set `CARGO_OFFLOAD_HOST`. Each destination that `ssh` accepts works, also a host alias from `~/.ssh/config`:

```sh
cargo offload --host buildbox clippy --all-targets -- -D warnings
export CARGO_OFFLOAD_HOST=buildbox
cargo offload test
```

Run the command in the folder where you would run Cargo. Remote Cargo starts in the same folder relative to the worktree.

| Command | Effect |
|---|---|
| `cargo offload <cargo subcommand> [args]` | Runs the Cargo command on the host with its arguments unchanged, then syncs the target state into the local `target/`. |
| `cargo offload run [args] [-- program args]` | Builds on the host, syncs, checks that this machine can start the program, then runs `cargo run` locally. |
| `cargo offload tui` | Shows the running and recently finished calls of this machine in a full-screen dashboard. |
| `cargo offload gc [--dry-run]` | Deletes the remote workspaces and dev shells that no call used for 30 days, and prunes the remote repositories. `--dry-run` only shows what it would delete. |
| `cargo offload doctor` | Checks this machine, the SSH connection, and the host. It prints one line for each check, with a fix. |
| `cargo offload skill` | Prints a usage guide for coding agents. It needs no host. |

`gc`, `doctor`, `skill`, and `tui` are reserved names. Each other subcommand goes to Cargo. A `+toolchain` argument is refused: the project sets the toolchain.

Exit codes: the exit code of Cargo (for `run`, of your program); 255 when the SSH connection failed or broke; 74 when Cargo finished but the target sync failed; 1 for an error of the tool.

## What syncs

To the host:

- Tracked files, and untracked files that git does not ignore, with your uncommitted changes.
- Initialized submodules and other nested repositories.
- Path dependencies outside the worktree, also `[patch]` entries with a `path`.

Not to the host: files that git ignores (for example `.env`), target folders, and submodules without a checkout. Thus a file that the build needs must not be ignored.

Back from the host: the profile folders of the remote target (`debug/`, `release/`, and others) with their build state, `doc/`, and the outputs. `incremental/` stays on the host. A target folder outside the worktree stays on the host.

## Dashboard

`cargo offload tui` shows all calls of this machine: the running calls with their phase, the upload and sync progress, and the current Cargo line, then the finished calls, and the live Cargo output of the selected call. Each call publishes its state; a call needs no switch for it. Start the dashboard in a second terminal.

## Remote state and disk space

The host keeps all state of the tool in `~/.cache/cargo-offload/`. Each worktree has its own remote workspace. Worktrees of the same repository share their git objects.

- `cargo offload gc` deletes what no call used for 30 days.
- Each call keeps 10 % of the disk of the host free (at least 5 GiB, at most 50 GiB). Below that, it deletes the target folders of other remote workspaces of the same user, the least recently used first.

## Limits

- Linux client and Linux host only. A host of another architecture builds, but the target stays on the host and `run` is refused.
- Nix cannot evaluate a flake in a SHA-256 git repository (libgit2: `unknown object format 'sha256'`). A SHA-256 repository therefore works in plain mode only until Nix supports it.
- One call at a time in one worktree. A second call waits for the first.
- No remote run, no port forwarding, and no generic `exec` command.

## Documentation

- [Architecture](docs/architecture.md): commands, doctor, dashboard, remote and local layout.
- [Source sync](docs/sync.md), [Environment](docs/environment.md), [Transport](docs/transport.md), and [Target sync](docs/target-sync.md).
- [Decision ledger](docs/decisions.md).

## Development

The flake has a dev shell with the pinned toolchain, cargo-nextest, and the mbx build cache. Run Cargo through it:

```sh
nix develop -c cargo nextest run --workspace
nix develop -c cargo test --doc --workspace
nix develop -c cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::all
nix develop -c cargo fmt --all --check
nix build
```

The workspace has two crates in `crates/`: `offload-core`, the pure core without I/O, and `cargo-offload`, the binary. [AGENTS.md](AGENTS.md) has the rules for changes.

## License

MIT
