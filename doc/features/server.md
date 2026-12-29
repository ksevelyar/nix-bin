# Server features

## Binary cache
- Serve the standard Nix binary-cache read interface.
- Accept authenticated uploads and stream compressed NARs to local disk without recompressing them.
- Store complete compressed NARs and reuse already stored objects. Chunk-level deduplication is out of scope for the first version.
- Publish metadata and archives atomically and recover safely from interrupted uploads or restarts.
- Bound memory usage and avoid buffering whole NARs in memory.

## Storage and eviction
- Use a configurable 10 GiB initial storage budget.
- Evict the oldest entries when new entries need space, rather than relying on age-based retention.
- Account for stored data, metadata and temporary uploads; reject entries that cannot fit safely.
- Coordinate uploads, eviction and downloads so concurrent operations do not corrupt the cache.


## User Scenarios

### 1. User uses a package from the binary cache

1. Start a cache containing a signed `opossum-message` executable and its runtime closure. Set up a separate empty Nix store that trusts the signing key and has no other binary caches configured.
2. Ask Nix to copy the executable's store path from the cache into the separate store.
3. Check that the copy succeeds without building the executable or its dependencies.
4. Check that every path in the closure is present and valid in the separate store.
5. Run the executable and check that it prints `The opossum screams from the bin...`.

## Open questions
- How should FIFO ordering, storage reservations and hard disk limits interact with concurrent uploads?
- How should the server verify NAR contents, metadata and publisher authorization before making entries available?
- How should eviction handle a client that has received metadata but has not yet downloaded the NAR?
- What metrics and operational controls are needed to observe capacity and failures?
