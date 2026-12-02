# Environment

## Modes

The project selects the mode (D-003). The tool never changes the mode silently.

| Project | Mode |
|---|---|
| `flake.nix` at the workspace root | Nix mode |
| No `flake.nix` | Plain mode |

## Nix mode

The remote host runs Cargo inside the default dev shell of the project flake.

### Remote system

The client asks the remote host for its Nix system, for example `x86_64-linux`, once. It caches the answer for each host.

### Evaluation on the local machine

The client finds `devShells.<remote system>.default.drvPath` locally with `nix path-info --derivation`. This command uses the evaluation cache of Nix. `nix eval` does not.

Known limit: Nix cannot evaluate a flake directly in a SHA-256 git repository, because its libgit2 rejects the repository with `unknown object format 'sha256'`. A SHA-256 repository therefore works only in plain mode until Nix supports that object format. The tool does not switch to `path:` evaluation: that would copy the whole folder, target included, into the store.

Measured on 2026-11-27 for this repository: 42 to 50 ms without a change of a tracked file, and about 2 s after each change of a tracked file. The evaluation cache of Nix keys on the whole source tree, so each edit makes a new key.

The client therefore does not wait for the evaluation (D-021):

1. The client starts the remote call with the last derivation path that it found for this worktree and remote system.
2. In parallel, it runs the evaluation.
3. When the evaluation gives the same path, the client accepts the result of the call.
4. When the evaluation gives a different path, the client closes the call, so the remote script stops Cargo. It then runs the call again with the new path.

- The client accepts no result before the evaluation confirms the derivation. A command can therefore wait for the evaluation when the remote work finishes first.
- Without a known path, for example on the first call, the client waits for the evaluation before the call. The snapshot runs during this evaluation.
- The client waits for the evaluation before it acts on any end of the first call, also on a repair status. A `stale env` repair therefore always copies the confirmed derivation.
- When the evaluation fails, the client also stops the call. It reports the error of Nix and exits with 1. The output of the call can already be on the terminal.
- The client stores a path as the last known one only after the evaluation gave it.
- The target sync of a synced call starts only after the confirmation, so a local `target/` never receives outputs of a wrong dev shell.
- The client prints one line when it restarts a call for a new dev shell.
- When a call fails outside Cargo, for example on a lost connection, the client reports the error at once and does not wait for the evaluation.
- The derivation path is a hash of the whole environment. It changes exactly when the environment changes.
- Evaluation does not build. A macOS client can evaluate the dev shell of a Linux host. This was confirmed on 2026-11-27: a Linux machine evaluated `devShells.aarch64-darwin.default.drvPath` of this repository.
- The remote host never evaluates the flake. Without `.git`, a flake on the remote host would be a `path:` flake. Nix would then copy the whole source tree into the store after each edit.

### Realisation on the remote host

The host keeps one profile for each derivation, `envs/v1/<derivation hash>/profile`, shared by all workspaces (D-019). Each call carries the derivation path. Before the pack read, the remote script does one of these:

1. The profile of that derivation exists: start nothing. After the pack read, enter the profile.
2. The derivation is in the remote store: start the dev shell build as a background job, then read the pack. The build and the upload run at the same time (D-034). The job takes the lock `envs/v1/<derivation hash>/lock` and runs `nix develop <drv> --profile envs/v1/<derivation hash>/profile -c true`, unless a parallel call made the profile first. After the pack read, the script waits for the job, then enters the profile.
3. The derivation is not in the remote store: answer `stale env`. The client prints `cargo-offload: <host> does not have this dev shell yet; sending its recipe`, runs `nix copy --derivation --to ssh-ng://<host>`, and repeats the call once. The repeated call then starts the build as in step 2.

The remote script writes short phase lines on standard error. The tool reads no Nix log format (D-034).

| When | Line |
|---|---|
| The script starts the build job | `cargo-offload: building the dev shell on the remote host while the sources upload (first use of this dev shell there)` |
| The build job ends with success, after the pack read | `cargo-offload: dev shell ready after <N>s` |
| The build job fails, after the pack read | `cargo-offload: the dev shell build failed after <N>s` |

