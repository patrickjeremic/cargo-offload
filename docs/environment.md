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
- The target sync starts only after the confirmation, so a local `target/` never receives outputs of a wrong dev shell.
- The client prints one line when it restarts a call for a new dev shell.
- When a call fails outside Cargo, for example on a lost connection, the client reports the error at once and does not wait for the evaluation.
- The derivation path is a hash of the whole environment. It changes exactly when the environment changes.
- Evaluation does not build. A macOS client can evaluate the dev shell of a Linux host. This was confirmed on 2026-11-27: a Linux machine evaluated `devShells.aarch64-darwin.default.drvPath` of this repository.
- The remote host never evaluates the flake. Without `.git`, a flake on the remote host would be a `path:` flake. Nix would then copy the whole source tree into the store after each edit.

### Realisation on the remote host

The host keeps one profile for each derivation, `envs/<derivation hash>/profile`, shared by all workspaces (D-019). Each call carries the derivation path. Before the pack read, the remote script does one of these:

1. The profile of that derivation exists: start nothing. After the pack read, enter the profile.
2. The derivation is in the remote store: start the dev shell build as a background job, then read the pack. The build and the upload run at the same time (D-034). The job takes the lock `envs/<derivation hash>/lock` and runs `nix develop <drv> --profile envs/<derivation hash>/profile -c true`, unless a parallel call made the profile first. After the pack read, the script waits for the job, then enters the profile.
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
- Each call updates `envs/<derivation hash>/last-use` and points `ws/<worktree key>/env` to the profile.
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

The remote host runs Cargo through rustup.

- When `rustup` is on the remote `PATH`, the tool uses it.
- When `rustup` is absent, the tool asks `[y/N]` on the local terminal (D-012). On yes, it installs rustup into `~/.cache/cargo-offload/rustup` without root. On no, or without an interactive terminal, it stops with an error.
- rustup reads `rust-toolchain.toml` or `rust-toolchain` from the synced work tree and installs that toolchain.
- The tool uses the default target of the remote host. It never adds `--target` by itself.
- mbx runs only when the remote `PATH` provides the mbx Cargo wrapper.
