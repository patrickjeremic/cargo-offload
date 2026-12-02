# Decision ledger

This file records the decisions of the user, with the reason and the history of each decision.

- IDs are stable. Never renumber or delete an entry.
- When a decision changes, mark the old entry `Superseded` and add a new entry.
- Statuses:
  - `Accepted`: the decision is binding.
  - `Rejected`: the entry names an alternative, and the rejection of that alternative is binding.
  - `Superseded`: a later entry replaced this decision. The entry names the later ID.
  - `Deferred follow-up`: the decision needs more evidence or a later version before adoption.

## Project

**D-001 - Rewrite the tool as a cleanroom project in this repository**
- Status: Accepted
- Decision: Rewrite cargo-offload from first principles, in this repository. Do not keep the old code.
- Alternatives considered: Refactor the old code. Start a new repository.
- Rationale: The defects of the old code are structural: argument quoting, the remote directory, the forced target triple, artifact discovery, and exit codes. User: "i think we should make this a cleanroom project instead", and "we can rewrite it in place, yes".
- Consequences/constraints: The old root package stays until the new tool replaces it. The cutover then removes it.
- Owning architecture section: [Overview](architecture.md#overview)

**D-002 - Run the whole workspace remotely; do not intercept rustc**
- Status: Accepted
- Decision: The tool syncs the workspace and runs Cargo on the remote host. It does not send single rustc invocations to the remote host.
- Alternatives considered: rustc interception in the style of sccache-dist. Nix remote builders with one derivation for each crate.
- Rationale: Measured on this repository, the intermediates in `target/debug/deps` are 203,295,631 bytes. The compressed rsync delta of the final binary after a one-line change is 1,783,053 bytes. Interception also breaks proc macros across systems. It also stops mbx caching, because mbx does not cache when another rustc wrapper is set. The agent proposed this design with these measurements. The user continued the design on this basis. Plan approval confirms it.
- Consequences/constraints: Build scripts, proc macros, linking, and tests run on the remote host. The local machine receives only output and selected artifacts.
- Owning architecture section: [Execution model](architecture.md#execution-model)

**D-003 - Nix first, with a plain fallback**
- Status: Accepted
- Decision: A project with a `flake.nix` uses its dev shell on the remote host. A project without a flake uses plain mode with rustup.
- Alternatives considered: Nix only. rustup only.
- Rationale: User: "Maybe we can target nix first but we probably need a fallback (or we make this project nix specific)."
- Consequences/constraints: The project selects the mode. The tool never changes the mode silently.
- Owning architecture section: [Modes](environment.md#modes)

**D-004 - The remote host needs almost no setup**
- Status: Accepted
- Decision: The remote host needs only common tools: an SSH server, git, and rsync. Nix mode also needs Nix. The tool installs no agent and no service on the remote host.
- Alternatives considered: A remote agent or a cache service on the remote host.
- Rationale: User: "The remote should ideally need very little setup if any at all, thats kinda nice with our current approach."
- Consequences/constraints: Each call sends its own remote script. The only permanent install is the rustup bootstrap of D-012, after a prompt.
- Owning architecture section: [Remote requirements](architecture.md#remote-requirements)

**D-005 - The remote side is a generated POSIX sh script**
- Status: Accepted
- Decision: The tool generates one POSIX `sh` script for each remote call. It does not deploy a remote agent binary.
- Alternatives considered: A remote agent binary that `nix copy` deploys.
- Rationale: User: "The simplest solution is the best (script is fine)."
- Consequences/constraints: The script must run in POSIX `sh` on Linux and macOS hosts.
- Owning architecture section: [Remote script](transport.md#remote-script)

**D-006 - Support a client and a remote host on different systems**
- Status: Accepted
- Decision: A client on one system can use a remote host on another system, for example a macOS client with a Linux host.
- Alternatives considered: Same system only.
- Rationale: User: "cross system would be nice (e.g. using a linux build host for macs if possible?)".
- Consequences/constraints: A build produces binaries for the system of the remote host. macOS binaries from a Linux host are a non-goal. nixpkgs cannot build Darwin targets on Linux, and the license of the macOS SDK limits its use to Apple hardware. A local run of a binary for another system fails with a clear error.
- Amendment (2026-11-27, user): Version 1 focuses on a Linux client with a Linux host. Cross-system support is a deferred follow-up (D-025).
- Owning architecture section: [Cross-system use](architecture.md#cross-system-use)

**D-007 - Version 1 compiles remotely and runs binaries locally**
- Status: Accepted
- Decision: Version 1 builds on the remote host and runs the binaries on the local machine.
- Alternatives considered: Run binaries on the remote host with port forwarding, as the old `run-remote -L` did.
- Rationale: User: "i think our v1 should focus on running binaries locally again but compiling it remotely". Also: "The whole port forward thing was also just a workaround because we couldnt copy artifacts over cleanly after the build."
- Consequences/constraints: Version 1 has no remote run, no port forwarding, and no generic remote command. See D-008.
- Amendment (2026-11-27, user): The binary copy into a separate folder is replaced. The remote target state syncs into the local `target/` (D-015).
- Owning architecture section: [Command surface](architecture.md#command-surface)

**D-008 - Remote run, port forwarding, and generic exec are a follow-up**
- Status: Deferred follow-up
- Decision: A later version can add a remote run with port forwarding and a generic remote command (`exec`).
- Alternatives considered: Include them in version 1.
- Rationale: User: "keep the port forward + remote run/exec as a follow-up."
- Consequences/constraints: Version 1 keeps the remote call able to carry a terminal and port forwards later, but does not expose them.
- Amendment (2026-12-01, user): The remote run gets the command name `cargo offload run-remote`, an extension of the Cargo commands: it builds on the remote host and runs the program there, with its output and input through the local terminal, on every client system. It can forward ports between this machine and the remote host while the program runs, as the `-L` option of the old `offload` did, so a local browser or client reaches a server program on the host. When `run` cannot start the program locally because the systems differ, `run` stops as before and its error names `cargo offload run-remote` with the same arguments; it never runs on the remote host without being asked. It comes after version 1 with the rest of this follow-up. User: "if we discover such a cross situation (local mac, remote linux) and the user/agent tries to call 'run' we can offer him the 'run-remote' alias which runs remotely" and "for run-remote port forwarding would also be a nice feature again".
- Owning architecture section: [Non-goals](architecture.md#non-goals)

**D-009 - Require git; sync the sources as git snapshots**
- Status: Accepted
- Decision: The tool requires a git repository. It syncs a git tree snapshot of the working tree. The snapshot includes untracked files that git does not ignore.
- Alternatives considered: rsync for each command. A background sync watcher. An rsync fallback for projects without git.
- Rationale: User: "git is fine". A prototype on this repository took 8 to 11 ms for a snapshot. The transfer after one added file was 342 bytes. The user repository stayed unchanged.
- Consequences/constraints: The remote host needs git. Ignored files never leave the local machine, unless a later include list adds them.
- Owning architecture section: [Source sync](sync.md)

**D-010 - Forward the SSH agent for build dependencies**
- Status: Accepted
- Decision: The call that runs Cargo forwards the local SSH agent, so that remote Cargo can fetch private git dependencies.
- Alternatives considered: Never forward the agent.
- Rationale: User: "ssh agent forward should be fine as well for build deps".
- Consequences/constraints: While a call runs, the root user of the remote host can use the agent. Only the Cargo call forwards the agent. The artifact transfer does not.
- Owning architecture section: [Agent forwarding](transport.md#agent-forwarding)

**D-011 - Design for internet latency; the agent chooses the call shape**
- Status: Accepted
- Decision: Design for an internet link between the client and the remote host, not for a LAN. The user gave the exact call shape to the agent.
- Alternatives considered: A LAN-first design.
- Rationale: User: "idm, you decide the cleanest sahpe but we work over the internet not lan right now".
- Consequences/constraints: Steady state uses one SSH call for commands without artifacts and two calls for commands with artifacts.
- Owning architecture section: [Round trips](transport.md#round-trips)

**D-012 - Ask before plain mode installs rustup on the remote host**
- Status: Accepted
- Decision: When the remote host has no `rustup`, plain mode may install rustup into a folder that the tool owns. The tool first asks with a `[y/N]` prompt.
- Alternatives considered: Install without a prompt. Never install.
- Rationale: User: "rustup installation should be fine, but ask the user with [y/N] during setup first before modifying the remote machine".
- Consequences/constraints: The default answer is no. Without an interactive terminal, the tool does not install and tells the user to run the command interactively.
- Owning architecture section: [Plain mode](environment.md#plain-mode)

**D-015 - A remote build counts as a local build**
- Status: Accepted
- Decision: After a remote Cargo command, local Cargo treats the result as its own build. The remote target state syncs into the local `target/`. The tool keeps no separate artifact folder.
- Alternatives considered: Copy selected binaries to `target/offload/`, as the old tool did. Copy them to `.offload/` in the checkout. Copy them to a cache folder outside the checkout.
- Rationale: User: "Ideally i want to build remotely and continue locally whenever i want to. a seamless well built integration not something bolted on? That was one of the big issues iwth the old approach". The user also rejected a separate folder: "pushing it to a seperate folder is just a workaround and doesnt work well with local tooling".
- Consequences/constraints: Both sides must give Cargo the same fingerprint inputs: toolchain, flags, environment, output layout, and crate source paths (D-017). The tool never adds `--target` by itself.
- Amendment (2026-12-02, user): Remote-only commands skip the target sync by default under D-060. `--sync-target` keeps the seamless local continuation for those calls. `build`, `run`, and `doc` keep the original behavior.
- Owning architecture section: [Target sync](target-sync.md#goal)

**D-016 - `test` and `nextest` run on the remote host**
- Status: Accepted
- Decision: `cargo offload test` and `cargo offload nextest` run the tests on the remote host and stream the output.
- Alternatives considered: Build remotely and run the tests locally after the sync.
- Rationale: User: "test should run remotely ideally, yes. same as nextest".
- Consequences/constraints: The test binaries still sync back, so a later local `cargo test` does not rebuild.
- Amendment (2026-12-02, user): By default, the test binaries stay on the host under D-060, so a later local `cargo test` can rebuild. `cargo offload test --sync-target` and `cargo offload nextest --sync-target` sync them as before.
- Owning architecture section: [Commands that sync](target-sync.md#commands-that-sync)

**D-017 - The remote Cargo uses the local crate path**
- Status: Superseded by D-026
- Decision: The remote Cargo sees its crate folder at the absolute path of the local `CARGO_HOME`. The remote script uses the path directly when it can. Otherwise, on Linux, it uses a private mount namespace. Otherwise it builds and warns that local Cargo will rebuild.
- Alternatives considered: A one-time root setup on the remote host. A `CARGO_HOME` inside each workspace on both sides. No local continuation when the paths differ.
- Rationale: Cargo records the absolute source path of each dependency. A different `CARGO_HOME` path made all 37 units of this repository rebuild locally. User: "your ladder is good (2, else 1, else warn)".
- Consequences/constraints: The namespace method needs unprivileged user namespaces on the remote host. macOS remote hosts use only the direct method or the warning.
- Owning architecture section: [Same paths](target-sync.md#same-paths)

**D-019 - Parallel worktrees of one repository share all work**
- Status: Accepted
- Decision: The tool handles parallel builds from several worktrees of the same repository without repeated transfer or work. Sources upload once, target content downloads once, a dev shell realises once, and a dependency compiles once.
- Alternatives considered: Independent state for each worktree.
- Rationale: User: "our tool should handle multiple parallel builds of the same repo (from different worktrees) exceptionally well (e.g. not uploading/downloading the same stuff constantly)". A local test on 2026-11-27 found 72% of the target bytes identical in path and content between two worktrees.
- Consequences/constraints: Remote state splits into shared parts (repository objects, environment profiles, crate folder, mbx store) and parts for each worktree (work tree, index, ref, lock). The target sync deduplicates by content.
- Owning architecture section: [Remote layout](architecture.md#remote-layout)

**D-020 - Build cargo-offload; do not adopt an existing tool**
- Status: Accepted
- Decision: Continue the cleanroom tool. Borrow ideas from other tools, but adopt or fork none.
- Alternatives considered: Fork cargo-remote-3000. Adopt sccache-dist, Bazel or Buck2 remote execution, or a remote development environment.
- Rationale: A survey of about 25 tools on 2026-11-27 found none where local Cargo continues from a remote build. The SSH wrappers leave out the Cargo build state on purpose. The other tools intercept rustc or replace Cargo, which conflicts with D-002 and with mbx. The closest wrapper, cargo-remote-3000, would need a rewrite. The user chose "build".
- Consequences/constraints: Keep the tool a thin SSH, git, and Nix orchestrator, and let mbx cache and schedule. Keep the path method, the timestamp rule, and the local deduplication replaceable, because future Cargo releases can take them over.
- Owning architecture section: [Overview](architecture.md#overview)

**D-021 - Use the last known dev shell and check it in parallel**
- Status: Accepted
- Decision: In Nix mode, the client starts the remote call with the last known dev shell derivation. It evaluates the flake in parallel. When the result differs, it stops the remote call and runs it again with the new derivation.
- Alternatives considered: Re-evaluate only when files of a watch list change, as nix-direnv does. Always evaluate before the call.
- Rationale: After an edit of a tracked file, the evaluation took about 2 s on 2026-11-27, also when the derivation did not change. Without an edit it took 45 ms. The parallel check stays exact and overlaps with the remote work. The user chose this option.
- Consequences/constraints: The client accepts a result only after the evaluation confirms the derivation. A command can therefore wait for the evaluation when the remote work finishes first.
- Owning architecture section: [Evaluation on the local machine](environment.md#evaluation-on-the-local-machine)

**D-022 - Document a login shell that replaces the forwarded agent**
- Status: Accepted
- Decision: When the login shell of the remote user replaces `SSH_AUTH_SOCK`, the tool does not change it. The documentation explains the effect, and `cargo offload doctor` warns.
- Alternatives considered: The user changes the shell configuration. The tool finds the forwarded socket and sets the variable.
- Rationale: On `hetzner`, the start-up of fish sets `SSH_AUTH_SOCK` to an agent of the host. Remote Cargo then uses the keys of the host, not the forwarded keys. The user chose to keep this as user configuration.
- Consequences/constraints: `doctor` compares the agent that Cargo sees with the forwarded agent.
- Owning architecture section: [Agent forwarding](transport.md#agent-forwarding)

**D-023 - Accept the OpenSSH fallback beyond the session limit**
- Status: Accepted
- Decision: When parallel calls exceed the session limit of one connection, the tool lets `ssh` open an extra connection. The tool adds no queue and no second shared connection.
- Alternatives considered: A local queue for each host. A second shared connection.
- Rationale: `hetzner` refused sessions 11 and 12 on one connection. `ssh` then opened a new connection about 0.5 s slower and exited with 0. The user chose this option.
- Consequences/constraints: The documentation states that an extra connection can ask for a smartcard PIN or a touch.
- Owning architecture section: [SSH session](transport.md#ssh-session)

**D-025 - Version 1 focuses on Linux; cross-system support is a follow-up**
- Status: Deferred follow-up
- Decision: Version 1 supports a Linux client with a Linux host. Cross-system use, for example a macOS client with a Linux host, follows later.
- Alternatives considered: Cross-system support in version 1.
- Rationale: User: "there is none yet, for now continue with the foucs on linux". No macOS machine is available for tests. Cargo puts the `host:` line of `rustc -vV` into each fingerprint, so a macOS client probably rebuilds a target synced from Linux [inference].
- Consequences/constraints: Gate: before cross-system support ships, test on a macOS client whether a synced `target/<triple>/` stays `Fresh`. If it does not, cross-system calls copy only the final artifacts into `target/<triple>/<profile>/`.
- Amendment (2026-11-30, user): The follow-up after version 1 is a macOS client with a remote Mac (the same system), not a Linux host for a macOS client. A Linux host cannot produce macOS binaries, so `run` and the local continuation would never work from a Mac. User: "without producing a proper mac os binary i think it's also not a great solution, so our current 'run' command would never work." Gate: a remote Mac to test on; the remote side then needs macOS support without Linux namespaces.
- Amendment (2026-12-01, user): A macOS client with a Linux host returns as a follow-up next to a macOS client with a remote Mac. With a Linux host, `check`, `clippy`, `test`, `nextest`, and `run-remote` (D-008) work, and no target syncs, because the local machine cannot use Linux artifacts. A remote Mac stays the way to local binaries and `run`. Gate: a macOS client to test on. This partly reverses the amendment above, which dropped a Linux host for a macOS client.
- Owning architecture section: [Cross-system use](architecture.md#cross-system-use)

**D-026 - The remote Cargo uses the local paths**
- Status: Accepted
- Decision: Inside a private mount namespace, the remote Cargo sees its crate folder at the local `CARGO_HOME` path and its work tree at the local worktree path. A new root with `pivot_root` makes any absolute path possible. Without the namespace, the script uses the local `CARGO_HOME` path directly when it can and does not mirror the work tree. Otherwise it builds and warns that local Cargo will rebuild.
- Alternatives considered: Mirror only the crate folder (D-017).
- Rationale: A test on `hetzner` on 2026-11-27 with both paths mirrored gave 37 `Fresh` units locally. A build script that ran again locally then worked also with a plain local `target/`, and the debug information named only local paths. The user chose full mirroring.
- Consequences/constraints: Without the namespace, a dev shell with mbx needs an mbx-managed local `target/`, and `doctor` warns. The work tree never goes to the local path on the remote disk, because it could collide with a real checkout there.
- Amendment (2026-12-01, user): In plain mode, the namespace also shows the remote rustup folder (`RUSTUP_HOME`) at the local rustup path, when the local Cargo comes from rustup. For `clippy`, Cargo puts the absolute path of `clippy-driver` into the hash of each unit, and with rustup that path lies under `RUSTUP_HOME`: on `hetzner` on 2026-12-01, a local `cargo clippy` after `cargo offload clippy` rebuilt the workspace crates because the paths were `/home/ko1N/.rustup/…` and `/home/patrick/.rustup/…`. Without the namespace, or when the local Cargo does not come from rustup, the call warns once for each host that a local `clippy` rebuilds. Nix mode needs nothing: both sides use the same store path.
- Owning architecture section: [Same paths](target-sync.md#same-paths)

**D-030 - Guard the host against option injection twice**
- Status: Accepted
- Decision: The client rejects a host that is empty or starts with `-`. Each `ssh` call also puts `--` before the host.
- Alternatives considered: Only the check.
- Rationale: A host such as `-oProxyCommand=...` would be an option for `ssh` and could run commands. The user chose both layers.
- Consequences/constraints: The check gives a clear early error. The `--` also protects a call path that does not use the checked host type.
- Owning architecture section: [SSH session](transport.md#ssh-session)

**D-034 - The server builds the dev shell while the sources upload**
- Status: Accepted
- Decision: The client sends only the dev shell recipe (`nix copy --derivation`). The remote host downloads cached paths and builds the rest itself. The remote script starts the dev shell build in the background before it reads the source pack, so the build and the upload run at the same time; Cargo starts when both are done. The remote script prints short phase lines on standard error. The tool parses no Nix log format.
- Alternatives considered: Push the built closure of the laptop by default. Show progress from the internal JSON log format of Nix. Show the full Nix build logs.
- Rationale: User: "usually upload is super bad, so the more the server can just download and build the faster it will probably be in the end? We should rather use the time (while the server builds the dev shell) to upload the repo and stuff? So we can parallelize it." Upload speeds are "quite capped (5-20mbits)". On progress output: "lets keep it simple for now without internal formats or nix parsing".
- Consequences/constraints: The waiting time on a new host is the longer one of the upload and the build, not their sum. The Nix store of the host is shared, so a package such as mbx builds once for each host and pin.
- Owning architecture section: [Realisation on the remote host](environment.md#realisation-on-the-remote-host)

**D-035 - Opt-in push of the local dev shell closure**
- Status: Deferred follow-up
- Decision: A later opt-in setting pushes the dev shell closure that the laptop already has (`nix copy --substitute-on-destination`), for users with a fast upload link.
- Alternatives considered: No push option.
- Rationale: The user chose the server-side build as default (D-034) and asked for the push as an addition.
- Consequences/constraints: The default stays D-034. The push applies only on the same system.
- Owning architecture section: [Realisation on the remote host](environment.md#realisation-on-the-remote-host)

**D-036 - `cargo offload skill` prints a usage guide for coding agents**
- Status: Accepted
- Decision: `cargo offload skill` prints a guide in skill format (front matter and Markdown) to standard output: when to use the tool, the commands, the exit codes and phase lines, what syncs, the limits, and fixes for common problems. The text is one Markdown file in the crate, embedded in the binary.
- Alternatives considered: Documentation only in the README.
- Rationale: User: "maybe a small addition would be (despite doctor command a skill command) so the agent can fetch it to see how to use this product". It works the same way as `dlint skill`.
- Consequences/constraints: `skill` is a reserved name like `gc` and `doctor`. The text describes the finished behavior, so it comes with the `gc` and `doctor` slice, and the closeout checks it against the final behavior.
- Owning architecture section: [Command surface](architecture.md#command-surface)

**D-038 - The namespace covers a folder with an overlay and moves TMPDIR to disk**
- Status: Accepted
- Decision: To create the missing folders of a local path, the namespace covers the deepest existing folder with an overlay: the real folder is the lower layer, and an upper layer in a tmpfs holds the new folders. Submounts of that folder and the remote home, when it lies inside, are bound back, so writes there reach the real disk. Inside the namespace, `TMPDIR` points to `~/.cache/cargo-offload/tmp/<worktree key>` on the remote disk. Without overlay support in user namespaces, the path method falls back with the reason `mount`.
- Alternatives considered: A tmpfs cover with one bind mount for each entry of the folder. A limit on the number of entries.
- Rationale: On `hetzner` on 2026-11-30, the bind-back of `/tmp` (128,187 entries) exceeded the mount limit of the kernel (`fs.mount-max = 100000`): the call fell back after minutes, and a probe ran over 3 minutes at full CPU. An overlay needs one mount for each cover. The user chose the overlay with `TMPDIR` on disk.
- Consequences/constraints: Writes to other existing entries of a covered folder stay in memory inside the namespace; `TMPDIR` keeps the temporary files of builds and tests out of memory. The host needs Linux 5.11 or later. The real filesystem never changes at the mirrored paths.
- Amendment (2026-11-30, user): When the covered folder is the remote home itself (same user name and home path on both machines, project folder missing), each existing entry of the home is bound back into the overlay, so writes into existing home folders such as `~/.cache/mbx` reach the disk. Alternatives were to skip the namespace in this case or to bind back only `~/.cache`. The new root stays a tmpfs with the top-level entries of `/` bound back, not an overlay of `/`.
- Amendment (2026-11-30, agent, from the intent of the user): `TMPDIR` is a folder for each call from `mktemp -d /var/tmp/cargo-offload.XXXXXXXX`, removed by the exit trap, instead of `~/.cache/cargo-offload/tmp/<worktree key>`. Unix socket paths are limited to 108 bytes, and mbx puts a socket below `TMPDIR`: the old path gave about 145 bytes and broke every mbx build. On `hetzner`, `/var/tmp` is ext4 on disk (`/tmp` is a tmpfs), and the socket path is 84 bytes. The intent of the decision, temporary files on disk and not in memory, stays.
- Owning architecture section: [Same paths](target-sync.md#same-paths)

**D-039 - Only units built in this call get the time of this call**
- Status: Accepted
- Decision: After a sync, only the fingerprint files that remote Cargo wrote in this call get T, the local time of the snapshot. A fingerprint file with unchanged content keeps its local file and its local time. A fingerprint file that is absent locally or has different content gets the remote file time.
- Alternatives considered: Give each fingerprint file T (the first rule, which had a defect). Give the remote time to all files that this call did not write. Give an old time to all files that this call did not write.
- Rationale: The first rule made stale units look fresh: `cargo offload test`, then an edit, then `cargo offload build` gave the test units the new T, so a local `cargo test` ran a stale test binary. The user chose the recommended rule.
- Consequences/constraints: The remote script reports the fingerprint files that Cargo wrote in this call. Remaining gap: after a local `cargo clean`, units outside the current command get the remote build time, so an edit made during that earlier remote build can look fresh.
- Amendment (2026-11-30, agent, from the intent of the user): The rule applies to whole Cargo units, not to single fingerprint files: a unit folder `build/<pkg>/<hash>/` in the new layout, or all files with that hash in the old layout. A unit that this call did not write and that exists locally is excluded from the transfer, so its local outputs and times stay. The reason: the fingerprint hash does not include the source content, so old remote outputs next to a kept local fingerprint would look fresh. Uplifted files always sync, because local Cargo links them again for fresh units; until the next local Cargo call, an uplifted file can hold the remote output. A local flag for each worktree marks an interrupted sync; the next sync then excludes nothing, which gives the same gap as after `cargo clean`.
- Amendment (2026-11-30, agent, from the intent of the user): Each unit gets the T of the call that built it, also when that call ended without a sync (Ctrl-C, a lost connection). Each call leaves a marker file on the remote host, named by its T; the client maps each unit to the newest marker that is not newer than the unit. After a completed sync, the client removes the markers up to this call, so their number is bounded by the calls since the last completed sync. This replaces the local flag for an interrupted sync. Before, a unit built in an unsynced call kept its stale local copy, and local Cargo rebuilt it (seen on `hetzner`: `Dirty s10lib … the file crates/s10lib/src/lib.rs has changed`).
- Amendment (2026-11-30, agent, from the intent of D-039): All files of a unit that a call wrote get T, not only its fingerprint files. Cargo compares the files that a build script generates in `OUT_DIR`, and `run/stdout` of a build script with `rerun-if-changed`, against the dep-info file; with T only on the fingerprint, these files were newer and the unit rebuilt (`Dirty gen: the file …/out/gen.rs has changed`).
- Amendment (2026-11-30, agent, from the intent of D-039): The target rsync runs with `--modify-window=-1`, so it compares file times with nanoseconds. By default, rsync compares whole seconds and skips a file of the same size, so a unit that two calls rebuilt within one second kept its old local output under the new time (a test showed `lib-v1` instead of `lib-v2`). The flag needs rsync 3.1.3 or later on the receiving side.
- Owning architecture section: [Timestamps](target-sync.md#timestamps)

**D-040 - Cargo names the target folder that syncs**
- Status: Accepted
- Decision: After the build, the remote call runs `cargo metadata --no-deps` in the same environment and reports the target folder. The client syncs that folder when it lies inside the worktree. A target folder outside the worktree does not sync, and the client prints one line about it.
- Alternatives considered: Sync only `<worktree>/target` and print a message for every other setup.
- Rationale: A Cargo workspace in a subfolder of the repository, `CARGO_TARGET_DIR`, and `build.target-dir` move the target folder; a fixed `<worktree>/target` would sync nothing without notice. The user chose the recommended option.
- Consequences/constraints: One more Cargo call on the remote host for each command.
- Amendment (2026-11-30, agent, from the intent of the user): The metadata call gets the arguments of the command that move the target folder or the workspace: `--manifest-path`, `--config`, and `-Z`. The client applies `--target-dir` itself, because `cargo metadata` has no such option. `doc/` syncs only when a doc unit was written since the last completed sync, so a remote call without docs never replaces newer local docs.
- Owning architecture section: [Target sync](target-sync.md#goal)

**D-041 - An optional progress view, turned on by a switch**
- Status: Superseded by D-042
- Decision: `cargo offload --tui` shows a full-screen terminal view with the phase, the progress and speed of the upload and of the target sync, and a window with the live Cargo output. Without the switch, the output stays plain. The view comes as its own slice after `gc`, `doctor`, and `skill`, and before the cutover.
- Alternatives considered: Turn the view on automatically when the output is a terminal, with `--no-tui`. Build it right after the target sync, or after version 1.
- Rationale: User: "i think automatic would be nice but i agree it can be brittle if the agent uses a pseudo terminal for bash commands." Agent tools often run commands in a pseudo terminal, so a terminal check cannot tell a person from an agent. At the chosen time, all phases that the view shows exist.
- Consequences/constraints: For a near-automatic use in a personal shell, the README shows a shell abbreviation that adds `--tui`; agent shells do not load it. The refresh rate and the size of the output window are limits that need the user's agreement.
- Owning architecture section: [Command surface](architecture.md#command-surface)

**D-042 - `cargo offload tui` shows all calls of this machine**
- Status: Accepted
- Decision: Every call publishes its state (project, host, command, phase, bytes and speed of the upload and of the target sync, and the latest Cargo output) to a file in `$XDG_RUNTIME_DIR/cargo-offload/`. The command `cargo offload tui` shows all running calls of this machine in a full-screen view, with the live Cargo output of the selected call. No call has a `--tui` switch; each call keeps its plain output. The view comes as its own slice after `gc`, `doctor`, and `skill`, and before the cutover.
- Alternatives considered: The `--tui` switch for one call (D-041). The dashboard and the switch together.
- Rationale: The user proposed "a 'cargo offload tui' command that shows a tui for the entire system … Showing all builds in flight" and chose it as the only view. Agents keep their plain output, and the user sees the builds of all agents in one place.
- Consequences/constraints: Version 1 shows the calls of this machine only; a view of all calls on a remote host is a follow-up. The refresh rate, the number of output lines that a call keeps, and the time that a finished call stays visible are limits that need the user's agreement.
- Amendment (2026-11-30, user): The dashboard comes right after the mbx check lane slice, before submodules and plain mode, so that the user sees it earlier. The later slices that add phases (the rustup installation, the local copy from sibling worktrees) publish them to the dashboard. User: "can we maybe move the tui slice a bit forward? I'd love to see this a bit earlier?"
- Owning architecture section: [Command surface](architecture.md#command-surface)

**D-043 - The remote host works in the local file times**
- Status: Accepted
- Decision: The snapshot carries the local file times, the remote work tree gets them, remote Cargo lists the package files through a `.git` file that points to the tool index, and the units of each call get T on the remote host too. Planned as its own slice before submodules and plain mode.
- Alternatives considered: Accept that doc units and build-script runs without `rerun-if` lines of path packages rebuild locally, and document it. Rewrite the synced fingerprints (not possible: the value is part of a private hash that also enters every dependent unit; proven with Cargo 1.100).
- Rationale: For a path package, Cargo puts the newest source file time into the fingerprint of these units, so they never stay `Fresh` after a sync. The user chose the recommended long-term fix.
- Consequences/constraints: Build scripts that call git see the helper commit, not the local HEAD. The remote host loses its own protection against backdated file times, the same weakness that local Cargo has.
- Amendment (2026-11-30, user): When several files of a package share the newest time, Cargo names the one that the filesystem lists first, and that order differs between filesystems (gix walks folders unsorted; proven with Cargo 1.100 on three ext4 filesystems). Such a unit rebuilds locally once, until the next edit in that package. The tool does not break ties, because that would copy private behavior of Cargo and gix. The remote work tree gets a `.git` file that points to a git folder of the workspace (`bare = false`, objects through `alternates` from `repo.git`, the tool index), because a `git worktree`-style folder made Cargo fail on the bare repository.
- Amendment (2026-11-30, agent): The `HEAD` of the remote git folder names the snapshot commit of the tool (message `cargo-offload snapshot`), not the helper commit, because the helper commit does not exist when no pack is sent and no ref protects it. Build scripts that call git therefore see the snapshot commit, not the local HEAD.
- Owning architecture section: [Timestamps](target-sync.md#timestamps)

**D-044 - mbx does not share `OUT_DIR` in calls of the tool**
- Status: Accepted
- Decision: In the namespace, the script sets `MBX_SHARE_OUT_DIR=0`, so the output of build scripts stays in the synced target. A way to keep this sharing is a follow-up after version 1.
- Alternatives considered: Mirror the mbx cache at the local path and copy its entries into the local mbx cache.
- Rationale: mbx moves `OUT_DIR` into its cache under the remote home, which does not exist locally, so dependent units rebuild (dlint: `the file /home/ko1N/.cache/mbx/out-dirs/…/private.rs is missing`). User: "turn it off for now but put this on the backlog for post-v1."
- Consequences/constraints: On the remote host, crates that read `OUT_DIR` share less across checkouts.
- Owning architecture section: [What syncs](target-sync.md#what-syncs)

**D-045 - The remote target is a plain folder of the tool**
- Status: Accepted
- Decision: On the remote host, the target folder of a workspace is a plain folder in the tool workspace, never an mbx-managed target. After version 1, the tool may take over the parts of mbx that it needs, such as sharing build content between workspaces, so that it does not depend on mbx in the dev shell.
- Alternatives considered: A change in mbx that tells it the real checkout path. Leave the deletion and only document it.
- Rationale: The mbx collection removes a target whose checkout path does not exist. The checkout path exists only in the namespace, so mbx removed 10 of 12 remote targets on `hetzner`. User: "maybe we can manually mimic some parts of what mbx does and don't have to rely on it being present in the dev shell?"
- Consequences/constraints: `cargo offload gc` removes these folders with their workspace.
- Amendment (2026-11-30, user): The tool is an extension analogous to mbx, not a replacement for it. It takes the ideas of mbx that work and fits them to its own use case, without full vertical integration. User: "ultimately our tool is an extension analogous to mbx, we dont need full vertical integration but can just take what works and fit it to our (different) use case."
- Owning architecture section: [Target sync](target-sync.md#goal)

**D-046 - The tool warns about differing tracked environment variables**
- Status: Accepted
- Decision: After a sync, the client compares the environment values that the synced build-script fingerprints track with its own environment, and prints one line for each differing variable. `doctor` shows the same check. The user removes the global `CPATH`, `LIBRARY_PATH`, `PKG_CONFIG_PATH`, and `OPENSSL_*` exports from the home-manager configuration.
- Alternatives considered: Only remove the exports, without a warning. Forward the local values to the remote host (the paths may not exist there).
- Rationale: The home-manager session exported these variables, `nix develop` keeps the outer environment, and tree-sitter crates in dlint rebuilt locally because `CPATH` differed. The dev shell derivation was the same on both sides.
- Consequences/constraints: The warning names the variable, not its value.
- Owning architecture section: [Timestamps](target-sync.md#timestamps)

**D-047 - A budget for the remote targets, set on the remote host**
- Status: Superseded by D-048
- Decision: After each Cargo call, the remote host checks in the background. It deletes whole target folders of other workspaces, least recently used first, while the targets of the tool exceed the budget or the disk has less free space than the floor. It never deletes the target of the current call or of a workspace in use. Defaults: budget 50 % of the disk, floor 10 % of the disk. `~/.config/cargo-offload/server.toml` on the remote host can set both, as a percentage or a size.
- Alternatives considered: A fixed size such as 100 GiB. A budget of 80 % of the disk. A budget without a free-space floor. A setting in the local configuration for each host. The full collection model of mbx (unit age, intervals).
- Rationale: User: "maybe we should make this configurable and maybe we should default to something like half the capacity or 80% of server capacity". The floor is necessary: on 2026-11-30, the disk of `hetzner` was 97 % full (52 GB free of 1.5 TB) while the tool used 1.2 GB, so a share of the capacity alone would never act. The budget is a property of the server that all clients share, so it is set there.
- Consequences/constraints: When other data fills the disk, the check cannot reach the floor; the next call prints one warning line. A dedicated build host sets a higher budget, for example 80 %.
- Amendment (2026-11-30, user): The remote host reads `/etc/cargo-offload/server.toml` for all users and then `~/.config/cargo-offload/server.toml`; a value in the user file overrides the same value in the system file, as git does with its configuration files. The budget applies to the targets of each user; the tool measures and deletes only the folders of its own user, and with several users the free-space floor protects the disk. User: "on the server it should not be in a user directory, we should also additionally scout a system directory so this can be configured for all users on a build host?"
- Owning architecture section: [Remote layout](architecture.md#remote-layout)

**D-048 - The remote host keeps 10 % of its disk free**
- Status: Accepted
- Decision: After each Cargo call, the remote host checks in the background. While the disk has less than 10 % of its capacity free, it deletes whole target folders of other workspaces of the same user, least recently used first. It never deletes the target of the current call or of a workspace in use. When it cannot reach 10 %, the next call prints one warning line. There is no size budget and no configuration file. Budgets and configuration for build hosts with several users are a follow-up after version 1.
- Alternatives considered: D-047 (a budget of 50 % of the disk plus the floor, set in a system file and a user file).
- Rationale: User: "Maybe we are overengineering here and the config is totally useless. I think we should keep the 10% gate but remove everything else." The floor alone protects the disk.
- Consequences/constraints: On a disk that other data fills, such as `hetzner` at 97 % on 2026-11-30, each call deletes the other targets of the user and prints the warning.
- Amendment (2026-11-30, user): The floor is 10 % of the disk capacity, but at least 5 GiB and at most 50 GiB, the same rule as the default `gc.min_free_size` of mbx (`docs/managed-targets.md`, "When the disk runs low", mbx 1.31.0). Without the bounds, the tool would want 150 GB free on the 1.5 TB disk of `hetzner`, where mbx keeps its data up to 50 GiB free, so the tool would delete its targets on each call. The user noted that mbx manages most data on `hetzner`.
- Owning architecture section: [Remote layout](architecture.md#remote-layout)

**D-054 - `run` checks the program loader before it starts a program**
- Status: Accepted
- Decision: Before the local `cargo run`, `cargo offload run` checks whether the loader (ELF interpreter) of the program exists on the local machine. If it does not, the command stops with a message that names the loader and the fixes: `programs.nix-ld` on NixOS, or a flake for the project. `doctor` shows the same check.
- Alternatives considered: Only document it. Refuse `run` in plain mode whenever the client is NixOS and the host is not.
- Rationale: In plain mode, a host such as Arch Linux builds programs for `/lib64/ld-linux-x86-64.so.2`, which NixOS does not have, so they fail to start with "Could not start dynamically linked executable". Builds, tests, and the local continuation still work. The user chose the recommended check on 2026-11-30.
- Consequences/constraints: A statically linked program passes. When the tool cannot tell which program Cargo starts, it skips the check.
- Amendment (2026-11-30, agent, from the intent of the user): NixOS installs a stub loader at `/lib64/ld-linux-x86-64.so.2` by default (`environment.stub-ld`), which only prints "Could not start dynamically linked executable" and exits 127. The check therefore also treats a loader as missing when its canonical path is a Nix store path whose name after the hash starts with `stub-ld`; a loader of `programs.nix-ld` passes. The check reads names only and starts no process.
- Owning architecture section: [Plain mode](environment.md#plain-mode)

**D-055 - Each stored format has a version; other versions are replaced, not migrated**
- Status: Accepted
- Decision: Every format that outlives one binary carries a version: the dashboard state files, the local state records, and the remote workspace layout. A binary ignores data of another version and replaces it with fresh data. No release contains a migration.
- Alternatives considered: A migration for each format change. Additive formats that change their version only for a real break.
- Rationale: All of these formats are caches: losing one makes the next call slower, never wrong. The user chose the recommended rule as the release gate of the closeout (D-052 amendment).
- Consequences/constraints: After an update that changes a format, the first call of each worktree rebuilds on the remote host with a full upload, and the dashboard shows only the calls of the new version. A remote workspace of another layout version is deleted and created again.
- Owning architecture section: [Remote layout](architecture.md#remote-layout)

**D-057 - Support SHA-256 repositories**
- Status: Accepted
- Decision: The remote host creates its git folders (`repo.git`, the git folder of each worktree, and the repository of a plain outside source) in the object format of the local repository, SHA-1 or SHA-256.
- Alternatives considered: Refuse SHA-256 repositories with a clear error.
- Rationale: The client already read SHA-256 repositories, but every call failed with "pack is corrupted", because the remote folders were SHA-1 (closeout review). The user chose support on 2026-12-01.
- Consequences/constraints: A test uses a real `git init --object-format=sha256` repository. The remote git must support SHA-256 (git 2.29 or later); otherwise the call fails with the error of git.
- Amendment (2026-12-01, agent, from the intent of the user): Nix cannot evaluate a flake in a SHA-256 git repository (libgit2: "unknown object format 'sha256'"), so a SHA-256 repository works in plain mode only, until Nix supports it. The tool does not evaluate through `path:`, because Nix would then copy the whole folder, target included, into the store on each call.
- Owning architecture section: [Snapshot](sync.md)

**D-058 - Each call refuses a local rsync older than 3.1.3**
- Status: Accepted
- Decision: Before the target sync, the client checks the version of the local rsync once for each call. Below 3.1.3, it stops with an error that names the found and the needed version.
- Alternatives considered: Only `doctor` warns.
- Rationale: The target sync compares file times in nanoseconds (`--modify-window=-1`, D-039 amendment). An older receiving rsync compares whole seconds, so a unit rebuilt twice within one second would stay stale locally. The user chose "never stale code" on 2026-12-01.
- Consequences/constraints: The flake package brings its own rsync. A `cargo install` on an old system needs a newer rsync on `PATH`.
- Owning architecture section: [Target sync](target-sync.md)

**D-059 - Remote Cargo gets the local variables that change the build settings**
- Status: Accepted
- Decision: The client passes `CI`, `CARGO_INCREMENTAL`, and every `CARGO_PROFILE_*` variable of its own environment, with their values, to remote Cargo. The list is fixed in the code and named in the docs. A variable that is not set locally is also not set for remote Cargo.
- Alternatives considered: Set only `CARGO_INCREMENTAL` from a local decision. Do not forward, and warn when these variables are set.
- Rationale: The final test run on 2026-12-01 showed local rebuilds in five of six setups. Cargo turns off incremental compilation when `CI` is set, and the local environment of the agents set it while remote Cargo did not see it, so the unit hashes differed. The user chose to forward on 2026-12-01.
- Consequences/constraints: The values reach the remote host; none of them is secret by Cargo's design. The remote shell script quotes them as all other values. The test run repeats every setup with and without `CI`.
- Owning architecture section: [Target sync](target-sync.md)

**D-060 - Remote-only commands skip the target sync by default**
- Status: Accepted
- Decision: `check` and its alias `c`, `clippy`, `test` and its alias `t`, `nextest`, and `bench` run remotely without downloading the target by default. `--sync-target` before Cargo's first `--` requests the full target sync. `build`, `run`, `doc`, their aliases, and other Cargo commands keep the full sync.
- Alternatives considered: Keep the full sync by default and add `--no-sync-target`. Sync only the profile of the current command.
- Rationale: The user values seamless local continuation but not its cost on every call: "sometimes this is overkill and we just dont need to transfer gigabytes of files (because its a big bottleneck)". The user selected lightweight mode by default for remote-only commands, with `--sync-target` for the warm local cache.
- Consequences/constraints: A lightweight call leaves the local target untouched, so a following local Cargo command can rebuild. It still records remote call markers, target metadata, and unit times, but its report omits the file manifest and the client runs no target rsync. It does not advance the last-finished-sync record. A later synced call therefore includes its units with their original call times. An argument after Cargo's first `--` stays untouched.
- Amendment (2026-12-02, user): Warm calls keep the existing target sync and sibling-worktree deduplication. Do not pull the remote mbx cache. `mbx cache export` includes the full closure of the selected build, and `mbx cache import` restores only an absent or empty target, so a naive export would add another full download. The user selected `existing_warm_sync` over expanding the plan to an incremental mbx cache transport.
- Owning architecture section: [Commands that sync](target-sync.md#commands-that-sync)

**D-062 - Show both target-sync outcomes in the README flow**
- Status: Accepted
- Decision: Keep the README flow diagram. Show a synced call continuing with local Cargo and a remote-only call leaving its target on the host.
- Alternatives considered: Remove the diagram and keep prose only.
- Rationale: The user approved the rendered diagram on 2026-12-02.
- Consequences/constraints: Update the diagram when the synced commands or `--sync-target` behavior change.
- Owning architecture section: [Commands that sync](target-sync.md#commands-that-sync)

## Workflow

**D-037 - Build this project with cargo-offload as well**
- Status: Accepted
- Decision: The tests and clippy of this project also run through the installed test binary, `cargo offload --host hetzner`, inside the dev shell. The local checks stay the authority until the local continuation of the target sync has agreed with them for some slices. A difference between the two results is a defect of the tool and goes to the user.
- Alternatives considered: Local checks only.
- Rationale: User: "can we install cargo offload already so we can use it to build cargo offload?" A run on 2026-11-30 passed 127 of 127 tests remotely (409 s with a new dev shell, 1 s on a repeat) and clippy in 3 s.
- Consequences/constraints: Every slice exercises the tool on real work: uncommitted changes, the Nix dev shell, and mbx. The tool is installed for the whole system in `~/.cargo/bin` from a commit, and the main agent reinstalls it after each commit that changes its behavior.
- Amendment (2026-11-30, user): Install it system-wide with `cargo install`, so that every project can use it: "i meant more like installing it via cargo install so everything on my system can use it already".
- Amendment (2026-11-30, user): The remote build is the primary way to build, test, and lint during development; the local checks run once at the commit gate of each slice. User: "i want you to also use cargo offload to work on cargo offload now."
- Amendment (2026-11-30, user): The main agent reinstalls the tool with `cargo install` right after each slice commit, with no exception. User: "after each slice install the new version via cargo install to my system so it can be used right away".
- Owning architecture section: [AGENTS.md, Verification](../AGENTS.md#verification)

**D-018 - Check every commit with dlint**
- Status: Accepted
- Decision: Before each commit of this project, run `dlint --staged` and fix each rule finding in the cleanroom code under `crates/`. Improve the hygiene marks on the changed lines when the improvement is clear. The old code at the repository root is exempt.
- Alternatives considered: Run dlint only at the end of the plan.
- Rationale: User: "while writing this project i want you to check every commit with dlint."
- Amendment (2026-11-27, user): The rule applies only to the cleanroom implementation: "we dont need to apply to the old code, just to the new cleanroom impl".
- Amendment (2026-11-27, agent, from the intent of the user): The commits of this project go through a private git index, so `dlint --staged` sees nothing. The check before each commit is `dlint --diff HEAD`, which covers the uncommitted changes.
- Consequences/constraints: A commit with a dlint rule finding does not go in. A fix must change the code to fit the rule, not silence the finding. A finding that needs a refactor outside the slice goes to the user.
- Owning architecture section: [Crate layout](architecture.md#crate-layout)

**D-031 - Adopt the Rust build optimizations in the dev shell**
- Status: Accepted
- Decision: The flake dev shell provides mbx 1.31.0 (flake input `github:jdx/mr-boxington/v1.31.0`), clang and mold on Linux, and cargo-nextest. Cargo runs through the mbx wrapper. The host target links with clang and mold. The dev shell sets `MBX_LINKER=system`, `MBX_RESTORE_HARDLINK=false`, `MBX_TARGET_SEED=false`, and `MBX_TARGET_LANES=true`. The workspace dev profile uses `debug = "line-tables-only"`, and dependencies use `opt-level = 1` without debug information. mbx manages `target/` as a symbolic link.
- Alternatives considered: Only the Cargo profile settings, without new tools.
- Rationale: The user asked to run the build optimization skill and to make sure that mbx adopted the target folder as a symbolic link. The user approved all listed tools and settings (2026-11-27).
- Consequences/constraints: The first entry into the dev shell after a change of the mbx pin compiles mbx from source. Restores as copies cost about 3.2 GiB more disk for each target. The repository has no CI, so it has no CI cache. The global mbx configuration of the user is a Nix store link and keeps its own limits.
- Owning architecture section: [AGENTS.md, Repo Facts](../AGENTS.md#repo-facts)

**D-032 - Kill a test after 60 seconds**
- Status: Accepted
- Decision: `.config/nextest.toml` kills a test after 60 seconds (`slow-timeout = { period = "60s", terminate-after = 1 }`). A slower test is a defect.
- Alternatives considered: None. The user agreed this value as a general rule for all projects (D-104 of the global rules of the user).
- Rationale: The global rule D-104 of the user.
- Consequences/constraints: `cargo nextest run` skips doctests, so `cargo test --doc` runs separately.
- Owning architecture section: [AGENTS.md, Repo Facts](../AGENTS.md#repo-facts)

**D-061 - Execute the lightweight sync plan on `main`**
- Status: Accepted
- Decision: Execute `plans/003-lightweight-target-sync.md` through `agent-orchestration` in the current checkout on `main`. Do not create a plan worktree.
- Alternatives considered: `manual-review`. A separate plan worktree at `../cargo-offload-wt/lightweight-target-sync`.
- Rationale: The user selected `agent-orchestration` and then `main` for the checkout.
- Consequences/constraints: Commit each reviewed slice on `main`. Skip the plan-worktree merge and cleanup. Reinstall the binary after each slice commit under D-037.
- Owning architecture section: [Execution model](architecture.md#execution-model)

## Limits

**D-013 - The SSH connection stays open for 60 minutes after the last call**
- Status: Accepted
- Decision: The shared SSH connection closes after 60 minutes without a call (`ControlPersist`).
- Alternatives considered: A shorter time.
- Rationale: Over the internet, a new connection costs a full handshake of about one second. An idle connection costs almost nothing. 60 minutes covers a normal work break. The user agreed this value (2026-11-27).
- Consequences/constraints: None beyond one idle SSH connection for each host.
- Owning architecture section: [SSH session](transport.md#ssh-session)

**D-014 - `cargo offload gc` deletes remote workspaces that are unused for 30 days**
- Status: Accepted
- Decision: A manual `gc` command deletes each remote workspace that no call used for 30 days, with its Nix GC root. Nothing deletes workspaces automatically.
- Alternatives considered: Automatic deletion.
- Rationale: A workspace pins its dev shell closure, which can hold several GB. The mbx store keeps the compiled results. The user agreed this value (2026-11-27).
- Consequences/constraints: Each call updates the last-use time of its workspace.
- Owning architecture section: [Remote layout](architecture.md#remote-layout)

**D-024 - Use the built-in thresholds of `git gc --auto`**
- Status: Accepted
- Decision: After each apply, the remote script runs `git gc --auto` in the shared repository with the built-in thresholds of git: a repack above 50 pack files, and removal of unreachable objects after 2 weeks.
- Alternatives considered: Own values.
- Rationale: Each sync adds one pack file. The 2 weeks keep parallel syncs safe, because a pack can stay unreferenced until its ref update. The user agreed to the git values (2026-11-27).
- Consequences/constraints: The script sets no `gc.*` option.
- Owning architecture section: [Apply on the remote host](sync.md#apply-on-the-remote-host)

**D-027 - Stop an orphaned remote build after 60 s without a heartbeat**
- Status: Accepted
- Decision: After the status line `ready`, the client writes one heartbeat line every 15 s on the standard input of the Cargo call. When the remote script sees no heartbeat for 60 s, it stops Cargo and releases the workspace lock.
- Alternatives considered: No heartbeat; an orphan runs until sshd notices.
- Rationale: On `hetzner` on 2026-11-27, a remote child was still running 30, 60, and 120 s after the local connection froze without a close. 60 s rides out normal network interruptions such as Wi-Fi roaming or a VPN reconnect. An orphan then costs at most 60 s of host time and lock time. The user agreed these values (2026-11-27).
- Consequences/constraints: The heartbeat starts only after `ready`, so no heartbeat byte can mix with the pack. The watchdog uses only POSIX `sh`.
- Owning architecture section: [Terminal](transport.md#terminal)

**D-028 - The client gives up on a dead connection after 60 s**
- Status: Accepted
- Decision: Every `ssh` call sets `ServerAliveInterval=15` and `ServerAliveCountMax=4`.
- Alternatives considered: The operating system default, which can wait many minutes.
- Rationale: The client then reports a dead connection with a clear error after 60 s, the same time as the remote watchdog of D-027. The user agreed these values (2026-11-27).
- Consequences/constraints: The values apply to the shared connection, so rsync and `nix copy` get them as well.
- Owning architecture section: [SSH session](transport.md#ssh-session)

**D-029 - Connection timeout of 30 s**
- Status: Accepted
- Decision: Every `ssh` call sets `ConnectTimeout=30`.
- Alternatives considered: The operating system default of about 2 minutes on Linux.
- Rationale: A new connection to `hetzner` took about 0.45 s on 2026-11-27. 30 s is an upper bound for slow networks and a VPN that still connects. Smartcard PIN entry comes after this phase and does not count against it. The user agreed this value (2026-11-27).
- Consequences/constraints: None.
- Owning architecture section: [SSH session](transport.md#ssh-session)

**D-033 - No own timeout for the local dev shell evaluation**
- Status: Accepted
- Decision: The client sets no timeout on `nix path-info --derivation`. The network stall limits of Nix (`stalled-download-timeout`, 300 s by default, and `connect-timeout`) from the Nix configuration of the user bound its network work, and Ctrl-C stops it.
- Alternatives considered: An overall timeout in the tool.
- Rationale: The evaluation touches the network only when flake inputs are missing locally. An overall timeout would also stop a valid first evaluation that fetches a large input over a slow link. The user chose the Nix limits (2026-11-27).
- Consequences/constraints: A command waits for the evaluation before it accepts a result (D-021), so a stalled evaluation delays the command until Nix gives up or the user presses Ctrl-C.
- Owning architecture section: [Evaluation on the local machine](environment.md#evaluation-on-the-local-machine)

**D-049 - Limits of the rustup download in plain mode**
- Status: Accepted
- Decision: The download of `rustup-init` on the remote host has a connect timeout of 30 s and stops when it makes no progress for 60 s. It has no total time limit. `rustup toolchain install` keeps the retry and timeout behavior of rustup.
- Alternatives considered: A total time limit for the download.
- Rationale: The connect timeout is the same as the SSH connect timeout (D-029), and the stall time is the same as the watchdog (D-027). A large download over a slow line is valid, so only a stall stops it; Ctrl-C stops it at any time. The user agreed the values on 2026-11-30.
- Consequences/constraints: The defaults of rustup decide the limits of the toolchain download.
- Owning architecture section: [Plain mode](environment.md#plain-mode)

**D-050 - Limits of the dashboard**
- Status: Accepted
- Decision: `cargo offload tui` redraws every 250 ms, and each call publishes its state at most every 250 ms. Each call keeps its last 1000 lines of Cargo output for the dashboard. A finished call stays visible for 10 minutes.
- Alternatives considered: None proposed.
- Rationale: Four updates a second keep progress bars fluid and cost one small file write for each call. 1000 lines hold a long compile error. 10 minutes give time to look at the result after a build ends. The user agreed the values on 2026-11-30.
- Consequences/constraints: Output beyond 1000 lines stays in the terminal of the call only.
- Owning architecture section: [Command surface](architecture.md#command-surface)

**D-051 - The dashboard copy cuts a line at 4 KiB**
- Status: Accepted
- Decision: In the copy of the Cargo output that a call keeps for the dashboard, a line longer than 4 KiB is cut and ends with a mark. The terminal of the call always gets the full output. The download speed of the target sync counts the bytes of the files that rsync writes (its `--info=progress2` output), not the bytes on the connection.
- Alternatives considered: No limit on the line length. Count the bytes on the connection, which needs the ssh of rsync to run through the tool.
- Rationale: A line without a newline would otherwise grow without a bound in memory; 4 KiB keeps long Rust type errors readable. The file bytes need no relay of the rsync connection. The user agreed both on 2026-11-30 and approved the dashboard from captures of two parallel calls.
- Consequences/constraints: With compression, the connection carries fewer bytes than the dashboard shows for the download.
- Owning architecture section: [Command surface](architecture.md#command-surface)

**D-052 - The dashboard gets its own design**
- Status: Accepted
- Decision: The dashboard keeps the keys of `mbx tui` but gets its own look: a card for each running call with a phase stepper, the current Cargo line, and a count of compiled crates; a progress bar with the time left during the upload and the target sync; curves of the total upload and download speed over the last 5 minutes; finished calls as one compact line with ✓ or ✗. No host information in the header. Planned right after the first dashboard, before submodules and plain mode.
- Alternatives considered: Keep the copy of the `mbx tui` layout. Add the host cores, load, and free disk to the header (needs a query to the remote host).
- Rationale: User: "you copied the mbx dashboard 1to1, i think we could've made this a bit more sexy tbh". The user chose the elements from a mockup and agreed the 5-minute window on 2026-11-30.
- Consequences/constraints: The dashboard keeps speed samples for 5 minutes (one each 250 ms, D-050). The crate count reads Cargo's `Compiling` lines.
- Amendment (2026-11-30, user): The look follows the user's editor kvim, not the mockup's rounded cards: no boxed containers, thin straight separator lines, a tinted header bar and a tinted status bar with the key hints, the selected call as a highlighted line, and kvim's palette. The output panel follows the newest line; scrolling up pauses that, and End resumes it. User: "not with those rounded container elements, maybe more like kvim where we only have straight line seperators" and "would be cool if the build output log would follow to the bottom in the tui".
- Amendment (2026-11-30, user): The output in the dashboard is colored and live: remote Cargo always runs with colors and its progress bar, and the dashboard shows them, with the progress line updated in place. The terminal of a call gets the colors and the progress bar only when it is a terminal; otherwise the client removes them, so the plain output of agents and scripts stays as before. User: "colored bash output that would be kind of 'live' would also be cool". Planned as its own slice after the design slice, because it changes the data path of every call.
- Amendment (2026-11-30, user): The crate count also counts Cargo's `Checking` lines and shows them as crates checked, so `check` and `clippy` calls have a count too. The user approved the design from captures of two parallel calls on `hetzner`. The dashboard honours `NO_COLOR`.
- Amendment (2026-11-30, user): Each column of a speed curve covers a fixed span of clock time and shows the mean of its samples, so the curve moves by one column only when a span ends; before, the columns moved with each redraw and the newest one grew while it filled. User: "the graphs are a bit weird as they play an animation of going up while they move to the left".
- Amendment (2026-11-30, user): The selection follows the newest call until the user selects another one with ↑ or ↓; Home returns to the newest, and the selection also returns when the pinned call disappears. The status bar shows `auto` or `pinned`. User: "would be cool if it would automatically select the latest build (unless the user deliberatorly selected another one)".
- Amendment (2026-11-30, user): Local output follows one rule: a stream that is a terminal gets the bytes unchanged; any other stream gets them without color codes and progress lines, stdout and stderr alike, also with `--color always`. A local `CARGO_TERM_COLOR` does not change this; an explicit `--color` goes to remote Cargo and also applies to the dashboard. The user approved the colored, live output from captures of two calls without a terminal.
- Amendment (2026-11-30, user): Until the release after the last slice, the dashboard ignores state files of another format version, and no slice builds a migration or compatible reading. User: "ignoring old file versions is totally correct until we released this (after all slices are finished). so for now do not build migrations". Files of another version are removed once their process is gone and they are older than the visibility of D-050.
- Owning architecture section: [Command surface](architecture.md#command-surface)

**D-053 - The plain output holds back at most 4 KiB of an unfinished line**
- Status: Accepted
- Decision: When a local output stream is not a terminal, the client holds back the unfinished line, because a later carriage return can overwrite it with Cargo's progress bar. Once the held line reaches 4 KiB, the client writes it out and stops holding it.
- Alternatives considered: No bound.
- Rationale: Without a bound, output without a newline would grow memory without a limit. A Cargo progress line is at most the progress width wide, so the plain output still equals the output of Cargo without colors and progress. The value is the same as D-051. The user agreed on 2026-11-30.
- Consequences/constraints: A line longer than 4 KiB that a carriage return later overwrites stays in the plain output.
- Owning architecture section: [Command surface](architecture.md#command-surface)
- Amendment (2026-12-01, user): On Ctrl-C (SIGINT), the client writes the held line out before it exits, without color codes or progress, as at the normal end of the stream. Before, the held line was lost.

**D-056 - One `touch` call of the time step takes at most 128 KiB of path text**
- Status: Accepted
- Decision: The remote time step splits each group of files with the same time into batches of at most 128 KiB of argument text, with one `touch` call for each batch.
- Alternatives considered: One `touch` call for each time group, without a bound.
- Rationale: The closeout review showed that one call with 60,000 paths fails with "Argument list too long". 128 KiB is far below the Linux limit of about 2 MB and below the 128 KiB limit of older kernels and BSD systems, and one batch still holds about 2,000 paths. The user agreed on 2026-12-01.
- Consequences/constraints: A path longer than 128 KiB goes into a batch of its own.
- Owning architecture section: [Timestamps](target-sync.md#timestamps)
