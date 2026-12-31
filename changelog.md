# Changelog

## Unreleased
* Check cache entries and upload paths concurrently, with concurrency configured by `--pool`.
* Show aggregate upload speed in interactive terminals.

## 0.1.0
* Publish Nix store paths to a binary cache.
* Skip paths already signed by trusted caches.
* Limit storage and evict old entries.
* Deploy with the NixOS module or standalone packages.
