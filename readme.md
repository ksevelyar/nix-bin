# Nix Bin [![CI](https://github.com/ksevelyar/nix-bin/actions/workflows/ci.yml/badge.svg)](https://github.com/ksevelyar/nix-bin/actions/workflows/ci.yml) [![Crates.io](https://img.shields.io/crates/v/nix-bin.svg)](https://crates.io/crates/nix-bin)

![Nix Bin logo](https://raw.githubusercontent.com/ksevelyar/nix-bin/main/doc/logo-small.png)

Nix Bin is a lightweight binary cache for resource-constrained servers, such as a VPS with one CPU and 1 GB of RAM.

NARs are compressed on the client and streamed to the server. When the storage limit is reached, the server evicts the oldest entries to make room. The default limit is 10 GiB.

## Documentation

- [Configuration](doc/configuration.md)
- [Features](doc/features/)

## Alternatives

[Attic](https://github.com/zhaofengli/attic) supports chunk-level deduplication and time-based garbage collection. It compresses data on the server, whereas Nix Bin compresses NARs on the client and evicts old entries when its storage limit is reached.
