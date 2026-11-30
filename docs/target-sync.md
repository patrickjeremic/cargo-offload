# Target sync

## Goal

A remote build counts as a local build (D-015). After each remote Cargo command, the local `target/` holds the same state as the remote `target/`. Local Cargo, rust-analyzer, and debuggers then continue without a rebuild.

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
- Its work tree is at the path of the local worktree. The `.d` files, the `root-output` files, the first lines of the mbx build-script shims, and the debug information then name paths that are valid locally.

The client sends both paths in each call: the local `CARGO_HOME` as Cargo finds it (`CARGO_HOME`, relative to the current folder, else `$HOME/.cargo`), and the local worktree. It normalizes both and refuses a path with `..`, a relative path, and `/` itself. After the after-pack steps and before `ready`, the remote script selects the first method that works:

1. Mount namespace, Linux only: Cargo runs in a private mount namespace. The local `CARGO_HOME` path points to `~/.cache/cargo-offload/cargo-home`, and the local worktree path points to the remote work tree. Cargo starts in the local worktree path plus the relative folder of the call, with `CARGO_HOME` set to the local path.
2. Direct: the remote user can use the local `CARGO_HOME` path: it is the `CARGO_HOME` of the remote user (`$CARGO_HOME`, else `$HOME/.cargo`), or its deepest existing folder is a writable folder that the remote user owns, so `mkdir -p` touches no file of another user. This holds for example with the same user name and home layout. The script creates the path and sets `CARGO_HOME` to it. The work tree stays at its remote path, because the local path on the remote disk can hold a real checkout of the user.
3. None: the remote build runs with the remote `CARGO_HOME`, but local Cargo will rebuild.

