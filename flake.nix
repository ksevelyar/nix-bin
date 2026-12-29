{
  inputs.nixpkgs.url = "github:nixos/nixpkgs/nixos-26.11";

  outputs = {nixpkgs, ...}: let
    system = "x86_64-linux";
    pkgs = nixpkgs.legacyPackages.${system};
  in {
    formatter.${system} = pkgs.alejandra;

    packages.${system} = let
      buildMember = member: let
        manifest = pkgs.lib.importTOML (./. + "/${member}/Cargo.toml");
        name = manifest.package.name;
      in
        pkgs.rustPlatform.buildRustPackage {
          pname = name;
          version = manifest.package.version;
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          cargoBuildFlags = ["-p" name];
          cargoTestFlags = ["-p" name];
        };
    in rec {
      client = buildMember "client";
      server = buildMember "server";

      default = pkgs.symlinkJoin {
        name = "nix-bin";
        paths = [client server];
      };
    };

    devShells.${system}.default = pkgs.mkShell {
      packages = with pkgs; [
        cargo
        clippy
        rust-analyzer
        rustc
        rustfmt
        (writeShellScriptBin "ci" ''
          set -euo pipefail
          cargo fmt --all -- --check
          cargo clippy --locked --all-features --workspace -- -D warnings
          nix build --out-link target/feature-test-bin
          NIX_BIN_DIR="$PWD/target/feature-test-bin/bin" cargo test --locked --workspace
        '')
      ];
    };
  };
}