- `<N>` is the time in seconds from the start of the job, from `date +%s`.
- When the profile exists, the script prints no phase line and waits for nothing.
- A failed build ends the call with the exit code of `nix develop`, before `ready`. The client then reports a failed call. `nix develop --profile` creates the profile only after success, so a failed build leaves no profile.
- The build log of Nix goes to standard error. The build job reads `/dev/null` and sends its standard output to `/dev/null`, so the pack and the status line stay intact.
- The build job closes descriptor 9, so it never holds the workspace lock.
- When the script ends before the wait, an `EXIT` trap stops the build job. Examples: the client stops during the upload, or the pack read fails. The job then stops its running child, the lock tool or `nix develop`, and waits for it. The script waits for the job. No process outlives the call, and the kernel releases the dev shell lock.
- The job runs the lock tool and `nix develop` in the background and waits for each. A shell runs a trap only after its foreground child ends, so a waiting lock tool would delay the stop.
- The lock makes a dev shell build once, also when two worktrees start at the same time. The job of the second call waits for the lock, finds the profile, and ends.
- When the profile is gone at the end of the wait, the script builds it in the foreground under the same lock.
- Each call updates `envs/v1/<derivation hash>/last-use` and points `ws/<worktree key>/env` to the profile.
- The profile is a GC root, so Nix garbage collection keeps the dev shell.
- The first realisation of a dev shell on a host can fetch the nixpkgs registry entry, because `nix develop` looks up the shell that it starts. On `hetzner` on 2026-11-27 it printed `unpacking 'https://channels.nixos.org/nixpkgs-unstable/nixexprs.tar.zst' into the Git cache...` once. Entering an existing profile fetched nothing.
- The client sets no own timeout on the evaluation (D-033). The network stall limits of Nix and Ctrl-C bound it.

Measured on 2026-11-27: `nix develop` accepted a store derivation path. Entering an existing profile with `nix develop <profile> -c true` took 0.33 s.

`nix copy` reuses the shared SSH connection through `NIX_SSHOPTS`:

```sh
NIX_SSHOPTS="-o ControlMaster=auto -o ControlPath=<path> -o ControlPersist=60m" nix copy --derivation --to ssh-ng://<host> <drv>
```

- `ssh-ng://` runs `nix-daemon --stdio` through the login shell of the remote user. fish as the login shell did not break it.
- Nix splits `NIX_SSHOPTS` at white space and ignores quotes. A `ControlPath` with a space fails with `keyword controlpath extra arguments at end of line`. The control path of the tool therefore contains no white space.
- `nix develop <drv> --profile env` registers the profile link as a GC root. `nix-store --gc --print-roots` listed `env-1-link`.

Evidence on `hetzner` (Nix 2.35.6), 2026-11-27, for the dev shell of this repository:

| Step | Result |
|---|---|
| Local `nix eval --raw .#devShells.x86_64-linux.default.drvPath` | 2.3 s |
| `nix copy --derivation --to ssh-ng://hetzner <drv>`, first time | 3,158 paths in 3.46 s. `ssh -v` printed `mux_client_request_session: master session id: 2` and opened no new connection. |
| The same `nix copy`, all paths present | 0 paths in 0.57 s |
| `nix develop <drv> --profile <dir>/env -c true`, first time | 21.6 s. Nix substituted the closure. |
| The same command, profile present | 0.165 s |
| `nix develop <dir>/env -c cargo --version`, three times | 55 ms, 56 ms, 57 ms. Output: `cargo 1.88.0 (873a06493 2025-05-10)` |
| `nix develop <dir>/env -c true` | 51 ms |

### mbx cache sharing between workspaces

Two remote workspaces of the same commit share the mbx cache. The second build gets a cache hit for each unit.

- `nix develop <profile> -c` runs the `shellHook` of the dev shell. The mbx Cargo wrapper from `${mbx}/libexec/mbx` was therefore first on `PATH`.
- The first call realised the dev shell and built mbx 1.31.0 from source on the remote host. mbx is not in the public binary cache.

Evidence on `hetzner`, 2026-11-27. The test used a throwaway flake: input `github:jdx/mr-boxington/v1.31.0` (package `mbx`), nixpkgs from that input, `cargo` and `rustc` 1.95.0. The project was the old root package of this repository, synced as a pack into `ws1/src` and `ws2/src`. `MBX_CACHE_DIR` pointed to a scratch folder. Both workspaces used the same `CARGO_HOME`.

| Step | Result |
|---|---|
| `nix copy --derivation` of the dev shell | 1,403 paths in 5.6 s |
| `nix develop <drv> --profile env -c true`, with mbx built from source | 254 s |
| `cargo build` in `ws1`, first build | 10.06 s. `mbx[cache]: 0 hits, 0 misses, 43 not looked up, 2 bypassed; 0 B downloaded, 0 B uploaded, 187.1 MiB stored locally` |
| `cargo build` in `ws2`, same commit | 0.41 s. `mbx[cache]: 43 hits, 0 misses; 0 B downloaded, 0 B uploaded, 0 B stored locally` |

