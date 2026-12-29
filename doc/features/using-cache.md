# Using the cache

## Requirements

- Serve the standard Nix binary-cache read interface.
- Allow the cache storage directory to be configured.
- Preserve the metadata and signatures needed to retrieve and verify paths.
- Sign cached paths so consumers can verify them using the cache's public key.
- Store uploaded compressed NARs without recompressing them and reuse already stored complete NARs. Chunk-level deduplication is out of scope for the first version.
- Publish metadata and archives atomically and recover safely from interrupted uploads or restarts.
- Keep memory use bounded without buffering whole NARs in memory.

## User Scenarios

### 1. User uses a package from the binary cache

1. Start a cache containing a signed `opossum-message` executable and its runtime closure. Set up a separate empty Nix store that trusts the signing key and has no other binary caches configured.
2. Ask Nix to copy the executable's store path from the cache into the separate store.
3. Check that the copy succeeds without building the executable or its dependencies.
4. Check that every path in the closure is present and valid in the separate store.
5. Run the executable and check that it prints `The opossum screams from the bin...`.

### 2. User configures storage directory through environment variable

1. Start an empty cache with `NIX_BIN_STORAGE` set to a selected directory and no `--storage` argument.
2. Publish a signed store path.
3. Check that the selected directory contains the published metadata and archive.

### 3. User uses unsigned package signed by cache server

1. Start an empty cache with a signing key. Create an unsigned `opossum-message` executable and its runtime closure in a local Nix store.
2. Publish the executable to the cache.
3. Copy the executable from the cache into a separate empty Nix store that trusts only the cache's public key.
4. Check that the copy succeeds and the executable runs and prints `The opossum screams from the bin...`.

## Open questions

- How should eviction handle a client that has received metadata but has not yet downloaded the NAR?
