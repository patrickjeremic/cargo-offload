# Agents

## Project records

- Architecture: [`docs/`](docs/). Start with [`docs/architecture.md`](docs/architecture.md).
- Decision ledger: [`docs/decisions.md`](docs/decisions.md). Its decisions are binding.
- Plans: [`plans/`](plans/). The active plan is [`plans/001-cleanroom-rewrite.md`](plans/001-cleanroom-rewrite.md).

## dlint

Check every commit of the cleanroom code with `dlint` (D-018).

- Run `dlint --staged` after you stage a change and before you commit it.
- Fix each rule finding in `crates/`. A commit with a rule finding does not go in.
- Change the code so it fits the rule. Do not rename, merge, or move code only to silence a finding.
- Improve the hygiene marks on the changed lines when the improvement is clear.
- When a fix needs a refactor outside the current change, report the finding to the user.
- Before a handoff without a commit, run `dlint --diff` and report its output.
- The old code at the repository root (`src/`) is exempt. The cutover removes it.
- Read the rules with `dlint skill` and `dlint explain <rule>`.

## Repo Facts

- Dev shell: `flake.nix` (rust-overlay toolchain from `rust-toolchain.toml`). Run Cargo through `nix develop -c`.
- Test host for remote checks: the SSH alias `hetzner`. Its login shell is fish.