mbx links `target` in each work tree to a managed folder under its cache folder.

### Consequences

- The remote host gets the same rustc, linker, native libraries, and environment variables as the local dev shell.
- When the dev shell provides mbx, the remote host uses the same mbx version, so cache keys match.
- `+toolchain` arguments are refused in Nix mode. The flake owns the toolchain.

## Plain mode

The remote host runs Cargo with the toolchain of the project through rustup (D-003).

### rustup

The guard of the script looks for rustup before the pack read:

1. `rustup` on the remote `PATH`: the tool uses it, with its own `RUSTUP_HOME`.
2. Else the rustup of the tool in `~/.cache/cargo-offload/rustup`: the script puts its `cargo/bin` first on `PATH` and sets `RUSTUP_HOME` to its `home`.
3. Else the script answers `missing rustup`. The client asks `[y/N]` on the local terminal, with no as the default (D-012). On yes, the repeated call installs rustup into `~/.cache/cargo-offload/rustup` without root. On no, or without an interactive terminal, the tool stops with an error and changes nothing. See [The `missing rustup` repair](transport.md#the-missing-rustup-repair).

The folder of the tool:

| Path | Content |
|---|---|
| `rustup/home/` | `RUSTUP_HOME`: the toolchains, the settings, and the downloads of rustup |
| `rustup/cargo/bin/` | `rustup` and its proxies. `rustup/cargo` is the `CARGO_HOME` of the installer only. |
| `rustup/lock` | Lock of the installation |

- Cargo never uses `rustup/cargo` as its `CARGO_HOME`. The crate folder stays `cargo-home/` at the local `CARGO_HOME` path (D-026).
- The installation changes nothing outside `~/.cache/cargo-offload`: `rustup-init` runs with `--no-modify-path`, so no shell profile changes.

The installation runs after the pack read, before `ready`, under the lock `rustup/lock` on descriptor 8, and checks for rustup again under the lock, so parallel calls install once. It prints `cargo-offload: installing rustup on the remote host (first use of plain mode there)` on standard error (the phase `rustup` of the dashboard), then:

1. It takes the system from `uname -s` (`Linux`, `Darwin`) and `uname -m` (`x86_64` or `amd64`, `aarch64` or `arm64`), and downloads `https://static.rust-lang.org/rustup/dist/<processor>-<system>/rustup-init`, for example `x86_64-unknown-linux-gnu`. Other systems stop with an error.
2. The download uses `curl`, else `wget`, else it stops with an error. The limits are those of D-049 and no other: a connect timeout of 30 s, a stop after 60 s without progress, no total limit, and no retry.
   - curl: `--connect-timeout 30 --speed-limit 1 --speed-time 60`. curl stops a transfer that stays below 1 byte per second for 60 s, which is 60 s without progress (<https://curl.se/docs/manpage.html#--speed-limit>, <https://curl.se/docs/manpage.html#--speed-time>, <https://curl.se/docs/manpage.html#--connect-timeout>). curl does not retry without `--retry` and has no total limit without `--max-time`. The other options: `--proto =https --tlsv1.2 --fail --silent --show-error --location`.
   - wget: `--connect-timeout=30 --read-timeout=60 --tries=1`. The read timeout is the time without data; `--tries=1` turns off the 20 tries of wget (<https://www.gnu.org/software/wget/manual/wget.html#Download-Options>). Name resolution keeps the timeout of the system resolver, because the connect timeout of wget covers only the TCP connection.
3. It runs `rustup-init -y --no-modify-path --default-toolchain none` with `RUSTUP_HOME=rustup/home` and `CARGO_HOME=rustup/cargo`, and removes the downloaded file. The toolchain step installs the toolchain.

### Toolchain

- The toolchain comes from `rust-toolchain.toml` or `rust-toolchain` in the folder of the command or a folder above it in the worktree, as rustup looks for it. The client checks the local worktree; the remote work tree has the same files. Without such a file, the script sets `RUSTUP_TOOLCHAIN=stable`. With one, it removes a `RUSTUP_TOOLCHAIN` of the remote host, so the file decides. A toolchain file above the worktree selects the local toolchain only.
- An after-pack step in the work folder asks `RUSTUP_AUTO_INSTALL=0 rustup which cargo`. When the toolchain is missing, it prints `cargo-offload: installing the Rust toolchain of the project on the remote host` (the phase `toolchain` of the dashboard) and runs `rustup toolchain install --no-self-update`, with `stable` when no file decides. Without a name, rustup 1.28 and later install the toolchain of the file with its components and targets. Older rustup ignores `RUSTUP_AUTO_INSTALL` and installs the toolchain in the question, without the phase line. `--no-self-update` keeps the rustup of the host as it is.
- The step installs only a missing toolchain. A component that a toolchain file adds later to an installed toolchain is not added; `rustup component add` on the host adds it.
- The toolchain download keeps the retry and timeout behavior of rustup (D-049).
- The step puts the `bin` folder of the toolchain first on `PATH`. Cargo then runs as the `cargo` of the toolchain, not as a rustup proxy: in the namespace of the path method, the local `CARGO_HOME` path covers a remote `~/.cargo/bin` of the same path, and its proxies are gone there (D-026).
- When local Cargo comes from rustup, the namespace mirrors the selected remote `RUSTUP_HOME` (the host's `RUSTUP_HOME` or `~/.rustup`, or the tool's `rustup/home`) at the absolute local rustup path (D-026 amendment, 2026-12-01). The bind is writable so toolchain and component writes reach the real remote rustup home. Remote Cargo gets `RUSTUP_HOME` at the mirrored path, and the toolchain `bin` below it goes first on `PATH`; `clippy-driver` therefore has the same absolute path on both sides. Already-equal paths need no bind or environment override. Without the namespace, or with a Nix or distribution Cargo, plain-mode `clippy` warns once per host that local `cargo clippy` rebuilds the workspace crates because the driver paths differ.
- A `+toolchain` argument is refused, as in Nix mode: local Cargo continues from the remote build only with the same toolchain, so the project owns it.
- After a synced call, local Cargo finds the units fresh only with the same toolchain release. `stable` can be another release on each machine, so a project that builds on both sides names an exact version in `rust-toolchain.toml`.

### The rest of the call

- The same paths (D-026), the local file times (D-043), the target sync, and the `MBX_*` settings work as in Nix mode. Cargo runs from the toolchain, so mbx does not run; the `MBX_*` words of the command have no effect.
- The client asks the remote host for its system with `uname -s -m`, once for each host, because the host can lack Nix. The answer goes into the same cache as the system of Nix mode, in the names of Nix, for example `x86_64-linux`.
- The tool uses the default target of the remote host. It never adds `--target` by itself.

### Plain mode on NixOS clients

A host without Nix links programs against the dynamic loader of its distribution, for example `/lib64/ld-linux-x86-64.so.2`. A NixOS client has no working loader at that path, so it cannot start such a program. By default NixOS puts a stub there (`environment.stub-ld`): on this client, `/lib64/ld-linux-x86-64.so.2` links to `/nix/store/x3s75zb4sv65p0m8cs5mhgy4ai6ci474-stub-ld-x86_64-unknown-linux-musl`, which only prints `Could not start dynamically linked executable` and fails. Measured on 2026-11-30: a program built in plain mode on `hetzner` (Arch Linux) stopped on the NixOS client with that message and exit code 127, while local Cargo found all its units `Fresh`.

`cargo offload run` therefore checks the program before the local `cargo run` (D-054):

1. After the sync, the client runs `cargo build --message-format=json` with the Cargo arguments of `run`, without output. It finds every unit fresh, and its messages name the program that `cargo run` starts: the one executable of a `bin` or `example` target.
2. The client reads the ELF header, the program headers, and the `PT_INTERP` segment of that program, not the whole file.
3. The interpreter counts as missing when it does not exist, or when its canonical path is a Nix store path whose name after the hash starts with `stub-ld`. A loader of `programs.nix-ld` passes. For a missing interpreter, the client stops with exit code 1 and does not run `cargo run`. The message names the program and the loader, says that it is missing or only the stub of NixOS, and suggests `programs.nix-ld` on NixOS or a flake, so the remote host builds in Nix mode.

- A statically linked program has no interpreter and passes.
- The check passes when it cannot decide, and `cargo run` reports its own error: the build fails, the messages name no program or several (`cargo run` then picks by `default-run` or refuses), the program cannot be read, or it is no ELF file.
- The check applies in both modes. In Nix mode, the interpreter is a store path of the dev shell, which exists locally once the dev shell was entered here.
- The build of the check is silent. It compiles only when the sync left a unit stale; `cargo run` then shows nothing to compile.
