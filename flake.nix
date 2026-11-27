{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    mr-boxington = {
      url = "github:jdx/mr-boxington/v1.31.0";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      nixpkgs,
      rust-overlay,
      mr-boxington,
      ...
    }:
    let
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];

      forAllSystems = nixpkgs.lib.genAttrs supportedSystems;

      pkgsFor =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        };

      rustToolchainFor =
        system:
        let
          pkgs = pkgsFor system;
        in
        pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          rustToolchain = rustToolchainFor system;
        in
        {
          default = pkgs.rustPlatform.buildRustPackage {
            pname = "cargo-offload";
            version = "0.1.0";
            src = pkgs.lib.cleanSource ./.;
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = [
              rustToolchain
              pkgs.makeWrapper
            ];
            postInstall = ''
              wrapProgram $out/bin/offload \
                --prefix PATH : ${pkgs.lib.makeBinPath [ pkgs.rsync pkgs.openssh ]}
            '';
            meta = {
              description = "Offload Rust compilation to a remote server";
              license = pkgs.lib.licenses.mit;
              mainProgram = "offload";
            };
          };
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          rustToolchain = rustToolchainFor system;
          mbx = mr-boxington.packages.${system}.mbx;

          # The Linux linker of the dev shell: the Nix clang drives mold through
          # -fuse-ld=<absolute mold path>. This is the form that mbx uses for its own
          # managed linker, so mbx identifies the linker and caches native links.
          # Cargo takes both variables for the host target only, so WebAssembly and
          # other targets keep their own linkers.
          hostTarget = pkgs.stdenv.hostPlatform.rust.cargoEnvVarTarget;
          moldLinkerEnv = pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
            "CARGO_TARGET_${hostTarget}_LINKER" = "${pkgs.clang}/bin/clang";
            "CARGO_TARGET_${hostTarget}_RUSTFLAGS" = "-C link-arg=-fuse-ld=${pkgs.lib.getExe pkgs.mold}";
          };

          # Dev shell setup for the mbx build cache. The Cargo wrapper goes first on
          # PATH. Settings that stop mbx caching or target management are removed or
          # reported. MBX_DISABLE=1 runs plain Cargo.
          mbxShellHook = ''
            export PATH="${mbx}/libexec/mbx:$PATH"
            for variable in RUSTC_WRAPPER CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR; do
              if [ -n "''${!variable+x}" ]; then
                unset "$variable"
                if [ "$variable" = RUSTC_WRAPPER ]; then
                  echo "RUSTC_WRAPPER unset in this dev shell: mbx caches the build instead."
                else
                  echo "$variable unset in this dev shell: mbx manages target/ instead."
                fi
              fi
            done
            for variable in RUSTFLAGS CARGO_ENCODED_RUSTFLAGS; do
              if [ -n "''${!variable+x}" ]; then
                echo "$variable is set: it replaces the mold link flag of this dev shell, and Cargo links with the default linker of the toolchain."
              fi
            done
            # Every Cargo configuration file that Cargo reads, without duplicates.
            cargo_files=()
            seen=$'\n'
            dir="$PWD"
            while :; do
              cargo_files+=("''${dir%/}/.cargo/config.toml" "''${dir%/}/.cargo/config")
              [ "$dir" = / ] && break
              dir="$(dirname "$dir")"
            done
            cargo_files+=("''${CARGO_HOME:-$HOME/.cargo}/config.toml" "''${CARGO_HOME:-$HOME/.cargo}/config")
            for file in "''${cargo_files[@]}"; do
              case "$seen" in *$'\n'"$file"$'\n'*) continue ;; esac
              seen+="$file"$'\n'
              [ -r "$file" ] || continue
              shown="$file"
              [[ "$file" == "$HOME"/* ]] && shown="~''${file#"$HOME"}"
              for key in target-dir build-dir rustc-wrapper rustc-workspace-wrapper; do
                # Finds the key in the [build] table, as a dotted key at the top
                # level, or in a one-line inline table at the top level. Quoted
                # forms are matched. Other tables do not count.
                if ${pkgs.gawk}/bin/awk -v key="$key" '
                  BEGIN {
                    q = "[\"\047]?"
                    b = q "build" q
                    k = q key q
                  }
                  /^[[:space:]]*\[/ {
                    seen_header = 1
                    in_build = ($0 ~ "^[[:space:]]*\\[[[:space:]]*" b "[[:space:]]*\\][[:space:]]*(#.*)?$")
                    next
                  }
                  in_build && $0 ~ "^[[:space:]]*" k "[[:space:]]*=" { found = 1 }
                  !seen_header && $0 ~ "^[[:space:]]*" b "[[:space:]]*\\.[[:space:]]*" k "[[:space:]]*=" { found = 1 }
                  !seen_header && $0 ~ "^[[:space:]]*" b "[[:space:]]*=[[:space:]]*\\{" && $0 ~ "[{,][[:space:]]*" k "[[:space:]]*=" { found = 1 }
                  END { exit !found }
                ' "$file"; then
                  case "$key" in
                    rustc-wrapper) echo "build.rustc-wrapper is set in $shown: mbx runs that wrapper and does not cache the build. Remove it." ;;
                    rustc-workspace-wrapper) echo "build.rustc-workspace-wrapper is set in $shown: mbx runs that wrapper and does not cache workspace crates. Remove it." ;;
                    *) echo "$key is set in $shown: mbx does not manage target/ until you remove it." ;;
                  esac
                fi
              done
            done
          '';
        in
        {
          default = pkgs.mkShell (
            {
              buildInputs = [
                rustToolchain
                pkgs.cargo-nextest
                pkgs.rsync
                pkgs.openssh
              ];

              packages = [
                mbx
              ]
              ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
                pkgs.clang
                pkgs.mold
              ];

              # Cargo selects the linker of each target, so mbx selects none. This also
              # overrides a linker selection in the global mbx configuration.
              MBX_LINKER = "system";

              # Correct behavior on every machine, also with a different global mbx
              # configuration: restores are copies, new targets start empty, and
              # check and clippy get their own target lane.
              MBX_RESTORE_HARDLINK = "false";
              MBX_TARGET_SEED = "false";
              MBX_TARGET_LANES = "true";

              shellHook = mbxShellHook;
            }
            // moldLinkerEnv
          );
        }
      );
    };
}
