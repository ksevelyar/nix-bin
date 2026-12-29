# Eviction

## Requirements

- Use a configurable 10 GiB initial storage limit.
- Allow the limit to be configured through an argument or `NIX_BIN_STORAGE_LIMIT`, using human-readable sizes such as `2MiB` and `10GiB`.
- Evict the oldest entries when new entries need space, rather than relying on age-based retention.
- Account for stored data, metadata and temporary uploads; reject entries that cannot fit safely.
- Coordinate uploads, eviction and downloads so concurrent operations do not corrupt the cache.
- A failed upload may leave entries evicted to make room for it unavailable.

## User Scenarios

### 1. User publishes a package when the cache is full

1. Start an empty cache with `--storage-limit 3MiB`. Create three distinct signed store paths, A, B and C, with no runtime dependencies. Each path produces a compressed NAR between 1,100,000 and 1,200,000 bytes.
2. Publish A, then B, and check that both are available from the cache.
3. Retrieve A from the cache.
4. Publish C and check that the upload succeeds.
5. Check that A is no longer available, while B and C are still available.
6. Retrieve B and C into an empty store and check that their contents match the originals.
7. Check that stored data, metadata, and temporary files total no more than 3 MiB.

### 2. User publishes a package that exceeds the storage limit

1. Start an empty cache with `--storage-limit 2MiB`. Publish a signed store path A that fits within the limit. Create a second signed store path B whose compressed NAR is larger than 2 MiB.
2. Attempt to publish B.
3. Check that the upload is rejected and B is not available from the cache.
4. Check that A is still available from the cache.

### 3. User configures the storage limit through an environment variable

1. Start an empty cache with `NIX_BIN_STORAGE_LIMIT=2MiB` and no `--storage-limit` argument. Create a signed store path whose compressed NAR is larger than 2 MiB.
2. Attempt to publish the path.
3. Check that the upload is rejected and the path is not available from the cache.

## Open questions

- How should FIFO ordering, storage reservations and hard disk limits interact with concurrent uploads?
- What metrics and operational controls are needed to observe capacity and failures?
