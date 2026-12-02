# Transport

## SSH session

The tool uses the system `ssh`, so the SSH configuration of the user applies, including host aliases, `ProxyJump`, and agents.

The tool owns one multiplexed connection for each host:

| Option | Value |
|---|---|
| `ControlMaster` | `auto` |
| `ControlPath` | `$XDG_RUNTIME_DIR/cargo-offload/%C`. Without `XDG_RUNTIME_DIR`, a folder with mode `0700` in the temporary folder |
| `ControlPersist` | 60 minutes (D-013) |
| `ConnectTimeout` | 30 s (D-029) |
| `ServerAliveInterval`, `ServerAliveCountMax` | 15 s, 4 (D-028) |
| `ForwardAgent` | `yes` on the master only. See [Agent forwarding](#agent-forwarding). |

Every `ssh` call ends its options with `--` before the host, and the client rejects a host that is empty or starts with `-` (D-030).

rsync and `nix copy` reuse the same connection, as transfer calls without agent forwarding.

- `nix copy` takes the options in `NIX_SSHOPTS` and puts the host itself before them, so these options have no `--`.
- rsync runs `ssh` through a fixed remote shell (`rsync -e`): `sh -c` with `ssh $CARGO_OFFLOAD_SSH_OPTIONS -- "$CARGO_OFFLOAD_SSH_HOST" "$@"`. The client sets both variables for the rsync process. rsync sees only the fixed host `offload`, which the shell drops. A real host would not work there: rsync splits a `user@` from the host and passes `-l user` after the words of `-e`, which would land after the `--`, and rsync cannot parse an `ssh://` destination. The options hold no white space, because the control folder holds none (see [Agent forwarding](#agent-forwarding) and `docs/environment.md`).

The SSH server limits the sessions on one connection (`MaxSessions`, 10 by default). Each command uses at most two sessions at a time. Beyond the limit, `ssh` opens an extra connection by itself (D-023):

- On `hetzner` on 2026-11-27, sessions 11 and 12 printed `mux_client_request_session: session request failed: Session open refused by peer`. They then opened a new connection, about 0.4 to 0.54 s slower, and exited with 0.
- An extra connection authenticates again. With a smartcard or a security key, it can ask for a PIN or a touch.

## Remote script

Each remote call runs one generated POSIX `sh` script (D-005).

- SSH gives the command line to the login shell of the remote user. That shell is not always POSIX: the test host uses fish. The command line is therefore one fixed bootstrap. Inside its single quotes it has no backslash and no single quote, so POSIX shells and fish read it the same way.
- The bootstrap reads the script length and the script from standard input, then runs the script with `sh`. The pack follows the script on standard input.
- All arguments are part of the script text. The core crate quotes each argument for POSIX `sh` in single quotes. No argument goes into the script text without quoting.
- The script starts with `set -eu`.
- The script takes the workspace lock before it changes the work tree, and holds it until Cargo exits. See [Workspace lock](#workspace-lock).

The script runs these steps in this order:

1. Exit trap: set the single `EXIT` trap for the cleanups of the steps, and the traps of `SIGHUP`, `SIGINT`, and `SIGTERM`.
2. Lock: open the lock file on descriptor 9 and lock it. A call with a source sync then takes the repository lock shared on descriptor 6 (see [Shared and exclusive locks](#shared-and-exclusive-locks)).
3. Guards: check the assumptions of the client. A guard can print a repair status line from [Status line](#status-line) and end the script with exit code 0. The client then reads that line as the first line. Several guards run in the order that the client added them. In Nix mode, a guard starts the build of a missing dev shell as a background job, so the build runs during the pack read (D-034). See [Realisation on the remote host](environment.md#realisation-on-the-remote-host). In plain mode, a guard finds rustup or answers `missing rustup`. See [Plain mode](environment.md#plain-mode).
4. Pack read: read the pack from standard input, when the call has one. Its standard output goes to `/dev/null`.
5. After-pack steps: first the source apply, which writes the snapshot into the work tree; the script releases the repository lock after it. Then the other steps. Their standard output goes to `/dev/null`, so the status line stays the first line. Their standard error goes to the client. In Nix mode, an after-pack step waits for the dev shell build job. When the build failed, the step ends the script with the exit code of the build, before `ready`.
6. Path method: select how Cargo sees the local paths, by an attempt in a throwaway namespace. See [Same paths](target-sync.md#same-paths). Its standard output goes to `/dev/null`.
7. Terminal exports: set the Cargo terminal variables. See [Terminal](#terminal).
8. `ready`: reset the heartbeat count and print the status line `ready` with the path method.
9. Call marker: with target tracking, remove the call markers up to the last finished sync, then create the marker of this call, `$ws/calls/<T>`, as a new file (see [Timestamps](target-sync.md#timestamps)), and open descriptor 4 on `$ws/metadata`.
10. Command: start the command with its prefix, for example an environment wrapper, as an asynchronous list, in the selected path method. With target tracking, a wrapper `sh` runs the command with descriptor 4 closed, then `cargo metadata --no-deps --format-version 1` with both outputs on descriptor 4, and exits with the exit code of the command (D-040).
11. Watcher: stop the call at end of standard input.
12. Watchdog: stop the call when the heartbeat stops (D-027).
13. Target finalization: after the command exits, settle its units and print the [target report](#target-report). A lightweight call omits only the file manifest from that report (D-060).
14. After-command steps: the start of the [free-space floor](target-sync.md#free-space-floor) check, detached, and the warning of an earlier check that could not reach the floor. Then exit with the exit code of the command; a failure of these steps does not change it.

- The guards, the after-pack steps, and the path method selection run in the start folder of the script. Before the terminal exports, the script changes to the work folder.
- The script makes the workspace path absolute right after it creates the folder, with `ws=$(CDPATH= cd -- "$ws" && pwd -P)`. The lock file and the heartbeat file then stay the same files after the change to the work folder. The client can therefore pass the workspace relative to the home folder. On `hetzner` on 2026-11-27, a relative workspace without this rule stopped each call before `ready` with `heartbeats: No such file or directory`.
- Each step and each child runs with descriptor 9 closed (`9>&-`). Only the script itself and the lock tool keep descriptor 9. The dev shell build job also closes descriptor 9, so the workspace lock never waits for a build of another call.
- The guards and the after-pack steps can write phase lines that start with `cargo-offload: ` to standard error. Standard output carries only the status line before `ready`.
- The client reads two phase lines of standard error as phases of the dashboard: the lines of the rustup and of the toolchain installation of plain mode give the phases `rustup` and `toolchain` (D-042). Only a whole line that equals the fixed text counts, and only until the call reaches the phase `build` at `ready`; a later equal line is output of Cargo. The client reads no other text of the script or of Cargo for this.
- The script builder owns the only `EXIT` trap. A step can carry a cleanup; the trap runs the cleanups of all steps in the reverse order of their steps, each once and with descriptor 9 closed, and then exits with the exit code of the script exit. The trap is set before the first step, so a cleanup checks the state that its step left. A failing cleanup does not stop the others. Subshells reset the trap, but not at once: bash catches the terminating signals while an `EXIT` trap is set, and a subshell keeps that handler from its fork until it resets it, so a signal in between runs the trap in the subshell. The script sends such signals right after the starts of the watcher and the watchdog when the command ends at once; a test on `hetzner` saw the cleanups run twice. The trap therefore runs the cleanups only in the script shell: `sh -c 'echo "$PPID"'`, started with `exec` from a command substitution, prints the process ID of the shell that runs the trap, and the cleanups run only when it is `$$`.
- The cleanups also run on `SIGHUP`, `SIGINT`, and `SIGTERM`. dash and busybox sh end on such a signal without the `EXIT` trap, so a call that a signal stopped left its `TMPDIR` in `/var/tmp` behind (D-038). The cleanup function first resets the `EXIT` trap and the three signal traps, so the cleanups run once, also when the shell runs the `EXIT` trap after a signal trap as bash does. A signal trap then sends its signal again to the process that runs it, the script shell or a subshell in the window above, which ends by that signal as without the trap: the exit status stays the one of the signal, and `ssh` reports it as before. The trap holds an `exit` with 128 plus the signal number after the `kill`, for a shell that the signal does not end. `SIGKILL` cannot be trapped.
- In Nix mode, the cleanup of the guard stops the dev shell build job and its running child and waits for them, when the script ends before the job ends, for example at the end of standard input during the pack read. No process of the call outlives the script. The wait in the after-pack step clears the job, so the cleanup then does nothing.
- A command of a step that fails ends the script with its exit code (`set -e`). The script then prints no status line.
- The watcher and the watchdog stop the prefix and the command together, also in the mount namespace.

### Bootstrap

The command line of every remote script call is exactly this text:

```sh
sh -c 'IFS= read -r n && s=$(dd bs=1 count="$n" 2>/dev/null) && eval "$s"'
```

The client writes this byte stream to standard input:

1. The length of the script in bytes, as decimal digits.
2. One newline.
3. The script.
4. The pack, when the call has one.

After the pack, the client keeps standard input open and writes nothing more.

- `read` reads the length line. `dd bs=1` reads exactly the script bytes and no more. `eval` then runs the script in the same `sh`.
- The script therefore starts with the first pack byte as the next byte on standard input.
- `dd bs=1` makes one system call for each byte. This is correct for pipes in all shells. It is also fast enough for a script.
- `sh -s` with the script and the pack on standard input is rejected. A shell can read ahead of the script. The pack bytes are then lost or run as commands.
- Nothing follows the pack on standard input. `git index-pack --stdin` copies any bytes after the pack to its standard output.
- `git index-pack --stdin` writes `pack <hash>` to standard output. The script sends this output to `/dev/null`, so that the status line stays the first line.

Evidence, 2026-11-27:

- A stand-in `sh` printed its arguments. bash 5.3.0, dash 0.5.13.3, zsh 5.9.1, fish 4.7.1, tcsh 6.24.16, and nu 0.112.2 all gave it the same two arguments: `-c` and the body.
- On `hetzner`, the login shell is fish 4.9.3 and `sh` is bash 5.3.20. 1 MiB of random pack bytes after the script arrived with the same SHA-256 as the local file.
- Locally, dash, bash, zsh, and busybox sh 1.37.0 delivered the same 1 MiB pack intact through the bootstrap.
- With `sh -s`, busybox sh 1.37.0 read ahead into the pack. It then ran pack bytes as commands and reported a wrong checksum.
- The bootstrap read a 16 KiB script in 13 ms with bash and in 29 ms with dash, on the local machine.
- `git index-pack --stdin` returned after the end of a 17,489-byte pack in 92 ms while standard input stayed open. The next command of the script then ran.
- A pack followed by the bytes `TRAILER-BYTES` in the same stream: `git index-pack` printed those bytes on its standard output, and the next `read` got end of file.

## Workspace lock

The script opens the lock file on file descriptor 9 and locks that descriptor with the first tool that the remote host has:

| Order | Tool | Hosts |
|---|---|---|
| 1 | `flock 9` | Linux with util-linux |
| 2 | `lockf -s 9` | macOS 15 and later |
| 3 | `perl -MFcntl=:flock -e 'open(my $h, ">&=", 9) or die "$!"; flock($h, LOCK_EX) or die "$!"'` | macOS before 15, and other hosts with perl |

The script opens the file with `exec 9>>"$ws/lock"` before the lock step.

- All three tools call `flock(2)` on the open file of descriptor 9. They therefore exclude each other.
- The lock stays while any process has descriptor 9 open. The kernel releases it when the last such process exits, also after `SIGKILL`. No stale lock can stay.
- Cargo, the input watcher, and all other children start with `9>&-`. A background child that keeps descriptor 9 holds the lock after the script exits.
- A `mkdir` lock and `shlock` are rejected. Both need a stale-owner check with process IDs, and the system can reuse a process ID.
- After the lock, the script checks that it locked the file at the path: `[ ! -e /dev/fd/9 ] || [ "$ws/lock" -ef /dev/fd/9 ]`. `cargo offload gc` can delete the workspace with its lock file while the script waits between the open and the lock; the script then creates the folder again, opens the new lock file, and locks it. bash reads `/dev/fd/9` from the descriptor itself, dash and busybox sh through the `/dev/fd` of the system; a host without `/dev/fd` keeps the first lock. The loop ends without a retry count, because gc deletes only a workspace unused for 30 days, and the folder that the script creates is new. The dev shell lock `envs/v1/<hash>/lock` on descriptor 8 does the same.

Evidence on `hetzner`, 2026-11-27, two calls 0.3 to 0.5 s apart, each holding the lock for 2 s:

| Holder | Waiter | Result |
|---|---|---|
| `flock 9` | `flock 9` | The waiter got the lock after 1.71 s, 4 ms after the release |
| perl `flock` | `flock 9` | The waiter got the lock after 1.51 s, 2 ms after the release |
| `flock 9` | perl `flock` | The waiter got the lock 2 ms after the release |
| `flock 9`, then `kill -KILL $$` | `flock 9` | The waiter got the lock after 1 ms |
| `flock 9`, background `sleep 4 &` that keeps descriptor 9 | `flock 9` | The waiter waited 3.93 s for the background child |
| `flock 9`, background `sleep 4 9>&- &` | `flock 9` | The waiter got the lock after 1 ms |

macOS was not tested. No macOS remote host was available. The macOS rows rest on these sources:

- The macOS `lockf(1)` manual page describes the descriptor form `lockf [-s] [-t seconds] fd` and BSD locks as in `flock(2)`: <https://keith.github.io/xcode-man-pages/lockf.1.html>.
- macOS 15 added `lockf`: <https://github.com/Homebrew/brew/pull/18516>. macOS 12 to 14 do not have it: <https://github.com/tw93/Mole/issues/1348>.
- macOS has no `flock` command. The macOS `shlock(1)` manual page marks `shlock` as deprecated: <https://keith.github.io/xcode-man-pages/shlock.1.html>.
- macOS includes perl for compatibility, but Apple marks the scripting runtimes as deprecated: <https://developer.apple.com/documentation/macos-release-notes/macos-catalina-10_15-release-notes>.

When none of the three tools exists, the script stops with an error that names the missing tools.

### Shared and exclusive locks

The repository lock `repos/v1/<repository key>/lock` keeps the prune of `cargo offload gc` away from the syncs. Syncs take it shared, so they still run in parallel; the prune takes it exclusive, so it waits until no sync holds it, and no sync starts while it prunes.

- A Cargo call takes it on descriptor 6 right after the workspace lock and releases it after the source apply, the first after-pack step. It thus covers the check of the assumed snapshots in the guard, the pack read with its thin-pack bases, and the ref update. A prune in between would remove the snapshot that the pack builds on.
- The guards close descriptor 6, so a dev shell build job does not hold it. The pack reader and the source apply keep it: `git gc --auto` of the source apply can detach, and the detached gc then holds the lock shared until it ends, so the prune never runs beside a gc of git.
- The lock order is the workspace lock, then the repository lock. `cargo offload gc` takes the workspace locks only without a wait, so the order cannot deadlock.
- Linux `flock(2)` does not prefer a waiting exclusive holder: a new sync can take the shared lock while the prune waits. The prune waits for the syncs, never the other way round.

Each lock step takes its lock in one of three kinds, with the tools of the workspace lock:

| Kind | `flock` | macOS `lockf` | perl |
|---|---|---|---|
| Exclusive, waits | `flock 6` | `lockf -s 6` | `flock($h, LOCK_EX)` |
| Shared, waits | `flock -s 6` | none | `flock($h, LOCK_SH)` |
| Exclusive, no wait | `flock -n 6` | `lockf -s -t 0 6` | `flock($h, LOCK_EX \| LOCK_NB)` |

- The shared kind works with `flock` on Linux, and tested so. macOS `lockf` has no shared mode: its `-s` means silent. On a host without `flock`, the shared kind therefore uses perl, which macOS still includes. macOS hosts are a later follow-up (D-025 amendment); no macOS host was available, so the macOS rows are untested.
- The kind without a wait serves the housekeeping: a workspace whose lock another process holds is in use, and the housekeeping skips it.
- Evidence: the test `syncs_share_the_repository_lock_and_the_prune_waits_for_them` holds two syncs inside their shared locks at once, sees the prune wait in `/proc/locks`, and sees the prune run after both syncs ended.

## Status line

The first line of standard output is a status line from the script:

| Line | Meaning | Client action |
|---|---|---|
| `cargo-offload ready namespace` | All assumptions held; Cargo sees both local paths | Pass the rest of the output through |
| `cargo-offload ready direct <reason>` | All assumptions held; Cargo uses the local `CARGO_HOME` path, the work tree keeps its remote path | Pass the rest of the output through, then warn once for the host |
| `cargo-offload ready none <reason>` | All assumptions held; Cargo sees no local path | Pass the rest of the output through, then warn once for the host |
| `cargo-offload ready` | All assumptions held; the script mirrors no path | Pass the rest of the output through |
| `cargo-offload stale tree` | The confirmed snapshot is missing, or the remote workspace of another layout version was deleted and created fresh (D-055) | Send a full pack and all file times, repeat once |
| `cargo-offload missing rustup` | Plain mode and no `rustup` on the remote host | Ask `[y/N]` (D-012). On yes, repeat once with the install step |
| `cargo-offload stale env` | The dev shell derivation is missing | Print one line that names the host, `nix copy --derivation`, repeat once |
| `cargo-offload stale times` | The work tree never had the local times of all files, and the call carries only the changed ones (D-043) | Snapshot again with the times of all files, repeat once |

`<reason>` is the word of the failed namespace step from [Same paths](target-sync.md#same-paths). The plain `ready` line stays valid for scripts without the same paths; the script of a Cargo command always reports a method, and the client treats a plain `ready` there as a protocol error. The client parses the line into typed values and never parses Cargo's output.

After `ready`, the exit code of the SSH call is the exit code of Cargo. Cargo test failures therefore return 101, as with local Cargo.

- Each repair runs at most once for each command. When the remote host answers the same repair status again, the client stops with an error that names the status line.
- The client records the confirmed snapshot after `ready`, whatever the exit code of Cargo, and never before.
- `ssh` exits with 255 when the connection fails or breaks, and when the remote command ends by a signal, as after a stop by the watchdog. The client reports exit code 255 as a connection error and exits with 255. A Cargo exit code of 255 looks the same to the client. The client accepts this ambiguity: Cargo reports build and test failures with 101 and practically never exits with 255.
- To stop a running call, for example when the dev shell changed (D-021), the client closes the standard input of the call and kills the local `ssh`. The remote standard input then reaches end of file, and the watcher stops Cargo (see [Terminal](#terminal)).

## Target report

The script of a tracked Cargo call appends the state of the remote target folder to standard output after Cargo exits, whatever its exit code (D-011, D-039, D-040). The client reads it to validate target tracking and, for a synced call, to sync the target without another round trip (see [Target sync](target-sync.md#commands-that-sync)). A lightweight call emits the same report without `file` manifest lines, so it does no manifest hashing (D-060).

The report starts with a marker line: an ASCII record separator (byte 0x1e), `cargo-offload target `, 16 random bytes of the client for this command in hexadecimal, and a newline. The random value keeps output of Cargo that copies the fixed text, for example a test of this tool, from looking like a report. The lines after it:

| Line | Meaning |
|---|---|
| `rsync yes`, `rsync no` | Whether the remote host has rsync |
| `target <folder>` | The target folder that `--target-dir` or `cargo metadata` named, relative to the work tree as Cargo sees it, unresolved (see [Target folder](target-sync.md#target-folder)) |
| `target-outside <path>` | The target folder that `--target-dir` or `cargo metadata` named, outside the work tree |
| `metadata-error <line>` | Without a folder: one line of the output of `cargo metadata`, which holds its error |
| `metadata-repeated` | Cargo failed and `cargo metadata` then failed with byte-for-byte identical standard error, so the client does not print it again |
| `call <T> <time>` | A call marker: the local time T of its call, and its remote file time from `find -printf '%T@'` |
| `profile <folder>` | A profile folder of the remote target folder: a folder one or two levels below it that holds `.cargo-lock` |
| `unit <folder> <time>` | A fingerprint file of a unit without a valid record, whose change time (ctime) is not before the oldest call marker, as its unit folder (`<profile>/build/<package>/<hash>` or `<profile>/.fingerprint/<name>-<hash>`) and its ctime from `find -printf '%C@'`. A unit has one line for each such file. The ctime, because the script sets the modification time of the units to T (see [Local file times on the remote host](target-sync.md#local-file-times-on-the-remote-host)). |
| `doc <folder> <time>` | As `unit`, for a fingerprint file whose name starts with `doc-`, which marks a doc unit (see [What syncs](target-sync.md#what-syncs)) |
| `settled <folder> <T>` | A unit that the script gave the T of a call and recorded, whose fingerprint files still hold that T and that changed since the oldest call marker: it belongs to the call `<T>`, which has a marker in the report |
| `settled-doc <folder> <T>` | As `settled`, for a doc unit |
| `file <hash> <size> <time> <path>` | A file of the manifest (D-019): a regular file that the copy takes, with the SHA-256 of its content, its size, its file time from `find -printf '%T@'`, and its path relative to the target folder, last, so it can hold spaces. The call asks for every file or for the files whose ctime is not before the oldest call marker (see [Content shared across worktrees](target-sync.md#content-shared-across-worktrees)). |
| `end` | The report is complete |

- The client passes the output of Cargo through as before and holds back only bytes at the end of a chunk that can be the start of the marker. Everything from the marker on stays out of the output.
- A Cargo call that finished without a complete report fails the sync. A call that ends with `ssh` exit code 255 is a lost connection, and the client does not read the report.
- The script compares the ctimes with the file times of the markers as text, with `awk`, so the remote clock does not matter.
- The script takes the folder from the `target_directory` right after `"resolve":null`, the key that Cargo writes before it at the top level, so a key of the same name in user metadata cannot match. A folder in the work tree whose path holds a `\` or a `"`, which the JSON escapes, fails the sync. With `--target-dir`, the script takes the folder of that option and runs no `cargo metadata`.
- The markers and the listing run in the script shell, outside the namespace, so both use the same folders of the remote host. Only `cargo metadata` runs in the environment of the command, with `CARGO_TERM_COLOR=never`, so its error reaches the report as plain text.
- In that wrapper, `tee` passes Cargo's standard error through unchanged and captures it in the workspace; descriptor 3 keeps Cargo's standard output out of the capture. After `cargo metadata`, `cmp` compares the bytes. Only a nonzero Cargo exit and identical bytes produce `metadata-repeated`; the report step removes the temporary captures.

## Terminal

The Cargo call uses no TTY, because the call carries a binary pack on its standard input.

- Remote Cargo always draws its colors and its progress bar, for the dashboard (D-052). The command runs with `CARGO_TERM_COLOR=always`, `CARGO_TERM_PROGRESS_WHEN=always`, and `CARGO_TERM_PROGRESS_WIDTH`, as words of its `env` after the dev shell, next to `MBX_SHARE_OUT_DIR=0` and `MBX_TARGET_VIEWS=0`, so a dev shell cannot change them. The width is the width of the local standard error when it is a terminal that reports one, else 100 columns. The 100 columns are a display width for the dashboard, not a limit: Cargo draws its bar in the same 50 columns at any width of 50 or more, and fills the rest with the names of the units that build.
- A `--color` argument of the user goes to remote Cargo unchanged and wins over `CARGO_TERM_COLOR`, as in Cargo; it then decides the colors of the dashboard too. The local `CARGO_TERM_COLOR` does not reach remote Cargo.
- The client copies both output streams of the call itself: standard output after the status line, and standard error from a thread that writes each chunk to the local standard error at once. A local stream that is a terminal gets the bytes unchanged; a local stream that is no terminal gets the plain output without escape sequences and progress lines (see [Dashboard](architecture.md#dashboard)). Both copies also feed the last lines of output, unchanged, to the dashboard. After a failed write to the local standard error, the thread keeps reading, so the call never blocks on a full pipe.
- After the pack, the client keeps standard input open and writes nothing more. When the client stops, for example after Ctrl-C or `SIGKILL`, the session closes. The remote standard input then reaches end of file.
- The script starts Cargo as an asynchronous list. In a shell without job control, an asynchronous list gets `/dev/null` as standard input. Cargo therefore never reads the input stream.
- A watcher subshell reads the saved standard input until end of file. Then it sends `SIGTERM` to the process group of the script.

The script runs Cargo with this structure:

```sh
exec 3<&0
cargo "$@" 9>&- &
c=$!
(
  while IFS= read -r _; do :; done
  kill -TERM 0
) <&3 >/dev/null 2>&1 9>&- &
w=$!
exec 3<&-
set +e
wait "$c"
rc=$?
set -e
kill "$w" 2>/dev/null || :
exit "$rc"
```

- `kill -TERM 0` reaches the login shell, `sh`, Cargo, and all children of Cargo. sshd calls `setsid()` for a session without a TTY, so this process group holds only this call.
- The source of that `setsid()` call is `do_exec_no_pty` in OpenSSH `session.c`: <https://github.com/openssh/openssh-portable/blob/master/session.c>.
- The script sends `SIGTERM` and not `SIGINT`. POSIX `sh` starts an asynchronous list with `SIGINT` ignored when job control is off.
- The script does not use `set -m`. bash and dash accept it without a TTY, but zsh and busybox sh refuse it.
- The script does not run Cargo with `setsid`. macOS has no `setsid` command: <https://stackoverflow.com/questions/36590905/is-setsid-command-missing-on-os-x>. Only the detached [free-space floor](target-sync.md#free-space-floor) check uses `setsid` when the host has it, and `nohup` otherwise.
- When Cargo exits, the script stops the watcher and the watchdog (see below) and exits with the exit code of Cargo. The open standard input does not delay the exit.

The watcher is necessary. sshd sends no signal to a session without a TTY when the client stops. A child that writes output stops on `SIGPIPE`, but a silent child continues. A long rustc step writes nothing.

The end of file arrives only when the connection closes. A connection that dies without a close, for example when a laptop sleeps, sends nothing. On `hetzner` on 2026-11-27, a remote child was still running 30, 60, and 120 s after the local master froze. It stopped only when the master really closed.

The script therefore also runs a watchdog (D-027):

- After the status line `ready`, the client writes one empty line every 15 s on the standard input.
- The watcher counts the lines in a file of the workspace. A second loop checks that count every 15 s.
- The loop runs each 15 s wait in the background and waits for it. When Cargo exits, the script sends `SIGUSR1` to the loop, which stops its running wait and exits; the script waits for the loop, so no process outlives the call. The loop traps `SIGUSR1` and not `SIGTERM`: a child that a shell forks while a trap is set can lose a signal before it resets the trap, so the wait would survive a `SIGTERM`.
- When the count has not changed for 60 s, the loop sends `SIGTERM` to the process group, as the watcher does at end of file.
- A tick that fails, and a heartbeat file that is missing or gives no count, count as a tick without a change. No error ends the loop, so a broken heartbeat file also stops the call after 60 s.
- The client starts the heartbeat only after `ready`. The remote script has read the whole pack at that point, so no heartbeat byte mixes with the pack.

Evidence on `hetzner`, 2026-11-27, through the ControlMaster, with `sleep 600` in place of Cargo:

| Case | Local `ssh` stopped with | Remote `sleep 600` after 3 s |
|---|---|---|
| Watcher | `SIGINT` | Gone. The process group of the session was empty. |
| Watcher | `SIGKILL` | Gone. The process group of the session was empty. |
| No watcher | `SIGINT` | Still running |
| No watcher | `SIGKILL` | Still running |
| No watcher, plus a child that prints one line each second | `SIGKILL` | The printing child stopped on `SIGPIPE`. `sleep 600` was still running. |

- Normal exit: a child that exited with 101 after 2 s gave the `ssh` call exit code 101 after 2.26 s. Standard input was still open.
- The login shell fish was the session leader. `sh` and its children had the process group of fish.
- End to end: bootstrap, script, a 399-byte thin pack, then open standard input. `git index-pack --stdin --fix-thin` returned, `git reset --hard` ran, and the long child started. `SIGINT` to the local `ssh` then stopped the long child.
- `set -m` without a TTY, local check: bash 5.3 and dash 0.5.13 put the child in its own process group. zsh 5.9.1 reported `can't change option: -m`. busybox sh 1.37.0 reported `can't access tty; job control turned off`.

macOS was not tested. The mechanism uses only POSIX `sh`, POSIX `kill`, and the `setsid()` call of OpenSSH sshd.

## Agent forwarding

The Cargo call forwards the local SSH agent (`-A`), so that remote Cargo can fetch private git dependencies (D-010). The artifact transfer and `nix copy` do not forward the agent.

On a multiplexed connection, the master decides if a session can forward the agent:

- A session forwards the agent only when the session asks for it with `-A` and the master has `ForwardAgent=yes`.
- The OpenSSH source tests both values: `if (cctx->want_agent_fwd && options.forward_agent)` in `mux_session_confirm` of `mux.c`: <https://github.com/openssh/openssh-portable/blob/master/mux.c>.
- The client therefore opens the master with `-o ForwardAgent=yes`. The Cargo call adds `-A`. The artifact transfer and `nix copy` add `-o ForwardAgent=no`.
- With `ControlMaster=auto`, the first call without a master opens the master with its own options. A first call with `-o ForwardAgent=no` gives a master that never forwards. The client must open the master with `ForwardAgent=yes` before such a call.
- The login shell can replace `SSH_AUTH_SOCK`. On the test host, the start-up of fish sets it to an agent of the host. sshd gave fish the forwarded socket, but `sh` got the value of the host.
- In that case, remote Cargo uses the agent of the remote host and not the forwarded agent. The exit status of `ssh-add -l` does not show the difference.
- The tool keeps the value of the login shell (D-022). `cargo offload doctor` compares the key fingerprints of the agent that Cargo sees with those of the local agent, and warns when they differ.

Evidence on `hetzner` (OpenSSH 10.6p2), 2026-11-27. sshd creates a forwarded agent socket under `~/.ssh/agent/`. The test counted new sockets there:

| Master opened with | Call through the master | New forwarded socket |
|---|---|---|
| `-o ForwardAgent=no` | `-o ForwardAgent=no` | None |
| `-o ForwardAgent=no` | `-A` | None |
| `-A` | `-o ForwardAgent=no` | None |
| `-A` | `-A` | One. `ssh-add -l` on it returned 0, with the same key fingerprints as the local agent. |

- Without a master, `-A` also gave one new socket, and `-o ForwardAgent=no` gave none.
- In all cases, `ssh-add -l` in the session environment returned 0, because of the replaced `SSH_AUTH_SOCK`.

## Round trips

The design targets an internet link (D-011). The client never asks the remote host for its state first. It sends its assumptions, and the remote host corrects them with a status line.

Steady state, with an open connection:

| Command | SSH calls | Data |
|---|---|---|
| A Cargo command with target sync | 2 | Call 1: up the pack, down the Cargo output, the exit code, and the [target report](#target-report) with the target folder of `cargo metadata`. Call 2: the target sync of [Target sync](target-sync.md), rsync with delta transfer, over the shared connection. A command whose remote target folder has no profile folder or lies outside the worktree makes no call 2. |
| A lightweight Cargo command (`check`, `clippy`, `test`, `nextest`, `bench` without `--sync-target`) | 1 | Call 1 as above, with a manifest-free target report; no call 2 (D-060). |
| `run` | 2 | As above for `cargo build`. Then `cargo run` runs locally and needs no call. |

The second call, of a synced command, starts only after the first one ended; it needs the report of the first call to know the target folder, its profile folders, the units of the call, and whether the host has rsync. A lost connection ends the command after call 1.

Measured on `hetzner` on 2026-11-27, ping 13.5 ms: one call over the shared connection takes about 68 ms. A target sync without changes of a 37-unit project takes about 290 ms with the timestamp rule of [Timestamps](target-sync.md#timestamps).

A repair (`stale tree`, `stale env`, `stale times`, or `missing rustup`) adds one call. It occurs after a wipe, on a new host, after a change of the dev shell, once for a current workspace whose file-time marker is missing or of another version, or once in plain mode on a host without rustup.

### The `missing rustup` repair

In plain mode, the guard of the script answers `missing rustup` when the remote `PATH` has no `rustup` and the folder of the tool, `~/.cache/cargo-offload/rustup`, holds none either (see [Plain mode](environment.md#plain-mode)).

1. The client asks on its standard error: `cargo-offload: <host> has no rustup. Install rustup into ~/.cache/cargo-offload/rustup on <host>? [y/N] `, and reads one line of standard input (D-012). Only `y` or `yes`, in any case, mean yes; an empty line and the end of input mean no.
2. Without a terminal on standard input and standard error, the client asks nothing and stops with an error that tells the user to run the command once in a terminal and answer `y`, or to install rustup on the host. After a no, it stops with an error as well. Both exit with 1, and the host stays unchanged.
3. After a yes, the client repeats the call once with the install step. That call reads the pack, then installs rustup under the lock `rustup/lock`, before `ready`. A second `missing rustup` is an error, as for each repair.

The dashboard shows the phase `rustup` while the client asks.

## Limits

| Setting | Value | Decision |
|---|---|---|
| `ConnectTimeout` | 30 s | D-029 |
| `ServerAliveInterval`, `ServerAliveCountMax` | 15 s, 4 | D-028 |
| Heartbeat interval, watchdog timeout | 15 s, 60 s | D-027 |
| `ControlPersist` | 60 minutes | D-013 |
| Download of `rustup-init` (plain mode) | connect timeout 30 s, stop after 60 s without progress, no total limit, no retry | D-049 |
