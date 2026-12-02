# Changelog

All notable user-facing changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - Unreleased

### Added

- Run Cargo commands for a whole Rust workspace on a remote host over SSH. Cargo output streams back, and tests run on the host.
- Sync remote target state into the local Cargo target folder for `build`, `run`, `doc`, and other commands. Local Cargo finds the remote units `Fresh`, and `cargo offload run` starts the program locally.
- Leave the target on the host for `check`, `clippy`, `test`, `nextest`, and `bench` by default. These calls still track their units for a later sync; pass `--sync-target` before Cargo's first `--` to download the target for a warm local cache.
- Run in the default dev shell of a project flake in Nix mode, or through rustup and the project toolchain in plain mode.
- Share remote git objects and Nix dev shells across worktrees. Reuse identical target files from local sibling worktrees.
- Sync initialized submodules, other nested repositories, and path dependencies outside the worktree, including path patches.
- Show running and finished calls, phase steppers, transfer progress, and live Cargo output with `cargo offload tui`.
- Add `cargo offload gc` for old remote state, `cargo offload doctor` for setup checks, and `cargo offload skill` for coding agents.
- Keep 10 % of the remote disk free, with a floor of at least 5 GiB and at most 50 GiB.
- Support SHA-256 git repositories in plain mode, with git 2.29 or later on both machines.

### Changed

- Rename the binary to `cargo-offload` and run it as `cargo offload`.
- Replace the old subcommands with pass-through Cargo commands. For example, `offload build --release` becomes `cargo offload --host <host> build --release`.
- Take the host from `--host` before the Cargo subcommand or from `CARGO_OFFLOAD_HOST`. Pass host names, `user@host`, and aliases from `~/.ssh/config` directly to `ssh`.
- Sync build state into the target folder that Cargo selects instead of copying selected artifacts to `target/offload/`.
- Mirror `RUSTUP_HOME` in plain-mode mount namespaces when local Cargo comes from rustup, so a following local `cargo clippy` stays `Fresh`. Warn once per host when the direct method, no namespace, or a non-rustup Cargo prevents that mirror.

### Removed

- Remove the `run-remote` and `run-local` commands. Use `run` to build remotely and run locally.
- Remove `-L` and `--forward` port forwarding.
- Remove the `toolchain` and `clean` commands.
- Remove the global `--port`, `--target`, `--env`, `--sync-git`, and `--copy-all-artifacts` flags. Cargo options belong after the Cargo subcommand, and the project selects the toolchain.
- Remove the separate `target/offload/` artifact folder and the old remote build directory.
