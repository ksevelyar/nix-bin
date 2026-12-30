{
  inputs.nixpkgs.url = "github:nixos/nixpkgs/nixos-26.11";

  outputs = {
    self,
    nixpkgs,
    ...
  }: let
    system = "x86_64-linux";
    pkgs = nixpkgs.legacyPackages.${system};
  in {
    formatter.${system} = pkgs.alejandra;

    nixosModules.default = import ./service.nix self;

    packages = nixpkgs.lib.genAttrs ["x86_64-linux" "aarch64-linux"] (system: let
      pkgs = nixpkgs.legacyPackages.${system};
      manifest = pkgs.lib.importTOML ./Cargo.toml;
    in rec {
      client = pkgs.rustPlatform.buildRustPackage {
        pname = "nix-bin";
        version = manifest.package.version;
        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;
        nativeBuildInputs = [pkgs.pkg-config];
        buildInputs = [pkgs.zstd];
        cargoBuildFlags = ["--bin" "nix-bin"];
        doCheck = false;
      };

      server = pkgs.rustPlatform.buildRustPackage {
        pname = "nix-bin-server";
        version = manifest.package.version;
        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;
        nativeBuildInputs = [pkgs.pkg-config];
        buildInputs = [pkgs.zstd];
        cargoBuildFlags = ["--bin" "nix-bin-server"];
        doCheck = false;
      };

      default = pkgs.symlinkJoin {
        name = "nix-bin";
        paths = [client server];
      };
    });

    devShells.${system}.default = pkgs.mkShell {
      packages = with pkgs; [
        cargo
        cargo-release
        clippy
        nix
        rust-analyzer
        rustc
        rustfmt
        util-linux
        zstd
        (writeShellScriptBin "ci" ''
          set -euo pipefail
          cargo fmt --all -- --check
          cargo clippy --locked --all-features --all-targets -- -D warnings
          nix build --no-link
          cargo test --locked
        '')
      ];
    };
  };
}
