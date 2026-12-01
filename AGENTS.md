# Agents

## Project records

- Architecture: [`docs/`](docs/). Start with [`docs/architecture.md`](docs/architecture.md).
- Decision ledger: [`docs/decisions.md`](docs/decisions.md). Its decisions are binding.
- Plans: [`plans/`](plans/). Plan [`001`](plans/001-cleanroom-rewrite.md) (the cleanroom rewrite, version 1) is done. The backlog after version 1 is [`plans/002-after-version-1.md`](plans/002-after-version-1.md); the user selects its items after the test drive.

## dlint

Check every commit with `dlint` (D-018).

- Before each commit, run `dlint --diff HEAD`. It checks exactly the changes that are not committed yet, also when the commit does not go through the git index. With a commit from the git index, `dlint --staged` checks the same.
- Fix each rule finding. A commit with a rule finding does not go in.
- Change the code so it fits the rule. Do not rename, merge, or move code only to silence a finding.
- Improve the hygiene marks on the changed lines when the improvement is clear.
- When a fix needs a refactor outside the current change, report the finding to the user.
- Before a handoff without a commit, run `dlint --diff` and report its output.
- Read the rules with `dlint skill` and `dlint explain <rule>`.

## Verification

- Run the tests with `nix develop -c cargo nextest run --workspace`. nextest kills a test after 60 seconds; a slower test is a defect (D-032).
- Run `nix develop -c cargo test --doc --workspace` when a change touches a doc comment or a public API.
- Run `nix develop -c cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::all`.
- Run `nix develop -c cargo fmt --all --check`. The code uses the default rustfmt style.
- Run `nix build` when a change touches `flake.nix`, `Cargo.toml`, or `Cargo.lock`, and run `result/bin/cargo-offload offload --help`.
- During development, build, test, and lint through the installed `cargo offload` in `~/.cargo/bin`, so that the laptop stays free (D-037): `nix develop -c cargo offload --host hetzner nextest run --workspace`, and the same with `build`, `check`, `clippy`, and `test --doc`. Use a local build only when the tool itself fails, and report that failure.
- At the commit gate of each slice, run the local checks above once. They stay the authority until the local continuation of the target sync has agreed with the remote results for some slices. Report any difference between local and remote results as a defect of the tool.
- The installed binary always comes from a commit, never from a dirty work tree: `cd /tmp && nix develop <worktree> -c cargo install --locked --force --git file://<main checkout> --rev <commit> cargo-offload`. The main agent reinstalls it right after each slice commit, so that the user can use the new version at once (D-037).

## Repo Facts

- Layout: the root `Cargo.toml` is a virtual workspace with all crates under `crates/`. `offload-core` is the pure core without I/O; `cargo-offload` is the binary, which Cargo runs as `cargo offload`.
- Package: the default package of `flake.nix` builds `cargo-offload` with the toolchain of `rust-toolchain.toml` and wraps it so that `git`, `rsync`, and `ssh` are on its `PATH`.
- Dev shell: `flake.nix` (rust-overlay toolchain from `rust-toolchain.toml`). Run Cargo through `nix develop -c`.
- Build cache: the dev shell runs Cargo through mbx 1.31.0 and links the host target with clang and mold (D-031). `target/` is a symbolic link into the mbx cache. Never set `CARGO_TARGET_DIR`, `RUSTC_WRAPPER`, or `MBX_DISABLE` in a shell that builds this project. `MBX_DISABLE=1` runs plain Cargo for one command only.
- Run local experiments in a subshell or with variables set on the command line only. A variable exported in a persistent shell, for example a `GIT_*` or `MBX_*` variable, changes every later command.
- Test host for remote checks: the SSH alias `hetzner`. Its login shell is fish.
