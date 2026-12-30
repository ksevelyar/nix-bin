# Eviction

## Requirements

- Use a configurable 10 GiB initial storage limit.
- Allow the limit to be configured through an argument or `NIX_BIN_STORAGE_LIMIT`, using human-readable sizes such as `2MiB` and `10GiB`.
- Evict the oldest completed entry whose archive is not being downloaded when an upload needs space.
- Count completed entries, metadata, temporary uploads, and archives in use by downloads against the storage limit.
- Do not evict incomplete uploads or archives being downloaded. Reject an upload if it cannot fit after evicting available entries.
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
4. Check that stored data, metadata, and temporary files total no more than 2 MiB.

### 3. User configures the storage limit through an environment variable

1. Start an empty cache with `NIX_BIN_STORAGE_LIMIT=2MiB` and no `--storage-limit` argument. Create a signed store path whose compressed NAR is larger than 2 MiB.
2. Attempt to publish the path.
3. Check that the upload is rejected and the path is not available from the cache.

### 4. Users publish packages concurrently when the cache is full

1. Start an empty cache with `--storage-limit 2560KiB`. Publish B1, then B2, with compressed NAR sizes of approximately 1 MiB and 1.4 MiB respectively.
2. Start uploads of A1 and A2, each with a compressed NAR of approximately 1.5 MiB. Pause each upload after the server has received approximately 1.2 MiB.
3. Check that B1 and B2 have been evicted and that both uploads are still in progress.
4. Resume A1 while A2 remains paused. Check that A1 is rejected because there is not enough space for both incomplete uploads.
5. Resume A2. Check that A2 succeeds and can be retrieved intact.
6. Check that A1 is unavailable and that stored data, metadata, and temporary files total no more than 2.5 MiB.

### 5. User retries after an interrupted upload

1. Start an empty cache with `--storage-limit 2MiB`. Create a package with a compressed NAR of approximately 1.5 MiB.
2. Start publishing the package and interrupt the upload after the server has received approximately 1 MiB.
3. Check that the incomplete package is unavailable and its temporary storage is released.
4. Publish the package again. Check that it succeeds and can be retrieved intact.
5. Check that stored data, metadata, and temporary files total no more than 2 MiB.

### 6. User downloads a package while another user publishes

1. Start an empty cache with `--storage-limit 128MiB`. Create three packages A, B and C with distinct compressed NARs of approximately 60 MiB each. Publish A, then B.
2. Start a controlled download of A and pause it before the server finishes sending the archive.
3. Publish C while the download remains paused. Check that C succeeds, B is evicted, and A remains available.
4. Resume the download and check that A's contents arrive intact.
5. Check that actual occupied storage remains within 128 MiB throughout.

## Open questions

- What metrics and operational controls are needed to observe capacity and failures?
