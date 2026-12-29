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
      buildBinary = name:
        pkgs.rustPlatform.buildRustPackage {
          pname = name;
          version = manifest.package.version;
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          cargoBuildFlags = ["--bin" name];
          doCheck = false;
          nativeBuildInputs = [pkgs.makeWrapper];
          postInstall = ''
            wrapProgram "$out/bin/${name}" --prefix PATH : ${pkgs.lib.makeBinPath [pkgs.zstd]}
          '';
        };
    in rec {
      client = buildBinary "nix-bin";
      server = buildBinary "nix-bin-server";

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
        rust-analyzer
        rustc
        rustfmt
        util-linux
        zstd
        (writeShellScriptBin "ci" ''
          set -euo pipefail
          cargo fmt --all -- --check
          cargo clippy --locked --all-features --all-targets -- -D warnings
          nix build --out-link target/feature-test-bin
          NIX_BIN_DIR="$PWD/target/feature-test-bin/bin" cargo test --locked
        '')
      ];
    };
  };
}
