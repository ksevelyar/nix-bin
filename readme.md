# Nix Bin [![CI](https://github.com/ksevelyar/nix-bin/actions/workflows/ci.yml/badge.svg)](https://github.com/ksevelyar/nix-bin/actions/workflows/ci.yml)

![Nix Bin logo](https://raw.githubusercontent.com/ksevelyar/nix-bin/main/doc/logo-small.png)

Nix Bin is a lightweight binary cache for resource-constrained servers, such as a VPS with one CPU and 1 GB of RAM.

NARs are compressed on the client and streamed to the server. When the storage limit is reached, the server evicts the oldest entries to make room. The default limit is 10 GiB.

## Server

Add the input and server module to your existing `flake.nix`:

```nix
{
  inputs = {
    nix-bin.url = "github:ksevelyar/nix-bin";
    nix-bin.inputs.nixpkgs.follows = "nixpkgs";
    agenix.url = "github:ryantm/agenix";
    agenix.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = {nixpkgs, nix-bin, agenix, ...}: {
    nixosConfigurations.cluster-0 = nixpkgs.lib.nixosSystem {
      modules = [
        nix-bin.nixosModules.default
        agenix.nixosModules.default
        ./configuration.nix

        ({config, ...}: {
          age.secrets.nix-bin.file = ./secrets/nix-bin.age;

          services.nix-bin = {
            enable = true;
            listen = "127.0.0.1:4224";
            storage = "/var/lib/nix-bin";
            storageLimit = "10GiB";
            skipSignedBy = ["cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY="];
            environmentFile = config.age.secrets.nix-bin.path;
          };

          security.acme.acceptTerms = true;
          security.acme.defaults.email = "you@example.com";
          networking.firewall.allowedTCPPorts = [80 443];

          services.nginx = {
            enable = true;
            recommendedProxySettings = true;
            virtualHosts."cache.rusty-cluster.net" = {
              enableACME = true;
              forceSSL = true;
              locations."/" = {
                proxyPass = "http://127.0.0.1:4224";
                extraConfig = ''
                  client_max_body_size 0;
                  proxy_request_buffering off;
                '';
              };
            };
          };
        })
      ];
    };
  };
}
```

[Agenix](https://github.com/ryantm/agenix) and nginx are not required. You can use other tools to manage secrets and provide HTTPS.

The environment file must contain `NIX_BIN_UPLOAD_TOKEN` and `NIX_BIN_SIGNING_KEY`.

You can generate the signing key and upload token as follows:

```sh
nix key generate-secret --key-name cache.rusty-cluster.net-1 > signing-key
nix run nixpkgs#openssl -- rand -hex 32 > upload-token
nix key convert-secret-to-public < signing-key
```

## Client

To use the cache read-only, add the following settings:
```nix
nix.settings = {
  extra-substituters = ["https://cache.rusty-cluster.net"];
  extra-trusted-public-keys = ["cache-key-name:BASE64_PUBLIC_KEY"];
};
```

To publish to the cache, add the client:

```nix
{
  inputs = {
    nix-bin.url = "github:ksevelyar/nix-bin";
    nix-bin.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = {nixpkgs, nix-bin, ...}: {
    nixosConfigurations.cluster-0 = nixpkgs.lib.nixosSystem {
      modules = [
        ./configuration.nix

        ({pkgs, ...}: {
          environment.systemPackages = [
            nix-bin.packages.${pkgs.stdenv.hostPlatform.system}.client
          ];

          nix.settings = {
            extra-substituters = ["https://cache.rusty-cluster.net"];
            extra-trusted-public-keys = ["cache-key-name:BASE64_PUBLIC_KEY"];
          };
        })
      ];
    };
  };
}
```

Publish the current system and its runtime closure:
```console
nix-bin --server https://cache.rusty-cluster.net /run/current-system
```

### GitHub Actions example

```yaml
name: Build
on:
  push:
  pull_request:

permissions:
  contents: read

jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: cachix/install-nix-action@v31
        with:
          extra_nix_config: |
            experimental-features = nix-command flakes
            extra-substituters = https://cache.rusty-cluster.net
            extra-trusted-public-keys = cache-key-name:BASE64_PUBLIC_KEY
      - run: nix build .#nixosConfigurations.cluster-0.config.system.build.toplevel
      - name: Publish to binary cache
        env:
          NIX_BIN_UPLOAD_TOKEN: ${{ secrets.NIX_BIN_UPLOAD_TOKEN }}
        run: nix run --inputs-from . nix-bin#client -- --server https://cache.rusty-cluster.net ./result
```

### Client environment variables
| Key | Default | Purpose |
| --- | --- | --- |
| `NIX_BIN_UPLOAD_TOKEN` | Required unless `--token` is provided | Authenticate uploads to the server. |
| `NIX_BIN_SKIP_SIGNED_BY` | `cache.nixos.org` public key | Skip paths signed by any key in the comma-separated list. |

Both the client and server skip paths signed by configured upstream caches. The client avoids
compressing them, and the server rejects them on upload.

## Arm
The client and server both build for `aarch64-linux` and pass the feature test suite under QEMU emulation.

## Alternatives

[Attic](https://github.com/zhaofengli/attic) supports chunk-level deduplication and time-based garbage collection. It compresses data on the server, whereas Nix Bin compresses NARs on the client and evicts old entries when its storage limit is reached.