The status line reports the method and, without the namespace, the reason (see [Status line](transport.md#status-line)). The client stores the method of each host in its local state folder (`path-method/<host>`). When the method is not the namespace and differs from the stored one, it prints one warning that names the host, the reason, and the consequence. Each host therefore warns once, and again only after a change.

| Reason word | Meaning |
|---|---|
| `no-unshare` | The host has no `unshare` command |
| `userns` | `unshare --map-root-user --mount --propagation=unchanged` fails: no unprivileged user namespace |
| `mount` | A mount step of the setup fails, as on Ubuntu 24.04 |
| `host-path` | An existing part of a local path is a symbolic link or a file on the host |
| `map-user` | `unshare --map-user` fails in the new root; it needs util-linux 2.38 or later |
| `nested-paths` | The local `CARGO_HOME` and the worktree lie inside each other, so one bind would hide or write into the other. The script does not try the namespace. |

Without method 1, a dev shell with mbx needs an mbx-managed local `target/`, because the shims of synced build scripts name remote paths. `cargo offload doctor` warns about this case.

The namespace needs no root and writes nothing outside the tool folders (D-038):

1. `unshare --map-root-user --mount` creates the namespace. Its mounts stay private to it.
2. A `tmpfs` on `ws/<worktree key>/root`, a folder of the workspace, becomes the new root. The script binds each top-level entry of `/` into it recursively and copies the top-level symbolic links, for example `/bin`. A local path whose deepest existing folder is `/` gets its missing folders in this `tmpfs` before the binds.
3. For each local path, the script finds the deepest folder that exists on the host. A part that is a symbolic link or a file ends the attempt (`host-path`), because a later step would follow it out of the new root. Unless that folder is `/` or the path itself, the script covers it in the new root with one overlay: the real folder is the lower layer, and the upper and work folders lie in a second `tmpfs` of the setup. One mount covers a folder of any size; on `hetzner`, `/tmp` held 128,187 entries, more than `fs.mount-max` (100,000), so one bind for each entry did not work. The missing folders of the local paths go into the upper layer. The script then binds back the mounts below the folder, from the mount table before its own mounts, and the remote home when it lies below the folder, so writes there reach the disk. When the folder is the remote home itself, it binds back each entry of the home instead; only new files directly in the home stay in the upper layer, in memory. A shallower cover comes first. The real filesystem never changes. An overlay needs Linux 5.11 or later in a user namespace; otherwise the attempt fails with `mount`.
4. The script binds the tool crate folder and the remote work tree at the local paths. `pivot_root . .` then switches to the new root and puts the old root on top of it, and `umount -l .` removes the old root. The old root needs no folder. A lazy unmount hides the upper `tmpfs`; the overlays keep it.
5. `unshare --user --map-user=<uid> --map-group=<gid>` returns to the real user ID for Cargo.

In the namespace, `TMPDIR` is a folder of the call from `mktemp -d /var/tmp/cargo-offload.XXXXXXXX` (D-038). `/var/tmp` is on the remote disk (on `hetzner`, `/var/tmp` is ext4 and `/tmp` is a `tmpfs`), so the temporary files of builds and tests never land in memory. The path stays short: `nix develop` and mbx put a folder and a socket below it, and a socket path has at most 108 bytes; the mbx socket path is 84 bytes. A folder under `~/.cache/cargo-offload` made the mbx socket path about 145 bytes, and mbx failed. The single exit trap of the script removes the folder. When `mktemp` fails, Cargo keeps the `TMPDIR` of the host, and the script says so once on standard error.

Every step after the first `unshare` runs with `exec` or in the foreground, so Cargo keeps the process and the process group of the asynchronous list of the script. The watcher, the watchdog, and the heartbeat of [Terminal](transport.md#terminal) work unchanged: `kill -TERM 0` reaches Cargo in the namespace, because the namespace keeps the real user ID of its processes.

Evidence on `hetzner` on 2026-11-27:

- With a `tmpfs` on `/home`, the user inside the namespace was `ko1N` with uid 1000, the real home was visible, and the Nix daemon answered.
- With both paths mirrored and mbx on both sides, local Cargo was 37 `Fresh`. A build script that ran again locally worked with a plain local `target/`. See [Full path mirroring](#full-path-mirroring).
- With a new root and `pivot_root`, the path `/Users/patrick/offload-mirror-test/project` worked. `chroot` is rejected: the kernel refuses a nested user namespace inside a `chroot`.

The namespace needs unprivileged user namespaces. Arch, Debian, and Fedora allow them by default. Ubuntu 24.04 and later restrict them by default.

The script selects the method by an attempt, not by a system setting. Before `ready`, it runs the whole setup in a throwaway namespace that ends with `unshare --map-user ... true`, so the status line can carry the method; after `ready`, it runs the same setup again and starts Cargo. Any failed step of the attempt selects the next method. On Ubuntu 24.04, `unshare` succeeds and the mount calls fail, so a check of `/proc/sys` alone gives a wrong answer. The attempt discards the error text of the setup; the reason word carries the result.

The setup creates no temporary folder on the host besides `TMPDIR`: the new root uses the fixed folder `ws/<worktree key>/root`, which the workspace lock serializes, and the old root needs no folder. A call that a signal stops can leave its `TMPDIR` behind when the remote `sh` runs no exit trap on that signal.

Fallback tests on `hetzner` on 2026-11-27:

| Simulated host | How | Selected method and reason |
|---|---|---|
| Normal | No change | `namespace` |
| User namespaces off | `max_user_namespaces=0` in an outer namespace | `warn`: "unshare failed: No space left on device" |
| Ubuntu 24.04 pattern: `unshare` allowed, `mount` denied | `systemd-run --user -p SystemCallFilter=~mount -p SystemCallErrorNumber=EPERM` | `warn`: "cannot change root filesystem propagation: Operation not permitted" |
| `unshare` denied | `systemd-run --user -p SystemCallFilter=~unshare -p SystemCallErrorNumber=EPERM` | `warn`: "unshare failed: Operation not permitted" |

## Commands that sync

Every Cargo command that writes the target syncs it back after Cargo exits, also when Cargo fails. Partial results of a failed build are valid units.

`test` and `nextest` run on the remote host (D-016). Their test binaries sync back like all other units, so a local `cargo test` afterwards does not rebuild.

The sync is a second SSH call after the Cargo call. Its cost on `hetzner` on 2026-11-27, with a ping round trip of 13.5 ms:

| Step | Time |
|---|---|
| New SSH connection, full handshake | 443 ms |
| One call over the shared connection | 67 to 69 ms (8 runs) |
| rsync without changes, 2,001 files | 202 ms (3 runs) |

## What syncs

The client copies each profile folder that the command can write, with rsync delta transfer, compression, and `-H`, into the local `target/` through the shared SSH connection.

- A profile folder is `target/<profile>/` or `target/<triple>/<profile>/`. With mbx, the check lane `target/check/<profile>/` is also a profile folder.
- Synced: `.fingerprint/`, `build/`, `deps/`, `examples/`, the uplifted files in the profile root, and with mbx `.mbx-launcher-root` and `.mbx-build-script-shims/`. See [Which target paths must sync](#which-target-paths-must-sync).
- Excluded: `incremental/`, `.cargo-lock`, `.rustc_info.json`, and `CACHEDIR.TAG`.
- `-H` keeps the hard link between an uplifted binary and its copy in `deps/`. The binary then travels once.
- When mbx manages the local `target/`, it is a symbolic link into the mbx cache. rsync writes through the link.
- The client holds the Cargo build lock of the local profile folder during the copy. A local Cargo command and the copy therefore never overlap.

## Content shared across worktrees

Several worktrees of one repository often hold the same outputs (D-019). The tool downloads each content once.

Local test on 2026-11-27: two worktrees at different paths, one with a changed source file, debug build of this repository.

| | Files | Bytes |
|---|---|---|
| `target/debug` of worktree 1 | 297 | 263,342,407 |
| Same path and same content in worktree 2 | 250 | 189,052,781 |

The files that differ are the changed crate, the binaries, and small files with absolute paths (`.d` files, `root-output`).

The sync of one profile folder has three steps:

1. Manifest: the remote script lists each file to sync with its size and content hash. A hash cache on the remote host, keyed by inode, size, and file time, hashes only new files.
2. Local copy: the client keeps an index of the files that earlier syncs wrote into each local worktree, with their hashes. For a file with a known hash, the client checks size and file time of the local source, then copies it. It uses a reflink where the filesystem supports it. It never uses a hard link: mbx shows that shared hard links across checkouts make Cargo rebuild in the other checkout. The copy gets the remote file time from the manifest, so the rsync quick check of step 3 skips it.
3. Transfer: rsync transfers only the remaining files, with delta transfer against the local file at the same path, and compression.

Parallel syncs of different worktrees update the index under a lock.

## Timestamps

Cargo compares the time of each workspace source with the time of the files in `.fingerprint/`. It does not compare with the output files. The client therefore uses this rule:

1. rsync keeps the remote file times on transfer. Its quick check then skips unchanged files.
2. After the transfer, the client sets the time of each file in `.fingerprint/` to T, the local time of the snapshot.

- A local edit before the snapshot is part of the remote build. Its source is older than T, so Cargo keeps the unit.
- A local edit after the snapshot is newer than T. Cargo rebuilds that unit, which is correct.
- The remote clock does not matter.
- The `.fingerprint/` files are small, and their count grows with the units, not with the bytes. Measured cost: see [Sync cost of each timestamp rule](#sync-cost-of-each-timestamp-rule), rule D.

## Cross-system use

Version 1 supports a Linux client with a Linux host. Cross-system use is a deferred follow-up (D-025).

Gate before cross-system support ships: test on a macOS client whether a synced `target/<triple>/` stays `Fresh`. Cargo puts the `host:` line of `rustc -vV` into each fingerprint, so a macOS client probably rebuilds it [inference]. If so, cross-system calls copy only the final artifacts into `target/<triple>/<profile>/`.

## Local run

`cargo offload run [args] [-- program args]` runs `cargo build` with the same arguments on the remote host and syncs the target. It then runs `cargo run` with the same arguments locally. Local Cargo finds every unit fresh and starts the program.

- In Nix mode, the local dev shell provides the store paths that the binary uses, because both sides use the same `flake.lock`.
- When the local system differs from the remote system, `run` stops with a clear error (D-006).

## Spike results (Slice 1)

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
