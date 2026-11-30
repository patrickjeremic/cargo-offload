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

rsync and `nix copy` reuse the same connection.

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

1. Exit trap: set the single `EXIT` trap for the cleanups of the steps.
2. Lock: open the lock file on descriptor 9 and lock it.
3. Guards: check the assumptions of the client. A guard can print a repair status line from [Status line](#status-line) and end the script with exit code 0. The client then reads that line as the first line. Several guards run in the order that the client added them. In Nix mode, a guard starts the build of a missing dev shell as a background job, so the build runs during the pack read (D-034). See [Realisation on the remote host](environment.md#realisation-on-the-remote-host).
4. Pack read: read the pack from standard input, when the call has one. Its standard output goes to `/dev/null`.
5. After-pack steps: for example, apply the pack to the work tree. Their standard output goes to `/dev/null`, so the status line stays the first line. Their standard error goes to the client. In Nix mode, an after-pack step waits for the dev shell build job. When the build failed, the step ends the script with the exit code of the build, before `ready`.
6. Path method: select how Cargo sees the local paths, by an attempt in a throwaway namespace. See [Same paths](target-sync.md#same-paths). Its standard output goes to `/dev/null`.
7. Terminal exports: set the Cargo terminal variables. See [Terminal](#terminal).
8. `ready`: reset the heartbeat count and print the status line `ready` with the path method.
9. Command: start the command with its prefix, for example an environment wrapper, as an asynchronous list, in the selected path method.
10. Watcher: stop the call at end of standard input.
11. Watchdog: stop the call when the heartbeat stops (D-027).

- The guards, the after-pack steps, and the path method selection run in the start folder of the script. Before the terminal exports, the script changes to the work folder.
- The script makes the workspace path absolute right after it creates the folder, with `ws=$(CDPATH= cd -- "$ws" && pwd -P)`. The lock file and the heartbeat file then stay the same files after the change to the work folder. The client can therefore pass the workspace relative to the home folder. On `hetzner` on 2026-11-27, a relative workspace without this rule stopped each call before `ready` with `heartbeats: No such file or directory`.
- Each step and each child runs with descriptor 9 closed (`9>&-`). Only the script itself and the lock tool keep descriptor 9. The dev shell build job also closes descriptor 9, so the workspace lock never waits for a build of another call.
- The guards and the after-pack steps can write phase lines that start with `cargo-offload: ` to standard error. Standard output carries only the status line before `ready`.
- The script builder owns the only `EXIT` trap. A step can carry a cleanup; the trap runs the cleanups of all steps in the reverse order of their steps, each once and with descriptor 9 closed, and then exits with the exit code of the script exit. The trap is set before the first step, so a cleanup checks the state that its step left. A failing cleanup does not stop the others. Subshells reset the trap, so the watcher, the watchdog, and background jobs never run it.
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

## Status line

The first line of standard output is a status line from the script:

| Line | Meaning | Client action |
|---|---|---|
| `cargo-offload ready namespace` | All assumptions held; Cargo sees both local paths | Pass the rest of the output through |
| `cargo-offload ready direct <reason>` | All assumptions held; Cargo uses the local `CARGO_HOME` path, the work tree keeps its remote path | Pass the rest of the output through, then warn once for the host |
| `cargo-offload ready none <reason>` | All assumptions held; Cargo sees no local path | Pass the rest of the output through, then warn once for the host |
| `cargo-offload ready` | All assumptions held; the script mirrors no path | Pass the rest of the output through |
| `cargo-offload stale tree` | The confirmed snapshot is missing | Send a full pack, repeat once |
| `cargo-offload missing rustup` | Plain mode and no `rustup` on the remote host | Ask `[y/N]` (D-012). On yes, repeat once with the install step |
| `cargo-offload stale env` | The dev shell derivation is missing | Print one line that names the host, `nix copy --derivation`, repeat once |

`<reason>` is the word of the failed namespace step from [Same paths](target-sync.md#same-paths). The plain `ready` line stays valid for scripts without the same paths; the script of a Cargo command always reports a method, and the client treats a plain `ready` there as a protocol error. The client parses the line into typed values and never parses Cargo's output.

After `ready`, the exit code of the SSH call is the exit code of Cargo. Cargo test failures therefore return 101, as with local Cargo.

- Each repair runs at most once for each command. When the remote host answers the same repair status again, the client stops with an error that names the status line.
- The client records the confirmed snapshot after `ready`, whatever the exit code of Cargo, and never before.
- `ssh` exits with 255 when the connection fails or breaks, and when the remote command ends by a signal, as after a stop by the watchdog. The client reports exit code 255 as a connection error and exits with 255. A Cargo exit code of 255 looks the same to the client. The client accepts this ambiguity: Cargo reports build and test failures with 101 and practically never exits with 255.
- To stop a running call, for example when the dev shell changed (D-021), the client closes the standard input of the call and kills the local `ssh`. The remote standard input then reaches end of file, and the watcher stops Cargo (see [Terminal](#terminal)).

## Terminal

The Cargo call uses no TTY, because the call carries a binary pack on its standard input.

- When the local standard error is a terminal, the client sets `CARGO_TERM_COLOR=always`, `CARGO_TERM_PROGRESS_WHEN=always`, and `CARGO_TERM_PROGRESS_WIDTH` from the local terminal width.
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
- The script does not use `setsid`. macOS has no `setsid` command: <https://stackoverflow.com/questions/36590905/is-setsid-command-missing-on-os-x>.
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
| Every Cargo command | 2 | Call 1: up the pack, down the Cargo output and the exit code. Call 2: the target sync of [Target sync](target-sync.md), rsync with delta transfer. |
| `run` | 2 | As above for `cargo build`. Then `cargo run` runs locally and needs no call. |

Measured on `hetzner` on 2026-11-27, ping 13.5 ms: one call over the shared connection takes about 68 ms. A target sync without changes of a 37-unit project takes about 290 ms with the timestamp rule of [Timestamps](target-sync.md#timestamps).

A repair (`stale tree` or `stale env`) adds one call. It occurs after a wipe, on a new host, or after a change of the dev shell.

## Limits

| Setting | Value | Decision |
|---|---|---|
| `ConnectTimeout` | 30 s | D-029 |
| `ServerAliveInterval`, `ServerAliveCountMax` | 15 s, 4 | D-028 |
| Heartbeat interval, watchdog timeout | 15 s, 60 s | D-027 |
| `ControlPersist` | 60 minutes | D-013 |

Still open: the timeouts of the rustup download in plain mode. The slice that adds plain mode asks the user first.
