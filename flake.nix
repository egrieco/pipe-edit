{
  description = "pipe-edit: a TUI editor for data piped from stdin or the clipboard";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

    crane = {
      url = "github:ipetkov/crane";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, crane, rust-overlay, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];

      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f system);

      # Everything that depends on the target system.
      perSystemFn = system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };

          # Pinned Rust toolchain (matches rust-toolchain.toml).
          toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

          # Crane configured with the pinned toolchain.
          craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

          commonArgs = {
            # Minimal, cargo-only source (no .git, tests, docs, design/, ...).
            src = craneLib.cleanCargoSource (craneLib.path ./.);

            strictDeps = true;

            nativeBuildInputs = with pkgs; [
              pkg-config # locate libgit2, wayland, x11, ...
              cmake      # some -sys crates need CMake at build time
              git        # build.rs (built crate) captures git metadata
              gcc
            ];

            buildInputs = with pkgs; [
              # git2 / libgit2-sys (used by build.rs via the `built` crate)
              libgit2
              openssl
              zlib
              libssh2

              # arboard clipboard backends (Wayland + X11)
              wayland
              libxkbcommon
              libx11
              libxcb
            ];
          };

          # Pre-build dependency artifacts, shared across build and checks.
          cargoArtifacts = craneLib.buildDepsOnly commonArgs;

          pipe-edit = craneLib.buildPackage (commonArgs // {
            cargoArtifacts = cargoArtifacts;
          });
        in
        {
          packages.default = pipe-edit;

          apps.default = {
            type = "app";
            program = "${pipe-edit}/bin/pipe-edit";
          };

          devShells.default = craneLib.devShell {
            checks = self.checks.${system};

            inputsFrom = [ pipe-edit ];

            packages = [
              toolchain
              pkgs.rust-analyzer
            ];

            RUST_BACKTRACE = "1";

            shellHook = ''
              echo "pipe-edit development environment"
              echo "Rust version: $(rustc --version)"
              echo "Cargo version: $(cargo --version)"
            '';
          };

          # Mirror the cargo gates from the project's CI.
          checks = {
            inherit pipe-edit;

            fmt = craneLib.cargoFmt (commonArgs // {
              cargoArtifacts = cargoArtifacts;
            });

            clippy = craneLib.cargoClippy (commonArgs // {
              cargoArtifacts = cargoArtifacts;
              cargoClippyExtraArgs = "--all-targets --all-features -- -D warnings";
            });

            test = craneLib.cargoTest (commonArgs // {
              cargoArtifacts = cargoArtifacts;
            });
          };
        };

      perSystem = forAllSystems perSystemFn;
    in
    {
      packages = nixpkgs.lib.mapAttrs (_: s: s.packages) perSystem;
      apps = nixpkgs.lib.mapAttrs (_: s: s.apps) perSystem;
      devShells = nixpkgs.lib.mapAttrs (_: s: s.devShells) perSystem;
      checks = nixpkgs.lib.mapAttrs (_: s: s.checks) perSystem;
    };
}
