# Target sync

## Goal

A remote build counts as a local build when its target syncs (D-015). After a synced remote Cargo command, the local target folder holds the same state as the remote one. Local Cargo, rust-analyzer, and debuggers then continue without a rebuild. Remote-only commands skip the target sync by default, and `--sync-target` requests it (D-060).

The target folder is the one that Cargo names, not a fixed `target/` (D-040): see [Target folder](#target-folder).

The tool keeps no separate artifact folder.

## Why Cargo accepts a remote target

Cargo does not compare output bytes. It compares a fingerprint of the inputs of each unit: compiler version, flags, features, declared environment, source paths, and file times.

- Nix mode gives both sides the same rustc, linker, flags, and environment.
- The tool never adds `--target`, so both sides use the same output layout.
- The workspace path does not matter. Cargo records workspace sources relative to the workspace root.
- The path of the downloaded crates matters. Cargo records the absolute source path of each registry and git dependency.

Local tests on 2026-11-27 with this repository (37 units, `MBX_DISABLE=1`):

| Remote side compared to local side | Local `cargo build -v` |
|---|---|
| Different workspace path | 37 `Fresh` |
| Same `CARGO_HOME` path, separate downloads, different file times | 37 `Fresh` |
| Different `CARGO_HOME` path | 0 `Fresh`: "the path to the source changed" |

## Same paths

The remote Cargo sees the local absolute paths (D-026):

- Its crate folder is at the path of the local `CARGO_HOME`. Cargo records the absolute source path of each dependency, so a different path makes local Cargo rebuild every dependency.
- In plain mode with a rustup Cargo, its rustup folder is at the local `RUSTUP_HOME` (D-026 amendment, 2026-12-01). Cargo includes the absolute `clippy-driver` path in each `clippy` unit hash, so this mirror keeps a following local `cargo clippy` fresh.
- Its work tree is at the path of the local worktree. The `.d` files, the `root-output` files, the first lines of the mbx build-script shims, and the debug information then name paths that are valid locally.
- The path dependencies outside the worktree are at their local paths, so a relative path such as `../lib` leads to them as locally (see [Path dependencies outside the repository](sync.md#path-dependencies-outside-the-repository)).

The client sends these paths in each call: the local `CARGO_HOME` as Cargo finds it (`CARGO_HOME`, relative to the current folder, else `$HOME/.cargo`), the local worktree, and the folders that hold the outside paths. In plain mode it also sends the absolute local rustup path, but only when local Cargo comes from rustup. That path is `RUSTUP_HOME` when set, else `$HOME/.rustup`, made absolute from the current folder. The Cargo of the call must resolve either below that folder or to the same file as `rustup` on `PATH` (a rustup proxy). A Nix or distribution Cargo sends no rustup path. Only the path crosses SSH; no rustup settings or secret file is read. The client normalizes all local paths and refuses a path with `..`, a relative path, and `/` itself. After the after-pack steps and before `ready`, the remote script selects the first method that works:

1. Mount namespace, Linux only: Cargo runs in a private mount namespace. The local `CARGO_HOME` path points to `~/.cache/cargo-offload/cargo-home`, the local worktree path points to the remote work tree, and each folder of the outside paths points to its copy below `ws/<worktree key>/outside/`. In plain mode with a rustup Cargo, the local rustup path points to the remote rustup home that the plain-mode steps selected: the host's `RUSTUP_HOME` or `~/.rustup`, or the tool's `~/.cache/cargo-offload/rustup/home`. Cargo starts in the local worktree path plus the relative folder of the call, with `CARGO_HOME` set to the local path. For a mirrored rustup home, it also sets `RUSTUP_HOME` to the local path and puts the toolchain `bin` below that path first on `PATH`, so rustup's proxies and `clippy-driver` resolve there. If the local and remote rustup paths already agree, it adds no bind and changes neither variable.
2. Direct: the remote user can use the local `CARGO_HOME` path: it is the `CARGO_HOME` of the remote user (`$CARGO_HOME`, else `$HOME/.cargo`), or its deepest existing folder is a writable folder that the remote user owns, so `mkdir -p` touches no file of another user. This holds for example with the same user name and home layout. The script creates the path and sets `CARGO_HOME` to it. The work tree stays at its remote path, because the local path on the remote disk can hold a real checkout of the user, and so do the outside paths, which remote Cargo then does not find.
3. None: the remote build runs with the remote `CARGO_HOME`, but local Cargo will rebuild. Remote Cargo does not find the outside paths either.

The status line reports the method and, without the namespace, the reason (see [Status line](transport.md#status-line)). The client stores the method of each host in its local state folder (`path-method/<host>`). When the method is not the namespace and differs from the stored one, it prints one warning that names the host, the reason, and the consequence. Each host therefore warns once, and again only after a change. Plain-mode `clippy` also warns once per host and reason (`clippy-rustup/<host>`) when the namespace is unavailable or local Cargo is not from rustup: the different absolute `clippy-driver` path makes a local `cargo clippy` rebuild the workspace crates. `cargo offload doctor` includes `RUSTUP_HOME` in its namespace path report when its probe mirrored that folder. A call with outside paths without the namespace prints one more line on each call that names the host, the reason, and the outside folders, because remote Cargo fails on them.

| Reason word | Meaning |
|---|---|
| `no-unshare` | The host has no `unshare` command |
| `userns` | `unshare --map-root-user --mount --propagation=unchanged` fails: no unprivileged user namespace |
| `mount` | A mount step of the setup fails, as on Ubuntu 24.04 |
| `host-path` | An existing part of a local path is a symbolic link or a file on the host |
| `map-user` | `unshare --map-user` fails in the new root; it needs util-linux 2.38 or later |
| `nested-paths` | Two of the local paths (the local `CARGO_HOME`, an optional local `RUSTUP_HOME`, the worktree, the folders of the outside paths) lie inside each other, so one bind would hide or write into the other. The script does not try the namespace. |

Known limit: a mirrored path containing `,` or `:` cannot be represented in the overlay mount options. The namespace attempt falls back with the reason `mount`; the build still runs, but local Cargo can rebuild.

Without method 1, a dev shell with mbx needs an mbx-managed local `target/`, because the shims of synced build scripts name remote paths. `cargo offload doctor` warns about this case.

The namespace needs no root and writes nothing outside the tool folders (D-038):

1. `unshare --map-root-user --mount` creates the namespace. Its mounts stay private to it.
2. A `tmpfs` on `ws/<worktree key>/root`, a folder of the workspace, becomes the new root. The script binds each top-level entry of `/` into it recursively and copies the top-level symbolic links, for example `/bin`. A local path whose deepest existing folder is `/` gets its missing folders in this `tmpfs` before the binds, and so does the mount point `.cargo-offload-upper` of the second `tmpfs` of step 3; the binds skip the names that exist. Inside a namespace of the tool, `/` holds `.cargo-offload-upper` itself, so a nested setup, as in the tests of this project when they run through the tool, would otherwise bind it and then fail to create its own (it fell back with the reason `mount`). The setup names the folder it binds from in the variable `mirror`, which is `/`; a local test sets a folder that holds `.cargo-offload-upper` and checks this order.
3. For each local path, the script finds the deepest folder that exists on the host. A part that is a symbolic link or a file ends the attempt (`host-path`), because a later step would follow it out of the new root. Unless that folder is `/` or the path itself, the script covers it in the new root with one overlay, once for all paths that share it: the real folder is the lower layer, and the upper and work folders lie in a second `tmpfs` of the setup. One mount covers a folder of any size; on `hetzner`, `/tmp` held 128,187 entries, more than `fs.mount-max` (100,000), so one bind for each entry did not work. The missing folders of the local paths go into the upper layer. The script then binds back the mounts below the folder, from the mount table before its own mounts, and the remote home when it lies below the folder, so writes there reach the disk. When the folder is the remote home itself, it binds back each entry of the home instead; only new files directly in the home stay in the upper layer, in memory. A shallower cover comes first: the script takes the shortest of the remaining folders each time, because an overlay hides the covers below it. The real filesystem never changes. An overlay needs Linux 5.11 or later in a user namespace; otherwise the attempt fails with `mount`.
4. The script binds the tool crate folder, the remote work tree, and each folder of `ws/<worktree key>/outside/` at the local paths. In plain mode with a rustup Cargo, it also binds the selected remote rustup home at the local rustup path. That bind is read-write, as rustup's own toolchain installation must write into its real remote home. The mount point itself is created only in the overlay, so the real remote filesystem never gains the local mirrored path; writes through the bind reach the selected remote rustup home and are not lost with the overlay. `pivot_root . .` then switches to the new root and puts the old root on top of it, and `umount -l .` removes the old root. The old root needs no folder. A lazy unmount hides the upper `tmpfs`; the overlays keep it.
5. `unshare --user --map-user=<uid> --map-group=<gid>` returns to the real user ID for Cargo.

In the namespace, `TMPDIR` is a folder of the call from `mktemp -d /var/tmp/cargo-offload.XXXXXXXX` (D-038). `/var/tmp` is on the remote disk (on `hetzner`, `/var/tmp` is ext4 and `/tmp` is a `tmpfs`), so the temporary files of builds and tests never land in memory. The path stays short: `nix develop` and mbx put a folder and a socket below it, and a socket path has at most 108 bytes; the mbx socket path is 84 bytes. A folder under `~/.cache/cargo-offload` made the mbx socket path about 145 bytes, and mbx failed. The single exit trap of the script removes the folder. When `mktemp` fails, Cargo keeps the `TMPDIR` of the host, and the script says so once on standard error.

Every step after the first `unshare` runs with `exec` or in the foreground, so Cargo keeps the process and the process group of the asynchronous list of the script. The watcher, the watchdog, and the heartbeat of [Terminal](transport.md#terminal) work unchanged: `kill -TERM 0` reaches Cargo in the namespace, because the namespace keeps the real user ID of its processes.

Evidence on `hetzner` on 2026-11-27:

- With a `tmpfs` on `/home`, the user inside the namespace was `ko1N` with uid 1000, the real home was visible, and the Nix daemon answered.
- With both paths mirrored and mbx on both sides, local Cargo was 37 `Fresh`. A build script that ran again locally worked with a plain local `target/`. See [Full path mirroring](#full-path-mirroring).
- With a new root and `pivot_root`, the path `/Users/patrick/offload-mirror-test/project` worked. `chroot` is rejected: the kernel refuses a nested user namespace inside a `chroot`.

The namespace needs unprivileged user namespaces. Arch, Debian, and Fedora allow them by default. Ubuntu 24.04 and later restrict them by default.

The script selects the method by an attempt, not by a system setting. Before `ready`, it runs the whole setup in a throwaway namespace that ends with `unshare --map-user ... true`, so the status line can carry the method; after `ready`, it runs the same setup again and starts Cargo. Any failed step of the attempt selects the next method. On Ubuntu 24.04, `unshare` succeeds and the mount calls fail, so a check of `/proc/sys` alone gives a wrong answer. The attempt discards the error text of the setup; the reason word carries the result.

The setup creates no temporary folder on the host besides `TMPDIR`: the new root uses the fixed folder `ws/<worktree key>/root`, which the workspace lock serializes, and the old root needs no folder. The exit trap of the script removes `TMPDIR` also when `SIGHUP`, `SIGINT`, or `SIGTERM` stops the call, in shells such as dash that skip the `EXIT` trap on a signal (see [Remote script](transport.md#remote-script)); only `SIGKILL` of the script leaves it behind.

Fallback tests on `hetzner` on 2026-11-27:

| Simulated host | How | Selected method and reason |
|---|---|---|
| Normal | No change | `namespace` |
| User namespaces off | `max_user_namespaces=0` in an outer namespace | `warn`: "unshare failed: No space left on device" |
| Ubuntu 24.04 pattern: `unshare` allowed, `mount` denied | `systemd-run --user -p SystemCallFilter=~mount -p SystemCallErrorNumber=EPERM` | `warn`: "cannot change root filesystem propagation: Operation not permitted" |
| `unshare` denied | `systemd-run --user -p SystemCallFilter=~unshare -p SystemCallErrorNumber=EPERM` | `warn`: "unshare failed: Operation not permitted" |

## Commands that sync

Commands that produce artifacts for local use, including `build` and its alias `b`, `run` and its alias `r`, and `doc` and its alias `d`, sync the target back after Cargo exits, also when Cargo fails. Partial results of a failed build are valid units.

`check` and its alias `c`, `clippy`, `test` and its alias `t`, `nextest`, and `bench` produce their result on the remote host. They skip the target sync by default (D-060). `--sync-target` before Cargo's first `--` requests the sync. After a lightweight call, the local target stays untouched and a following local Cargo command can rebuild. `test` and `nextest` still run the tests remotely (D-016).

Every tracked call creates its call marker, runs `cargo metadata`, settles its units, and emits a target report. A lightweight report omits the file manifest, so it neither hashes nor lists the files for a download. The client validates the report but runs no target rsync and does not advance the last-finished-sync record. A later synced call therefore includes the units of lightweight calls with their original call times.

The sync of a target is a second SSH call after the Cargo call:

- After Cargo exits, the script appends the target report to its standard output (see [Target report](transport.md#target-report)). The report names the target folder of Cargo, its profile folders, the units that Cargo wrote in this call, which of them are doc units, and whether the host has rsync. Only a report of a synced call includes the file manifest.
- When the remote target folder has no profile folder, for example after `cargo offload metadata` in a new worktree, the client makes no second call.
- When the target folder lies outside the worktree, the client makes no second call either (see [Target folder](#target-folder)).
- A host without rsync gives a clear error. The client does not try rsync then.
- After a lost connection (`ssh` exit code 255), the client does not sync. After a repair (`stale tree`, `stale env`), the call runs again and syncs once at its end.

Its cost on `hetzner` on 2026-11-27, with a ping round trip of 13.5 ms:

| Step | Time |
|---|---|
| New SSH connection, full handshake | 443 ms |
| One call over the shared connection | 67 to 69 ms (8 runs) |
| rsync without changes, 2,001 files | 202 ms (3 runs) |

### Exit code

When target finalization succeeds, `cargo offload` exits with the exit code of Cargo. When it fails, it prints the error after the output of Cargo and exits with 74, whatever the exit code of Cargo was. A lightweight call runs no rsync, but it validates the target metadata of its report and exits with 74 when that metadata is missing or failed. 74 is `EX_IOERR` of `sysexits.h`. It differs from Cargo's 101, from the 255 of `ssh`, and from the exit codes of cargo-nextest. The output of Cargo shows its own result. A failed `cargo metadata` fails target finalization: the error names it and prints its output when Cargo succeeded or the metadata output differs from Cargo's error. When both failed with the same error, the sync prints only ``the target did not sync: `cargo metadata` failed on the remote host with the same error as Cargo``, without repeating the error text.

Before the target sync, each synced call checks the local `rsync --version` once (D-058). A version below 3.1.3 stops the sync with exit 74 and an error naming the found version and the required 3.1.3, because `--modify-window=-1` must compare nanoseconds on the receiving side. A lightweight call runs no rsync, so it neither probes the local version nor transfers.

## Target folder

Cargo decides where its target folder lies: `target/` of the workspace root, which can be a subfolder of the repository, `CARGO_TARGET_DIR`, `build.target-dir`, or the options `--target-dir`, `--manifest-path`, and `--config` of the command. The tool asks Cargo instead of assuming `<worktree>/target` (D-040):

- After the Cargo command, in the same call, the remote script runs `cargo metadata --no-deps --format-version 1` in the same environment as the command: the same namespace, the same dev shell, and the same folder. A wrapper `sh` runs both, and `cargo metadata` writes to a descriptor that only the wrapper holds, so its output never reaches the output of Cargo. The command keeps its exit code.
- `cargo metadata` gets the arguments of the command before its first `--` that move the target folder or the workspace: each `--manifest-path`, `--config`, and `-Z`, in the two-word form and in the joined form (`--config=k=v`, `-Zflag`), in their order. `offload-core` reads them in one place, `TargetArgs`.
- `cargo metadata` has no `--target-dir`, so the client applies that option itself (the last one counts): a relative folder counts from the folder of the call, as Cargo resolves it. The script then runs no `cargo metadata` and reports the folder of the option, mapped to the work tree as below; an absolute folder counts as Cargo sees it.
- The script takes `target_directory` from that output and maps it to the work tree. In the namespace, Cargo sees the work tree at the local worktree path, so the folder path is the local path itself. Without the namespace, Cargo sees the remote work tree, and the folder counts relative to it. Either way, the report names the folder relative to the worktree, and the script lists the same folder below the remote work tree.
- The client resolves `.` and `..` of that relative path by their names, as Cargo writes them unresolved. A folder in the worktree syncs into the same folder of the local worktree.
- A folder outside the worktree does not sync. The client prints one line on standard error that names the folder and says that it stays on the host, and it exits with the exit code of Cargo. The call counts as synced, so the next call prunes its marker (see [Timestamps](#timestamps)): it built nothing in the worktree.
- When `cargo metadata` names no folder, the report carries its output, and the sync fails with exit code 74.
- The client records the folder of the last report for each worktree (`target-folder/<worktree key>` in its state folder). The snapshot of the next call leaves out every target folder of the worktree, ignored or not, so a checkout on the remote host never replaces a remote target folder. It finds them by four rules (see [Snapshot](sync.md#snapshot)): a folder with Cargo's `CACHEDIR.TAG`; a symbolic link to a folder with that tag or with a profile folder, as mbx keeps `target`; the recorded folder; and the folder of `MBX_TARGET_DIR` in the worktree, which mbx sets for the workspace of the call. An untracked folder without a tag and without a profile folder stays a source folder.

### The remote target folder

On the remote host, the target folder of a workspace is a plain folder of the work tree `ws/<worktree key>/src/`, never an mbx-managed target (D-045). mbx removes a managed target whose checkout path does not exist (mbx `docs/managed-targets.md`, section "Collection"), and the checkout path of the tool exists only in the namespace: on `hetzner`, 10 of 12 remote targets were gone. The tool keeps every part of mbx that works for it and turns off only this one:

- The script runs Cargo with `MBX_TARGET_VIEWS=0` in every path method, after the dev shell, so a dev shell cannot turn it back on. With it, mbx neither places a target folder under its managed target root nor adopts an existing one (mbx 1.31.0: the setting `target.views`, `crates/mbx/src/config.rs:574`, checked in `placement_candidate` and `place`, `target.rs:791` and `target.rs:839`, and in `can_remove_existing`, `target.rs:533`). The compile cache and the scheduler of mbx stay on; they do not read the setting.
- An earlier call left `src/target` as a link into the managed targets of mbx, often a dangling one. mbx follows such a link even with the setting off. Before Cargo starts, after the pack and before `read-tree`, the script removes a link `src/target` itself, never the folder it leads to, and Cargo creates a plain folder with its `CACHEDIR.TAG`. A link `target` that the snapshot holds comes back with `read-tree`.
- The report names the folder as before: `cargo metadata` gives `<worktree>/target`.
- The snapshot rules of the local side do not change: the local target folder can still be an mbx-managed link, and the rules find it by its tag, its profile folders, the record, and `MBX_TARGET_DIR`.

Cost: one more Cargo call on the remote host for each command without `--target-dir`, `cargo metadata --no-deps`, which reads no dependency.

### The mbx check lane

mbx gives `cargo check` and `cargo clippy` a target folder of their own, the check lane `<workspace root>/target/check`, so that they run beside a build instead of waiting for Cargo's lock (mbx `docs/managed-targets.md`, section "Checks run beside builds"). The remote target is a plain folder, so the remote mbx never chooses the lane. The client therefore decides, before the call, whether local mbx would run the command in its lane, and then gives the remote Cargo the same folder. A local `cargo check` or `cargo clippy` after a remote one then finds the remote units in its lane.

The client follows the conditions of mbx 1.31.0 (`check_lane`, `crates/mbx/src/cli/cargo.rs:778-808`), the cheap ones first. `LaneCandidate` and `CargoRoots` in `offload-core` hold the decision:

1. Local mbx runs the Cargo of the call: `MBX_TARGET_DIR` is set, the same signal that the snapshot and the creation of a missing target folder use. Without local mbx, nothing changes.
2. The subcommand is `check`, `clippy`, or `c`, Cargo's built-in alias of `check`. The client finds it as mbx does (`cargo_subcommand_at`, `crates/mbx/src/cli/launch.rs:160-176`): the first argument that is no option, after the values of `--color`, `--config`, `-Z`, `-C`, and `--directory`. mbx also expands the aliases of the user, which it reads from the Cargo configuration files; Cargo offers no stable interface to them (`cargo config get` needs `-Z unstable-options`), so the client leaves such an alias out of the lane.
3. No folder is set by the environment: `CARGO_TARGET_DIR` and `CARGO_BUILD_TARGET_DIR` are unset or empty, and `CARGO_BUILD_BUILD_DIR` is unset.
4. Before the first `--`, the arguments name no `--target-dir`, no `-C` or `--directory`, and no `--config` that names a file, mentions `build-dir`, or sets `build.target-dir` or `include` (mbx: `target_dir_named_in`, `build_dir_named_in`, `cargo_config_may_set_target_dir`). With `-C`, a relative lane would count from another folder.
5. mbx places targets and gives lanes: `mbx settings get target.views` and `mbx settings get target.lanes` both print `true`. With `target.views` off, mbx places no target (`placement_candidate` and `place`, `crates/mbx/src/target.rs:791` and `target.rs:839`), and a target that mbx does not place gets no lane. mbx reads both settings from `MBX_TARGET_VIEWS`, `MBX_TARGET_LANES`, and its global configuration only, never from the `.mbx.toml` of a workspace (mbx `docs/configuration.md`, section "Workspace policy"), and the command prints that value. One call took 2 ms locally.
6. The local `cargo metadata --no-deps --format-version 1`, with the arguments of the command that move the workspace or the target folder (`TargetArgs`), names `target_directory` as `<workspace_root>/target`, and `build_directory`, when Cargo reports it, as the same folder. It runs the Cargo that started `cargo offload` (`CARGO`), as mbx does. It took 16 ms locally.
7. The workspace root lies in the worktree.

When all hold, the client inserts `--target-dir <lane>` right after the subcommand, where mbx puts it (`lane_cargo_arguments`, `crates/mbx/src/cli/cargo.rs:749-758`): `cargo clippy` passes its own options on to the `cargo check` that it runs. The lane is relative to the folder of the call, for example `target/check` at the workspace root or `../../target/check` two folders below it, so it names the same folder in every path method of the remote host. The report and the sync then follow the `--target-dir` of the command, as for any other (see [Target folder](#target-folder)): the remote `target/check` syncs into the local `target/check`, which is the lane in the mbx-managed local target. When the local `target` of the workspace is missing, the client creates it first the way it creates any missing `target` with local mbx, through `mbx adopt`, and then the lane below it, so local mbx keeps placing `target`.

A failed question, a failed `mbx` or `cargo metadata`, stops the call with an error before the remote call, because local mbx fails on the same question.

The client does not see what mbx reads from the Cargo configuration files: a `build.build-dir` that names the target folder itself, or a `build.target-dir` that names `<workspace root>/target`. Both are rare. In both cases mbx leaves the command out of the lane and the client does not, so the next local `check` or `clippy` builds again. A user alias of `check`, and a user alias that redefines `c`, give the same kind of rebuild. None of them gives a wrong result: local Cargo only builds again.

A remote `build`, `test`, or `run` does not use the lane, so it keeps writing `target/debug`. A target folder that holds `check/` as well lists the lane among its profile folders (see [What syncs](#what-syncs)), so the sync of a later build also brings the lane.

## What syncs

The client copies the profile folders of the remote target folder with one rsync call, `rsync -a -H -z --modify-window=-1`, into the local target folder, through the shared SSH connection. The remote target folder is the folder that Cargo named, below `ws/<worktree key>/src/`, a plain folder (see [The remote target folder](#the-remote-target-folder)). rsync follows a symbolic link at the top of the local target folder, so an mbx-managed local target works. Before rsync, the client copies the files whose content a sibling worktree of the same repository holds from there (see [Content shared across worktrees](#content-shared-across-worktrees)); rsync then skips them.

rsync skips a file whose size and time match the local one, and by default it compares whole seconds. The remote units carry the T of their call (see [Local file times on the remote host](#local-file-times-on-the-remote-host)), so without `--modify-window=-1`, which compares the nanoseconds as well (rsync 3.1.3 or later on the receiving side), a unit that two calls within one second wrote kept its old local output of the same size under the new time; the end-to-end test of the timestamp rule showed it (`lib-v1` instead of `lib-v2`).

The call also passes `--info=progress2` (rsync 3.1.0 or later on this machine) and reads the progress records on the standard output of rsync, for the dashboard (see [Dashboard](architecture.md#dashboard)). The first number of a record counts the bytes of the files that rsync has updated so far, before compression; it is not the number of bytes on the wire. rsync 3.4 prints it as a plain number (`3,005,000 100% …`), rsync 3.5 with a `B` after it (`3,005,000B 100% …`); the client reads both. A drawing of the progress line that the client cannot read, for example of a later rsync, never reaches the output: a record that rsync ends with a carriage return, or whose second word is a whole percentage after a word that starts with a digit. Any other record goes to the local standard output unchanged, so the plain output stays the same. The total is unknown: the percentage of rsync relates to all files of the transfer list, also the unchanged ones.

- A profile folder is a folder one or two levels below the target that holds Cargo's `.cargo-lock`: `target/<profile>/`, `target/<triple>/<profile>/`, and the mbx check lane `target/check/<profile>/`.
- Synced in each profile folder: `.fingerprint/`, `build/`, `deps/`, `examples/`, `.mbx-launcher-root`, `.mbx-build-script-shims/`, and the files in the profile root that are not hidden: the uplifted outputs.
- The two mbx entries still sync with the plain remote target of D-045. mbx installs a build-script launcher whenever the setting `build_script_execution` is on (default on), whatever the target placement (mbx 1.31.0: `install_build_script_shim`, `crates/mbx/src/rustc.rs:1799-1813`): it replaces `build-script-build` with a launcher whose first line names the pinned mbx in `<profile>/.mbx-build-script-shims/<id>/mbx`, and writes the path of the profile to `<profile>/.mbx-launcher-root` (`install_launcher`, `crates/mbx/src/build_script.rs:151-196`). A plain remote target holds both. A synced launcher needs the pinned binary, so without `.mbx-build-script-shims/` a build script that runs again locally fails (see [With mbx](#with-mbx)). Local mbx compares `.mbx-launcher-root` with the real path of the local profile and points the launchers at its own pinned binary when they differ (`repair_launchers`, `crates/mbx/src/target_seed.rs:416-455`). The synced record names the remote profile, so local mbx repairs the synced launchers; without it, a record that local mbx wrote earlier can name the local profile, and local mbx would keep launchers that name a path of the remote host.
- Synced at the top of the target folder: `CACHEDIR.TAG` when the remote target folder has one, and `doc/` without its hidden files, the output of `cargo doc`, but only when a call since the last finished sync wrote a doc unit (D-040). Otherwise the local `doc/` stays untouched, so a remote call without docs never replaces newer local pages. When it syncs, `doc/` syncs whole, like the uplifted files, because its pages belong to crates and not to units.
- A doc unit is a unit whose fingerprint folder holds a file whose name starts with `doc-`: Cargo names the fingerprint files of a unit `<flavor><kind>-<target>`, with the flavor `doc-` for `cargo doc` (`CompilationFiles::fingerprint_file_path`), in both layouts: `debug/.fingerprint/<name>-<hash>/doc-lib-<name>` with Cargo 1.97 and `debug/build/<name>/<hash>/fingerprint/doc-lib-<name>` with Cargo 1.100. The units belong to calls by the same mapping as all units (see [Timestamps](#timestamps)), so a doc unit of an interrupted call still brings `doc/` with the next sync.
- Not synced: `incremental/`, the other folders, and the hidden files of the profile root, among them Cargo's lock files `.cargo-lock`, `.cargo-build-lock`, and `.cargo-artifact-lock`. Outside the profile folders, `doc/`, and `CACHEDIR.TAG` nothing syncs, for example `.rustc_info.json` and `tmp/`.
- The client passes the filter rules on the standard input of rsync (`--filter='. -'`). The rules exclude everything outside the list, so rsync never touches it.
- The copy deletes no local file. A unit that the remote target lost stays locally.
- `-H` keeps the hard link between an uplifted binary and its output. The binary then travels once.
- When mbx manages the local target folder, it is a symbolic link into the mbx cache. rsync writes through the link.

Cargo 1.100 writes a new layout: each unit has one folder `build/<package>/<hash>/` with `fingerprint/`, `out/`, and `run/`, and the profile folder has no `.fingerprint/` and no `deps/`. Older Cargo writes the fingerprint of a unit to `.fingerprint/<name>-<hash>/` and its outputs to files named `*-<hash>` in `deps/`, `build/`, and `examples/`. The client handles both layouts.

The output of build scripts stays in the target. mbx moves `OUT_DIR` into its cache under the remote home by default, which does not exist on the local machine, so the dependent units rebuilt locally (dlint: `the file /home/ko1N/.cache/mbx/out-dirs/…/private.rs is missing`). The script runs Cargo with `MBX_SHARE_OUT_DIR=0` in every path method, after the dev shell (D-044); the variable wins over the mbx settings and the `.mbx.toml` of the workspace (mbx 1.31.0, `crates/mbx/src/config.rs:240` and `config.rs:1749`). `OUT_DIR` is then `build/<package>/<hash>/out/` of the unit, which syncs with the unit. On the remote host, crates that read `OUT_DIR` share less across checkouts.

### Build locks

The client holds the Cargo locks of each local profile folder of the copy, from before rsync starts until the times are set. A local Cargo command and the copy therefore never overlap. The client takes the same locks as Cargo 1.100, in the same order and mode, observed with `strace` on `cargo build`:

1. `.cargo-build-lock`, exclusive.
2. `.cargo-lock`, shared. Older Cargo takes only this lock, exclusive, which the shared lock excludes as well.
3. `.cargo-artifact-lock`, exclusive. `cargo check` does not take it.

The client takes the profile folders in sorted order and creates a missing folder and lock file, as Cargo does. With the same order, a local Cargo that waits for the copy never holds a lock that the copy waits for. When another process holds a lock, the client prints one line that names the lock and waits.

### Local target folder

When the local target folder does not exist, the client creates it before the copy:

- When mbx runs the Cargo of this call, mbx sets `MBX_TARGET_DIR` for the subcommands that its Cargo starts, `cargo offload` among them. When the folder is `target/` of a Cargo workspace (its parent holds `Cargo.toml`), the client creates it empty and runs `mbx adopt` on the workspace, which moves it into the mbx cache and leaves the link. The checkout stays under mbx management.
- Otherwise, the client creates a plain folder.

In practice, the mbx wrapper of Cargo creates the managed link before it starts `cargo offload`, so the first case occurs only when that link is gone.

Before the copy, the client writes a `CACHEDIR.TAG` with the signature of the Cache Directory Tagging Specification into the local target folder when it has none. Cargo writes the tag only into a target folder that Cargo itself creates; mbx creates its folders first, so neither a remote nor a local mbx target folder has one. With the tag, the snapshot recognizes every folder that the tool syncs into, also after the record names another folder.

## Content shared across worktrees

Several worktrees of one repository often hold the same outputs (D-019). The tool downloads each content once.

Local test on 2026-11-27: two worktrees at different paths, one with a changed source file, debug build of this repository.

| | Files | Bytes |
|---|---|---|
| `target/debug` of worktree 1 | 297 | 263,342,407 |
| Same path and same content in worktree 2 | 250 | 189,052,781 |

The files that differ are the changed crate, the binaries, and small files with absolute paths (`.d` files, `root-output`).

The sync of a target folder has three steps, in one call of D-011: the manifest comes with the target report, and the local copy needs no round trip.

1. Manifest: after the unit listing, the report lists each regular file of the copy (see [What syncs](#what-syncs): the synced folders, the uplifted files, and `.mbx-launcher-root` of each profile folder, `CACHEDIR.TAG`, and `doc/` without its hidden entries) as `file <hash> <size> <time> <path>`: the SHA-256 of its content, its size, its file time as `find -printf '%T@'` prints it, and its path relative to the target folder (see [Target report](transport.md#target-report)). The script runs with `LC_ALL=C` and leaves out a name with a byte outside printable ASCII or a `\`, which a line cannot carry or `sha256sum` escapes; rsync still copies such a file.
2. Local copy: before rsync, under the Cargo locks of the profile folders, the client copies from sibling worktrees each file of the manifest that the copy takes (the kept units and a `doc/` that does not sync stay out, as for rsync) and that the worktree lacks (see below).
3. Transfer: rsync transfers the remaining files, with delta transfer against the local file at the same path, and compression, as before. After the time step, the client records the files of the manifest in the index of the worktree.

The hash cache: the remote script keeps `ws/<worktree key>/hashes`, one line `<inode> <size> <mtime> <hash>` for each file of the last listing. A file whose inode, size, and file time match a line keeps its hash; only new or changed files go to `sha256sum`. Each listing writes the cache again with the files that it found, so the cache holds the files of the target and no more. The cache lies in the workspace, because the inodes of another workspace never match. On `hetzner` on 2026-12-01, `sha256sum` of all 376 files (144 MB) of the target of this repository took 85 ms, and the listing 3 ms.

The scope of the manifest: when the worktree has an index, the manifest lists only the files whose change time (ctime) is not before the oldest call marker, the rule of the units: the files that changed since the last finished sync. The index holds the files of the earlier syncs. Without an index, or with one that does not parse, the manifest lists every file, so the first sync of a worktree builds a whole index. The client decides the scope before the call, from its own index.

The index: the client keeps one file for each local worktree in `target-index/<repository key>/<worktree key>` of its state folder (see [Local layout](architecture.md#local-layout)): the absolute worktree path, then one line `<hash> <size> <time in nanoseconds> <path relative to the worktree>` for each file that a finished sync left, with the size and time that the file had after the time step. A file of another format or that does not parse counts as no index and is replaced, without a migration. Each update first drops every entry whose file no longer has the size and time of the entry, so the index holds only files of the local target whose content it knows; it grows with the files of the target. The index of a worktree whose folder no longer exists is removed when a sibling reads it.

The copy decision for a file of the manifest (`CopyDecision` in `offload-core`):

- The local file has the size and time of the manifest: rsync skips it.
- The own index knows the content of the manifest at that path, and the file still has the stamp of its entry: rsync only sets its time, and its delta sends no data.
- An empty file, or a content that no sibling index knows: rsync transfers it.
- Else the client copies it from the first sibling file with that hash and size, in a temporary file next to the destination, which then replaces the destination. The sibling file counts only while it has the size and time of its index entry, before and after the copy; a sibling file that changed, for example after a local edit and a local build in that worktree, is skipped, and rsync transfers the file. A copy is a reflink (`FICLONE`) where the filesystem supports it, else a plain copy. It is never a hard link: mbx shows that shared hard links across checkouts make Cargo rebuild in the other checkout. The copy gets the permissions of the sibling file and the remote file time of the manifest, the time that rsync would give it, so the quick check of rsync skips it; then the time step gives the files of the written units their T, as after rsync (D-039).

A local edit in one worktree changes the content of its units, so their hashes differ from those of a clean sibling, and the sibling gets them from rsync. Files with the same content are copied whatever their worktree built them from: the fingerprint files of a unit do not hold the source content, so a clean worktree may take them from an edited one, which is the same bytes.

Locks: the copy and the record run under the Cargo locks of the destination, as rsync does. The indexes of a repository have one lock file, `target-index/<repository key>/lock`. A sync holds it while it reads the indexes and while it updates its own index, a few milliseconds each, so two syncs of the same worktree, for example a build and a check in the mbx check lane, never lose each other's entries. The copy itself runs without it.

On the dashboard, the local copy has its own phase `local copy`, with the bytes copied of the bytes planned, between the build and the target sync; it shows only while it runs. The target sync then shows the bytes that came from sibling worktrees next to the bytes of rsync (D-042).

Results on `hetzner` on 2026-12-01, a debug build, the first sync of each worktree (rsync with `--stats`; the copied bytes from the dashboard state):

| Project | Worktree | rsync files | rsync file bytes | rsync bytes received | rsync time | Copied from siblings |
|---|---|---|---|---|---|---|
| Scratch mbx flake, 2 crates, 40 units | first, no sibling | 414 | 174,189,235 | 42,970,287 | 3,539 ms | 0 |
| | second | 80 | 47,840,591 | 11,178,277 | 1,060 ms | 126,348,809 |
| This repository at 7215837, 39 units | first, no sibling | 375 | 134,881,524 | 39,913,689 | 3,293 ms | 0 |
| | second | 68 | 25,768,767 | 6,628,753 | 701 ms | 109,112,757 |

Local `cargo build -v` afterwards reported only `Fresh` in all four worktrees (40 and 39 units). The files that still differ are the workspace units and the binaries, the `.d` files, the unit of `serde_core`, whose build script writes to `OUT_DIR` and whose rlib names that absolute folder below the worktree (`…/proj2/target/debug/build/serde_core/a75b9826cbb00e70/out/private.rs`, D-044), and units that depend on it, such as `serde_json` and `toml`, whose rlibs differ without naming the path. A third worktree of the scratch project whose only sibling held a local edit of `s11lib` got `libs11lib.rlib` from rsync, with the hash of its own remote build (`53255cc5…`, the edited sibling `2059688e…`), printed the unedited message, and was `Fresh`.

Remaining gaps:

- After a local `cargo clean`, the index keeps an entry only for the files that change on the remote host; the others come back with rsync but stay out of the index until they change remotely. Deleting the index file of the worktree makes the next manifest list every file.
- A manifest of every file costs one line of about 170 bytes for each file of the target in the report, once for each worktree.

## Timestamps

Cargo compares the time of each workspace source with the time of the dep-info file in the fingerprint folder of its unit. It compares the files that a build script generated in `OUT_DIR` and listed in the dep-info file, and `run/stdout` of a build script with `rerun-if-changed`, with the dep-info file as well (Cargo 1.100: `find_stale_file`, `src/compiler/fingerprint/mod.rs`, fresh when a file is not newer than the dep-info file). Each unit therefore gets T of the call that built it, on all of its files: the local time right before the snapshot of that call (D-039).

1. Call markers: before Cargo starts, the remote script creates a file `ws/<worktree key>/calls/<T>`, named by the T of the call that the client sends, that holds T in the form of `touch -d` (see [Local file times on the remote host](#local-file-times-on-the-remote-host)). Its remote file time is the remote start of the call.
2. Report: after Cargo exits, the report lists every marker with its file time, each unit that the remote host gave the T of a call with that call (see [Local file times on the remote host](#local-file-times-on-the-remote-host)), and every fingerprint file of the other units whose change time (ctime) is not before the oldest marker, as its unit folder and its ctime (see [Target report](transport.md#target-report)). The ctime and not the modification time, because the remote host sets the modification time of the units to T as well (D-043); the ctime stays on the remote clock.
3. Mapping: the client gives each reported unit the T of the newest marker whose file time is not after the newest fingerprint file of the unit (`unit_call_times` in `offload-core`). These units sync whole, and the client then sets the time of every file of each of them to its T: every file below `build/<package>/<hash>/` in the build-dir layout, and in the older layout every file below `.fingerprint/<name>-<hash>/` and every file named `*-<hash>` or `*-<hash>.*` in `deps/`, `build/`, and `examples/`, the folders among them whole. The client reads each of these three folders once for each profile folder and follows no symbolic link. With T only on the fingerprint folder, the generated `out/gen.rs` kept its remote time, which lies after T, and local Cargo reported `Dirty gen: the file …/out/gen.rs has changed`.
4. A unit older than all markers that exists locally stays as it is: its fingerprint, its outputs, and their times. The client excludes it from the copy.
5. A unit older than all markers that does not exist locally syncs whole with the remote times.
6. Pruning: after a finished sync (the copy and the time step), the client records the T of the call in `target-sync/<worktree key>` in the local state folder. The next call removes the markers up to that T before it creates its own. A failed or interrupted sync records nothing, so its markers stay and the next sync gives those units their own T. A call whose target folder lies outside the worktree records its T as well, because nothing of it syncs. The marker count is the number of calls since the last finished sync; it is no tunable limit.

- A local edit before the snapshot is part of the remote build. Its source is older than T, so Cargo keeps the unit.
- A local edit after the snapshot is newer than T. Cargo rebuilds that unit, which is correct.
- The remote clock does not matter for the mapping: markers and units are compared on the remote clock, and only T reaches the local files.
- The rule works on whole units. With single fingerprint files, a unit that local Cargo rebuilt after an edit would keep its local fingerprint while the copy replaced its outputs with the older remote outputs, and local Cargo would report `Fresh` with stale outputs.

Why not every fingerprint file gets T: `cargo offload test`, then an edit, then `cargo offload build`. The build does not write the test units. If they got the T of the build, which is newer than the edit, a local `cargo test` would report `Fresh` and run a stale test binary. With the rule, the test units keep the T of the test call, which is older than the edit, so local Cargo builds them again.

rsync cannot keep the time of an unchanged file that it compares, because `-t` also sets the time of an up-to-date file. The client therefore excludes the kept units from the copy instead.

A call whose sync never happened, for example after Ctrl-C or a lost connection, keeps its marker. The next sync maps the units of that call to its T, so local Cargo neither rebuilds them nor treats them as built by a later call.

Remaining gaps:

- A unit older than all markers that does not exist locally, for example after a local `cargo clean`, arrives with the time that the remote host gave it: the T of its call, or the remote build time for a unit that a call of the tool before D-043 built. In the second case, a local edit made exactly during that earlier remote build can look fresh.
- The uplifted files in the profile root always sync, because local Cargo links them again for fresh units. After a local rebuild of a unit outside the current command, the uplifted file (for example `target/debug/foo`) holds the remote output until the next local Cargo call; running that file directly, without Cargo, runs the older build.
- When `doc/` syncs, it syncs whole. After a local `cargo doc` of an edit to one crate, a remote `cargo doc` of another crate brings back the older remote pages of the first crate, while its doc unit keeps its local fingerprint, so a local `cargo doc` reports it fresh and keeps the older pages until the crate changes again. Cargo 1.100 rebuilds a doc unit whose pages are missing, so a missing `doc/` is never reported fresh.

### Local file times on the remote host

For a path package, Cargo puts the newest time of the package files into the fingerprint of some units: doc units, and build-script runs whose last run printed neither `rerun-if-changed` nor `rerun-if-env-changed` (Cargo 1.100: `LocalFingerprint::Precalculated`, the value `"<secs>.<nanos>s (<relative path>)"` from `last_modified_file` in `src/sources/path.rs`). The value is part of the fingerprint hash, so these units stay `Fresh` locally after a sync only when remote Cargo saw the same newest file with the same time. The remote host therefore works in the local file times (D-043):

1. Times in the snapshot: the snapshot carries the local time, in nanoseconds, of each new or changed file, or of all files (see [Snapshot](sync.md#snapshot)). After the checkout, the remote script sets each file to its time with `touch -c -m -d <YYYY-MM-DDThh:mm:SS.nnnnnnnnnZ>`, the form of POSIX `touch -d` (POSIX.1-2017, `touch`). Files that share a time are split into batches of at most 128 KiB of path argument text, one `touch` per batch; an individually longer path gets a batch of its own (D-056). GNU coreutils 9.12 on `hetzner` and uutils `touch` 0.8.0 locally set the exact nanosecond.
2. The `.git` file: Cargo lists the package files through git when the package's `Cargo.toml` is in the git index (`discover_gix_repo` and `list_files_gix`): tracked files and untracked files that git does not ignore. Without git it walks the folder and leaves out every path that starts with `.` (`list_files_walk`). The remote work tree therefore holds a `.git` file, `gitdir: <workspace>/git`, with the absolute path of the workspace, which the namespace shows at the same path and which the direct and the unmirrored method use as they are. `ws/<worktree key>/git/` is a repository of its own: `HEAD` names the snapshot, `config` says `bare = false`, `objects/info/alternates` names the objects of `repo.git` by a relative path, and its `index` is the index of the work tree, which the checkout writes. A folder of `git worktree` does not work: it reads the configuration of the bare `repo.git`, and Cargo then fails with `did not expect repo at … to be bare`. git never stores a path `.git` in a tree, so the `.git` file is in no snapshot, and the checkout keeps it; the script writes it after each checkout anyway.
3. Remote unit times: after Cargo exits, the remote script gives every file of each unit that this call wrote the T of the call, by the same grouping into units and the same whole-unit rule as the client (the shell function `settle_units` that `offload-core` generates from the constants of the unit layout), and records each such unit with T in `ws/<worktree key>/settled-units`. A unit of a call is a unit with a fingerprint file whose ctime is not before the marker of the call, unless the record names it and its fingerprint files still hold the recorded T: such a unit belongs to the call of the record, whatever its ctime. When Cargo writes a recorded unit again, its fingerprint files get a time of the remote clock, which is not the recorded T, so the unit counts for the new call. The record keeps one line for each unit, the last. `ws/<worktree key>/settled` lists the calls whose units have their T, and `ws/<worktree key>/target` names the target folder of the last report. A call that ended before this step, for example after Ctrl-C, gets it at the start of the next call, after the marker of that next call and before its Cargo, in the target folder of the last report; with several such calls, the newest goes first, so its record keeps its units out of the older ones. The records, not the order of the clock, keep the recorded units apart: setting the times moves their ctime after the marker of the new call, and a remote clock that went back since the record does not move them to another call. Nothing waits for the clock. Only the units of a call that ended before its own step are found by the order of ctime and markers, as before D-043.

The unit times matter for remote Cargo itself: an edit made locally during an earlier remote build reaches the remote host with its local time, which lies after the T of that build but can lie before the remote build time. With the remote build times, remote Cargo would take the stale unit for fresh; with T it builds it again.

The times of the client reach the remote host in the script of the call, so the call shape of D-011 stays. Within the current workspace layout, a work tree whose `ws/<worktree key>/version` is missing or holds another file-time format has not had the local times of all files in the current format; the script then answers `stale times` to a call that carries only the changed times, and the client sends the times of all files once. The client sends them at once when the host confirmed no snapshot of this worktree. A workspace of another layout version is instead deleted and created fresh before this check (D-055); no old `ws/<worktree key>/index` moves into `git/`.

Remaining risks:

- Ties: when several files of a package share the newest time, Cargo names the one that the filesystem lists first. gix walks each folder unsorted, and the order differs between filesystems; with the same files and times, Cargo 1.100 named `z.txt` locally, `README.md` in `/var/tmp` on `hetzner`, and `m.txt` in `~/.cache` on `hetzner`. Such a unit rebuilds locally once, until the next edit in that package gives it a single newest file. Ties are common right after a clone, a checkout, a rebase, or a formatter run, which write many files within one clock tick. The tool does not break ties, because that would copy private behavior of Cargo and gix.
- An untracked `Cargo.lock`: local Cargo leaves an untracked `Cargo.lock` out of the listing, while the remote index tracks it as a file of the snapshot. When it is the newest file of the package, the unit rebuilds locally.
- Build scripts that call git see the snapshot commit of the tool with the message `cargo-offload snapshot` as `HEAD`, not the local `HEAD`, and a clean work tree.
- The remote host loses its own protection against backdated file times, the same weakness that local Cargo has: a file that changes content but gets an older time looks unchanged to Cargo on both sides.
- A file changed between a snapshot and an apply that never happened, for example a call that ended before the pack reached the host, is no longer new or changed for the next snapshot. It reaches the remote host with the time of its checkout there, so the unit rebuilds locally.
- A path that is not UTF-8, a file that is no regular file, and a time before 1970 carry no time; such a file keeps the time of its remote checkout.
- The units of an interrupted call get their T in the target folder of the last report; a call that used another target folder and ended before its report keeps the remote build times in that folder.

### Cargo build settings

Remote Cargo sees the client's `CI`, `CARGO_INCREMENTAL`, and every `CARGO_PROFILE_*` variable, with the same value (D-059). The fixed names and the profile family are defined together in `CargoBuildEnv` in `offload-core`. These settings apply to the Cargo command, the `cargo metadata` of its target report, the mbx check lane, and the remote build of `run`, in both Nix and plain mode.

The remote script first clears `CI`, `CARGO_INCREMENTAL`, and every inherited `CARGO_PROFILE_*` variable, so the login environment of the host cannot add a setting that is unset locally. It then applies each forwarded value with the same shell quoting as the other command values. A selected value that is not UTF-8 or contains a control character, including NUL, stops the call with an error that names the variable but not its value. D-046 does not warn about these names as differing tracked variables.

### Tracked environment

A build script that prints `cargo:rerun-if-env-changed=<name>` makes Cargo record the value of that variable in the fingerprint of the build-script run; local Cargo runs the build script again when its own value differs. The dev shell is the same on both sides, but an outer environment, for example a global `CPATH` from the home-manager configuration, reaches the local Cargo and not the remote one (D-046).

After a finished copy, the client reads the JSON fingerprint of each build-script run among the units that the report names as written (`run-*.json` in their fingerprint folders) and compares each tracked variable with its own environment. It prints one line on standard error for each variable that differs, also when it is unset on one side, with the packages whose build scripts track it:

```text
cargo-offload: `CPATH` differs between the remote host and this environment, so local Cargo runs the build scripts of tree-sitter-rust, tree-sitter-sqlite3 again
```

- The line never shows a value.
- The format is Cargo's: `{"RerunIfEnvChanged":{"var":"<name>","val":<string or null>}}` in the list `local` (Cargo 1.100: `LocalFingerprint`, `src/compiler/fingerprint/mod.rs:815-861`). Cargo reads the value with `std::env::var(name).ok()`, so a value that is not UTF-8 counts as unset; the client does the same.
- A fingerprint that the client cannot read gives one line with the reason; the sync stays valid.
- A variable that the `[env]` table of a Cargo configuration sets is compared with the environment of the client, so it can give a line although local Cargo takes the same value from the configuration.
- `BuildScriptEnv` in `offload-core` holds the comparison, so `cargo offload doctor` can show the same check.

## Free-space floor

The remote targets of the workspaces of a user can fill the disk of the host. After each Cargo call, the remote host keeps a free-space floor (D-048):

- The floor is 10 % of the capacity of the disk that holds `~/.cache/cargo-offload`, at least 5 GiB and at most 50 GiB, the rule of `gc.min_free_size` of mbx. The script reads the capacity and the free space for the user (`Available`) with POSIX `df -P -k`. On `hetzner`, a 1.5 TiB disk, the floor is 50 GiB.
- After Cargo and the target report, the script starts the check detached and exits at once: `setsid sh -c <check>`, else `nohup sh -c <check>` on a host without `setsid`, with standard input, output, and error on `/dev/null` and descriptors 3 to 9 closed. The check therefore delays neither the exit code nor the end of the SSH session and holds no lock of the call. With `setsid` it runs in its own session, so neither a stop of the call nor the watcher of a later call reaches it. Known limit: without `setsid`, the `nohup` fallback stays in the call's process group.
- One check runs at a time: the check takes `floor-lock` without a wait and ends when another check holds it.
- While the free space is below the floor, the check deletes whole target folders of other workspaces of the same user, the least recently used first by `last-use`, and measures the free space again after each one. The target folder of a workspace is the folder that its last report named (`ws/<worktree key>/target`), only when it lies inside its work tree. The check never deletes the target of the current call, and never the target of a workspace whose lock another process holds: it takes the lock without a wait and holds it while it deletes, so no call of that workspace starts during the deletion. A later call of that workspace builds its target again.
- When the check cannot reach the floor, for example because other data fills the disk, it writes the free space and the floor into `below-floor-v1`. The next Cargo call then prints one warning line on standard error after the output of Cargo: `cargo-offload: the disk of the remote host has 3.2 GiB free, below the floor of 50.0 GiB; deleting the target folders of the other workspaces did not free enough`. A check that finds the floor held removes the record.
- `cargo offload gc` applies the same rule at once, with no current workspace, and prints each target folder that it deletes (see [Housekeeping](architecture.md#housekeeping)).

The check deletes only folders of the tool, so the floor cannot always hold. On a disk that other data fills, each call deletes the other targets of the user and prints the warning (D-048).

## Cross-system use

Version 1 supports a Linux client with a Linux host. Cross-system use is a deferred follow-up (D-025).

When the Nix system of the remote host differs from the system of the client, the client does not sync. After the output of Cargo, it prints one line that the target stays on the remote host. The script of such a call has no target report.

Gate before cross-system support ships: test on a macOS client whether a synced `target/<triple>/` stays `Fresh`. Cargo puts the `host:` line of `rustc -vV` into each fingerprint, so a macOS client probably rebuilds it [inference]. If so, cross-system calls copy only the final artifacts into `target/<triple>/<profile>/`.

## Local run

`cargo offload run [args] [-- program args]` and its alias `r` split the arguments at the first `--`. The client runs `cargo build <args>` on the remote host and syncs the target. When the build succeeds, it runs `cargo run <args> -- <program args>` locally, with `cargo` from `PATH`, and exits with its exit code. Without a `--`, the local command has none either. Local Cargo finds every unit fresh and starts the program.

- When the remote build fails, the client syncs and exits with the exit code of Cargo unless the target sync fails (exit 74, see [Exit code](#exit-code)). It does not run the program.
- In Nix mode, the local dev shell provides the store paths that the binary uses, because both sides use the same `flake.lock`.
- When the local system differs from the remote system, `run` stops with a clear error before the remote call (D-006).

## Spike results

All tests ran on 2026-11-27 from the local machine to `hetzner`, over one ControlMaster. The project was the old root package of this repository: 37 units, debug build.

- The remote build ran in the namespace of [Same paths](#same-paths), with `CARGO_HOME=/home/patrick/.cargo` mirrored to a scratch folder.
- The local scratch checkout used the real local `CARGO_HOME` and the same flake as the remote side.
- rsync options, unless a row says otherwise: `rsync -a -H -z --delete --stats --exclude=/debug/incremental/ --exclude=/debug/.cargo-lock`.
- `-H` is necessary. Cargo hard-links the binary in `debug/` to its copy in `debug/deps/`. Without `-H`, the first transfer was 69,825,270 bytes instead of 57,715,701 bytes.

### Remote build to local Fresh, without mbx

Dev shell of this repository (cargo 1.88.0), `MBX_DISABLE=1` on both sides.

- Remote `cargo build` compiled 37 units in 6.2 s, with crate downloads.
- Remote `target/debug`: 434 files, 277,374,550 bytes. Without `incremental/`: 298 files, 263,344,776 bytes.
- After a plain `rsync -a` into a new checkout, local `cargo build -v` gave 36 `Fresh` and 1 `Dirty`. The local sources were newer than the remote build:

```text
Dirty cargo-offload v0.1.0 (/tmp/co-spike/local-i): the file `src/main.rs` has changed (1795773538.368177534s, 9s after last build at 1795773529.955453150s)
```

### Timestamps

Cargo compares the time of each workspace source with the time of the files in `.fingerprint/`. It does not compare with the output files.

| Times in the local `target/` | Local sources | Local `cargo build -v` |
|---|---|---|
| All files at T, T newer than the sources | Older than T | 37 `Fresh` |
| All files at T | `src/main.rs` at T + 60 s | 36 `Fresh`, 1 `Dirty`: "the file `src/main.rs` has changed (1795773635.000000000s, 1m after last build at 1795773575.000000000s)" |
| All files at T, T 1 hour older than the sources | Newer than T | 36 `Fresh`, 1 `Dirty`: "the file `src/cli.rs` has changed (1795773538.368632548s, 1h after last build at 1795769938.000000000s)" |
| Remote times kept | Older than the remote build | 37 `Fresh` |
| Outputs at T - 3600 s, `.fingerprint/` at T | T - 600 s | 37 `Fresh` |
| Outputs at T, `.fingerprint/` at T - 3600 s | T - 7200 s | 37 `Fresh` |
| Outputs at T, `.fingerprint/` at T - 3600 s | T - 600 s | 36 `Fresh`, 1 `Dirty`: "the file `src/main.rs` has changed (1795773201.000000000s, 50m after last build at 1795770201.000000000s)" |

- Only the workspace crate rebuilds. Registry crates do not use file times.
- With remote times kept, a local source that differs from the remote build input was still `Fresh`, because it was older than the remote outputs.

### Sync cost of each timestamp rule

Each rule ran 3 times. "Sent" is the data from the local machine, mostly rsync block checksums. "Received" is the data from the remote host.

No change on the remote side:

| Rule | Wall time | Sent | Received | Files transferred |
|---|---|---|---|---|
| V1: keep remote times (`-a`) | 222, 201, 201 ms | 196, 141, 141 B | 14,695, 13,981, 13,985 B | 2, 0, 0 |
| V2: all local times rewritten to T before the sync | 523, 1,024, 503 ms | 519,626 B each | 26,116, 25,584, 25,580 B | 295 each |
| V2 with `--checksum` | 302, 298, 302 ms | 1,204 B each | 19,780, 19,780, 19,784 B | 0 each |
| D: keep remote times, then rewrite only `.fingerprint/` to T | 304, 284, 282 ms | 4,543, 4,487, 4,487 B | 20,891, 20,283, 20,283 B | 168, 166, 166 |

One code line added to `src/main.rs` on the remote side and built there, before each sync:

| Rule | Wall time | Sent | Received | Files transferred |
|---|---|---|---|---|
| V1 | 884, 563, 563 ms | 519,626, 42,980, 42,980 B | 3,711,223, 3,697,004, 3,698,474 B | 295, 7, 7 |
| V2 | 785, 743, 743 ms | 519,551, 519,551, 519,464 B | 3,712,384, 3,709,119, 3,708,257 B | 292, 292, 289 |
| V2 with `--checksum` | 583, 623, 624 ms | 43,898 B each | 3,702,425, 3,700,873, 3,704,791 B | 2 each |
| D | 623, 623, 603 ms | 47,166, 47,110, 47,166 B | 3,702,331, 3,702,639, 3,702,581 B | 167, 165, 167 |

- The first V1 run with a change started from local times at T, so it behaved like V2.
- The first full transfer was 53,015,413 bytes in 4.36 s. Local Cargo then gave 37 `Fresh`.
- V2 sends a block checksum for each file and reads every byte on both sides. Its cost grows with the size of `target/`.
- `--checksum` reads and hashes every byte on both sides on each sync. Its cost also grows with the size of `target/`.
- `--size-only` is not safe. After one code change, `--checksum` found 5 changed files and `--size-only` found 4. Fingerprint files keep their size when their content changes.
- D rewrites only the small files in `.fingerprint/`. Its cost grows with the number of units, not with the bytes. Local Cargo gave 37 `Fresh` after D. An edit after T gave `Dirty` for that crate only.

Options for the timestamp rule:

1. D: keep remote times on transfer, then set the files in `.fingerprint/` to T. Recommended: it keeps the correctness of T and the quick check of rsync.
2. V2: set all files to T. Correct, but each sync reads all of `target/` on both sides.
3. V1: keep remote times. Cheapest, but a local edit between the snapshot and the end of the remote build can look older than the outputs. The remote clock also matters.

### Which target paths must sync

Each row synced into a new checkout, set all files to T, and ran local `cargo build -v`:

| Excluded | Received | Local result |
|---|---|---|
| Nothing | 57,715,701 B | 37 `Fresh` |
| `debug/incremental/`, `debug/.cargo-lock` | 53,015,410 B | 37 `Fresh` |
| Also `debug/offload`, `debug/offload.d`, `.rustc_info.json`, `CACHEDIR.TAG` | 53,014,454 B | 37 `Fresh`. Cargo created the binary link in `debug/` again. |
| `debug/deps/*.d`, with the first exclusions | 53,000,617 B | 37 `Fresh` |
| `debug/build/`, with the first exclusions | 50,075,250 B | 25 `Fresh`, 12 `Dirty`: "stale, unknown reason" |
| `debug/.fingerprint/`, with the first exclusions | 52,992,847 B | 0 `Fresh`, 37 `Compiling` |

- Necessary: `.fingerprint/`, `build/`, and `deps/`. With mbx, also `.mbx-launcher-root` and `.mbx-build-script-shims/`. See [With mbx](#with-mbx).
- Not necessary: `incremental/`, `.cargo-lock`, the uplifted files in the profile root, `.rustc_info.json`, and `CACHEDIR.TAG`. The uplifted files cost nothing with `-H`.
- `examples/` was empty in this project. Examples were not tested.

### With mbx

Throwaway flake with mbx 1.31.0 from `github:jdx/mr-boxington/v1.31.0` and cargo, rustc, and clippy 1.95.0. Both sides used the same `flake.lock` and got the same mbx store path. Each side used its own `MBX_CACHE_DIR`.

Remote, in a new mbx cache:

| Command | Result |
|---|---|
| `cargo build` | 9.94 s. `mbx[cache]: 0 hits, 0 misses, 43 not looked up, 2 bypassed; 0 B downloaded, 0 B uploaded, 186.9 MiB stored locally` |
| `cargo check` | 3.30 s. `mbx[cache]: 13 hits, 0 misses, 30 not looked up; 0 B downloaded, 0 B uploaded, 19.6 MiB stored locally` |
| `cargo clippy` | 0.40 s. `mbx[cache]: 0 hits, 0 misses, 1 not looked up; 0 B downloaded, 0 B uploaded, 18.0 KiB stored locally` |

- mbx makes `target` a link into its cache. `check` and `clippy` write to the check lane `target/check/debug/`, with its own `.fingerprint/`. `build` writes to `target/debug/`.
- Synced target, without `incremental/` and lock files: 589 files and 121 folders, 312,096,833 bytes. The first transfer received 76,993,532 bytes.
- `stat -c '%a %h'` on the remote host and locally after the sync: `libanyhow-*.rlib` was `644 1`. `debug/offload` was `755 2`, a hard link to `debug/deps/offload-*`.
- A remote build with 43 cache hits also gave `644 1` files. A local build with 43 hits gave `644 1` files with new inodes. mbx copied the cache objects and did not link them.
- No command failed with "output file ... is not writeable". rsync replaces each file with a new inode.

Local results:

| Local `target/` | After the sync | Result |
|---|---|---|
| Managed by local mbx (link into the local mbx cache) | `cargo build -v` | 37 `Fresh` |
| Managed by local mbx | `cargo check -v` | 37 `Fresh`, from the synced check lane |
| Managed by local mbx | `cargo clippy -v` | 37 `Fresh` |
| Managed by local mbx | One line added to `src/main.rs`, then `cargo build -v` and `cargo check -v` | Success. 36 `Fresh`, 1 `Dirty` each time |
| Plain folder | `cargo build -v` | 37 `Fresh` |
| Plain folder | `cargo check -v` | 7 `Fresh`, 30 `Checking`. Without a managed target, mbx uses no check lane, so the synced check lane is not used. |
| Plain folder | One line added, then `cargo build -v` | Success. 1 `Compiling` |

mbx wraps each build script in a shim. On the remote host, the first line of each shim names the remote path: `#!/home/ko1N/.cache/cargo-offload-spike/j/src/target/debug/.mbx-build-script-shims/669f2efcbbd298fc/mbx`. A build script that runs again locally uses that shim:

| Local `target/` | Synced `.mbx-*` files | `RUSTC_BOOTSTRAP=1 cargo build -v` (2 build scripts run again) |
|---|---|---|
| Managed by local mbx | Yes | Success. Local mbx saw the remote path in `.mbx-launcher-root` and wrote local shims (`#!/bin/sh`). |
| Managed by local mbx | No (`--exclude='.mbx-*'`) | Failure |
| Plain folder | Yes | Failure |

The failure text:

```text
error: failed to run custom build command for `proc-macro2 v1.0.95`

Caused by:
  could not execute process `/tmp/co-spike/l_j4/target/debug/build/proc-macro2-49f89192e3f37947/build-script-build` (never executed)

Caused by:
  No such file or directory (os error 2)
```

With mbx, the local `target/` must therefore be managed by local mbx, and the sync must include `.mbx-launcher-root` and `.mbx-build-script-shims/`.

### Full path mirroring

Tested on 2026-11-27. The namespace of [Same paths](#same-paths) also showed the remote work tree at the absolute path of the local checkout. `CARGO_HOME` stayed mirrored at `/home/patrick/.cargo`.

- The local checkout was `/home/patrick/offload-mirror-test/project`. It held the old root package of this repository.
- In the namespace, the script created that path in the `tmpfs` on `/home`. It then bound the remote work tree there with `mount --rbind`, and ran Cargo with that path as the working folder.
- Both sides used the throwaway mbx flake of [With mbx](#with-mbx), with the same `flake.lock`: dev shell `/nix/store/cmah39gl0irrzsdi03s05drk388bqx6c-nix-shell.drv`, mbx `/nix/store/ixb66qiizp2kv64sbk73q7h34x8lnrnv-mbx-1.31.0`.
- The sync used rule D: keep the remote times, then set `.fingerprint/` to T. It included `.mbx-launcher-root` and `.mbx-build-script-shims/`, and excluded `incremental/` and `.cargo-lock`.

Paths in the remote target after the remote build:

| File | Content |
|---|---|
| `debug/offload.d` | `/home/patrick/offload-mirror-test/project/target/debug/offload: /home/patrick/offload-mirror-test/project/src/args.rs /home/patrick/offload-mirror-test/project/src/cli.rs ...` |
| `debug/build/anyhow-f0eb1ec2b795a411/root-output` | `/home/patrick/offload-mirror-test/project/target/debug/build/anyhow-f0eb1ec2b795a411/out` |
| First line of a build-script shim | `#!/home/patrick/offload-mirror-test/project/target/debug/.mbx-build-script-shims/669f2efcbbd298fc/mbx` |
| `debug/.mbx-launcher-root` | `/home/ko1N/.cache/cargo-offload-spike/m/mbx-cache/targets/v1/1aba7cea81fe3338615c79a7b625cca86fe1bbec4737b110fb023cb8c4eec8d5/debug` |

- `.mbx-launcher-root` was the only text file in the target that named `/home/ko1N`. It names the remote mbx cache.
- mbx derives the name of the managed target folder from the workspace path. The local managed target got the same name, `1aba7cea…`.

Local results:

| Local `target/` | Command | Result |
|---|---|---|
| Plain folder | `cargo build -v` | 37 `Fresh` |
| Plain folder | `RUSTC_BOOTSTRAP=1 cargo build -v` | Success. 2 build scripts ran through the synced shims. 25 `Fresh`, 12 `Dirty` ("the env variable RUSTC_BOOTSTRAP changed", and the dependents). |
| Managed by local mbx | `cargo build -v` | 37 `Fresh` |
| Managed by local mbx | `RUSTC_BOOTSTRAP=1 cargo build -v` | Success. Same counts. Local mbx wrote local shims (`#!/bin/sh`). |

The plain-folder case failed without path mirroring. With path mirroring, the shim path is valid on the local machine.

Debug information of the synced binary (`debug/offload`, same SHA-256 on both sides):

- `readelf --debug-dump=info`: 8 compile units have `DW_AT_comp_dir` `/home/patrick/offload-mirror-test/project`. The registry crates have `/home/patrick/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/<crate>`.
- `readelf --debug-dump=line`: the line tables name only `/rustc/59807616e1fa2540724bfbac14d7976d7e4a3860` and the local registry folder as absolute folders. Workspace files are relative to `DW_AT_comp_dir`.
- `strings`: 0 occurrences of `/home/ko1N`.
- `RUNPATH` holds `/home/patrick/offload-mirror-test/project/outputs/out/lib` first. The Nix dev shell sets `out` from the working folder. Without mirroring, this entry names a remote path.

Two remote workspaces of the same commit, mounted at two local-style paths (`.../project` and `.../project2`), shared one mbx cache:

| Workspace | Result |
|---|---|
| `/home/patrick/offload-mirror-test/project` | 10.16 s. `mbx[cache]: 0 hits, 0 misses, 43 not looked up, 2 bypassed; 0 B downloaded, 0 B uploaded, 186.9 MiB stored locally` |
| `/home/patrick/offload-mirror-test/project2` | 0.40 s. `mbx[cache]: 43 hits, 0 misses; 0 B downloaded, 0 B uploaded, 0 B stored locally` |

Paths outside `/home`, for example `/Users/<name>/...` of a macOS client or `/tmp/...`:

- The namespace cannot create a folder in the real root folder: `mkdir /Users` failed with `Permission denied`. `chroot` is not sufficient either. After `chroot`, `unshare --user` failed with `unshare: unshare failed: Operation not permitted`. The kernel refuses a new user namespace in a `chroot`.
- A new root works. The script mounts a `tmpfs`, adds one recursive bind for each folder in `/`, copies the symbolic links in `/` (for example `/bin`), and creates the missing path. Then it runs `pivot_root`, unmounts the old root, and runs `unshare --user --map-user=<uid> --map-group=<gid>`.
- Tested on `hetzner` with `/Users/patrick/offload-mirror-test/project`: `pwd` printed that path, the user was `ko1N`, and `nix develop` with `cargo build -v` worked. `offload.d` named `/Users/patrick/offload-mirror-test/project/src/main.rs`.
- That test did not mirror `CARGO_HOME`, so all 37 units were `Dirty`. It proves only the mount layout.
