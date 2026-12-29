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


## Open questions
- How should FIFO ordering, storage reservations and hard disk limits interact with concurrent uploads?
- How should the server verify NAR contents, metadata and publisher authorization before making entries available?
- How should eviction handle a client that has received metadata but has not yet downloaded the NAR?
- What metrics and operational controls are needed to observe capacity and failures?
