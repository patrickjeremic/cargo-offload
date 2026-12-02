# Lightweight Target Sync for Remote-Only Commands

Status: Approved
Target workflow: agent-orchestration

## User Requirements

- Keep seamless local continuation after a remote build when the user wants a warm local cache.
- Avoid multi-gigabyte target downloads when the remote result is all the user needs.
- Make `check`, `clippy`, `test`, `nextest`, and `bench` lightweight by default.
- Provide `--sync-target` to request the existing full target sync for a remote-only call.
- Keep full target sync for `build`, `run`, and `doc`.

## Constraints

- Follow D-060. This amends the local-continuation scope of D-015 and the test-binary consequence of D-016.
- Include Cargo aliases `c` and `t`. Keep aliases `b`, `r`, and `d` on their full-sync commands.
- Read `--sync-target` only before Cargo's first `--`. Pass every argument after that separator through unchanged.
- A lightweight call leaves the local target and the last-finished-sync record unchanged.
- Preserve D-039 and D-043: call markers, target metadata, and unit times remain correct across lightweight calls.
- A lightweight report omits the file manifest. It must not hash or read every artifact to construct a report that the client will not download.
- A later synced call includes units built by lightweight calls with their original call times.
- Add no limit, configuration file, stored format, or dependency.

## Non-Goals

- Do not select a subset of artifacts or only one profile for a target sync. That still downloads a large cold profile and complicates freshness.
- Do not add a persistent sync policy or a second opt-out flag in this change.
- Do not change the full-sync behavior of `build`, `run`, `doc`, or unrelated Cargo commands.
- Do not change the remote execution location of tests or benchmarks.
- Do not pull the remote mbx cache. Warm calls keep the existing target sync and sibling-worktree deduplication (D-060 amendment).

## Relevant Context

- `crates/cargo-offload/src/cli.rs`: clap parsing and `RemoteCommand::Cargo` argument ownership.
- `crates/cargo-offload/src/cargo_command/mod.rs`: `TargetPlan`, target report construction, and the call to `sync_target`.
- `crates/cargo-offload/src/cargo_command/target.rs`: report validation, local rsync, local target writes, and the last-finished-sync record.
- `crates/offload-core/src/local_copy/manifest.rs`: `ManifestScope` and manifest shell generation.
- `crates/offload-core/src/sync/target_report.rs`: call markers, metadata, unit settlement, and report generation.
- `crates/offload-core/tests/target_report_sh.rs` and `target_manifest_sh.rs`: shell-level report and manifest coverage.
- `crates/cargo-offload/src/cli_tests.rs` and `cargo_command/run_tests.rs`: parser and end-to-end command coverage.
- `docs/target-sync.md`, `docs/transport.md`, `README.md`, `CHANGELOG.md`, and `crates/cargo-offload/src/skill.md`: user-facing and architecture behavior.

## Slice Plan

- [x] Slice 1: Allow target tracking without a file manifest
  Goal: Separate the small metadata and unit-time report from the expensive file-content manifest.
  Acceptance: The report model can omit the manifest while preserving its marker, target metadata, call markers, unit records, and `end` marker. A lightweight report invokes no `sha256sum` and emits no `file` lines. Existing `Changed` and `All` manifests remain byte-for-byte behaviorally unchanged. Report parsing accepts the manifest-free report. Metadata failures and Cargo exit codes keep their existing handling.
  Verification: `nix develop -c cargo nextest run -p offload-core --test target_report_sh --test target_manifest_sh`.
  Depends on: none
  Parallel: no - the command policy uses this report mode.

- [x] Slice 2: Add lightweight defaults and `--sync-target`
  Goal: Select full or lightweight target finalization from the parsed Cargo command.
  Acceptance: `check`/`c`, `clippy`, `test`/`t`, `nextest`, and `bench` omit the manifest and local target sync by default. `--sync-target` before or after the Cargo subcommand, but before Cargo's first `--`, requests full sync and is removed from remote Cargo arguments. The same text after `--` reaches the test or program unchanged. Global Cargo options before the subcommand do not change its policy. `build`/`b`, `run`/`r`, `doc`/`d`, and unrelated Cargo commands retain full sync. A lightweight call performs no local rsync version probe or target transfer, creates no local target, writes no target index, and does not advance the last-finished-sync record. Its metadata errors remain actionable. A later full sync downloads the lightweight units with their original call times. Update existing tests that require a warm `test` sync to request it explicitly.
  Verification: `nix develop -c cargo nextest run -p cargo-offload`.
  Depends on: Slice 1
  Parallel: no - changes the CLI and command execution built on Slice 1.

- [ ] Slice 3: Document and close out lightweight synchronization
  Goal: Align all user documentation and project records, review the cumulative diff, and run release-grade verification.
  Acceptance: `README.md`, `CHANGELOG.md`, `cargo offload skill`, `docs/`, and the ledger describe the same defaults, flag position, local rebuild tradeoff, and manifest-free tracking. The main agent reviews the full cumulative diff against D-060 and this plan. Run the `test-cleanup` skill. Scan changed Rust types for implicit state machines and rework or record each one. In the existing end-to-end matrix from plan 001 Slice 14, every full-sync command, using `--sync-target` for remote-only commands, leaves a following local `cargo … -v` `Fresh` except the documented plain-mode clippy fallback. On `hetzner`, each of default `check`, `clippy`, `test`, `nextest`, and `bench` completes without a target-sync phase or a local target change; a following `--sync-target` call downloads the artifacts. No unrelated changes or throwaway tests remain.
  Verification: `nix develop -c cargo fmt --all --check`; `nix develop -c cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::all`; `nix develop -c cargo nextest run --workspace`; `nix develop -c cargo test --doc --workspace`; the end-to-end matrix; `dlint --diff HEAD --format json`. Run `nix build` only if a manifest or `flake.nix` changes.
  Depends on: Slice 2
  Parallel: no - final closeout and cleanup.

## Risks And Questions

- Removing `--sync-target` before the first `--` must not steal an argument intended for a test binary or program after the separator.
- Existing command tests use `test` to prove warm target behavior. They must request full sync explicitly or their assertions will be invalid under the new default.
- Skipping the last-finished-sync record is intentional. Advancing it would prune markers and could assign later call times to lightweight artifacts.
- Lightweight calls retain the metadata and unit-report cost. This is required for correctness; the expensive file hashing and artifact transfer are the removed work.

## Handoff Notes

- Use the approved `agent-orchestration` workflow in the current checkout on `main` (D-061). Do not create a plan worktree, merge a plan branch, or remove a worktree.
- Delegate Slice 1 at Tier: medium because the report change is narrow and specified. Delegate Slice 2 at Tier: high because CLI parsing, target planning, marker retention, and local writes share cross-file invariants.
- Before changing an exported symbol, run LSP references and update every caller in the same slice.
- Subagents must not stage, commit, edit the plan or ledger, or mark checkboxes. They own focused remote verification through `cargo offload --host hetzner` and report exact commands and results.
- The main agent reviews each diff, runs the required local commit-gate checks without repeating credible remote verification, and commits one slice at a time.
- Run `dlint --diff HEAD --format json` after the last edit of every slice and before its commit.
- After each slice commit, reinstall from that commit: `cd /tmp && nix develop <worktree> -c cargo install --locked --force --git file://<main checkout> --rev <commit> cargo-offload`.
- Use plain Cargo commands in committed documentation. Use the installed offload binary for remote development checks.

## Open Items / Follow-ups

- None.
