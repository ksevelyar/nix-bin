# Publishing

## Requirements

- Allow users to select Nix store paths and publish their runtime closures from the normal local store or a relocated local store. Remote stores and custom physical store directories are out of scope.
- Skip paths signed by configured upstream cache keys.
- Reject uploads signed by configured upstream cache keys or carrying invalid signatures that claim those keys.
- Compress NARs with Zstandard on the client and upload them with the metadata needed for Nix binary-cache compatibility.
- Authenticate uploads and support use in GitHub Actions.
- Report upload errors and support retrying failed uploads.
- Show the aggregate compressed upload speed in an interactive terminal.
- Report each successfully uploaded store name and its compressed archive size.
- Keep memory use bounded without buffering whole NARs in memory.
- Allow users to configure concurrency for cache checks and uploads; default to 10.

## User Scenarios

### 1. User publishes a package from the current system

1. Start an empty cache with upload credentials and create an `opossum-message` executable in the local Nix store. Its runtime closure contains a shell. Neither path is marked for upstream skipping.
2. Publish the executable's store path using the credentials.
3. Check that the command succeeds and that the cache serves metadata and an archive for every path in the runtime closure.
4. Check that the executable's metadata lists its runtime references.
5. Check that non-interactive output has one line per uploaded path in the form `<store-name> <compressed-size>`.

### 2. User republishes a package already in the cache

1. Start an empty cache with upload credentials and create a signed store path with no runtime dependencies. Publish the path and check that it is available from the cache.
2. Publish the same path again, while observing the requests sent to the cache.
3. Check that the command succeeds and requests the path's metadata.
4. Check that the path is still available from the cache.

### 3. User submits a duplicate upload

1. Start an empty cache with upload credentials and create a signed store path with no runtime dependencies. Prepare a valid upload for the path.
2. Submit the upload directly to the cache and check that it succeeds.
3. Submit the same upload again and check that it succeeds.
4. Check that the published metadata and archive are unchanged and that the entry retains its original age.

### 4. User publishes a package with an upstream-cached dependency

1. Start an empty cache with upload credentials. Create a locally signed `opossum-message` executable whose runtime closure includes a shell.
2. Mark the shell with a valid signature from a configured upstream cache, such as `cache.nixos.org`. The executable has no configured upstream signature.
3. Publish the executable's store path while observing uploads to the cache.
4. Check that the command succeeds and uploads the executable, but does not upload the shell.
5. Check that the executable's metadata still lists the shell as a runtime reference.

### 5. User submits an upstream-signed upload

1. Start an empty cache configured with an upstream public key and prepare a valid upload signed by its corresponding key.
2. Submit the upload directly to the cache.
3. Check that the cache rejects the upload and stores neither the metadata nor the archive.

### 6. User submits an upload with an invalid upstream signature

1. Start an empty cache configured with an upstream public key and prepare an upload with an invalid signature claiming that key.
2. Submit the upload directly to the cache.
3. Check that the cache rejects the upload and stores neither the metadata nor the archive.

### 7. User publishes package using upload token from environment

1. Start an empty cache with upload credentials and create a signed store path.
2. Set `NIX_BIN_UPLOAD_TOKEN` to the upload token and publish the path without a `--token` argument.
3. Check that publishing succeeds and the path is available from the cache.

### 8. User watches uploads in an interactive terminal

1. Start an empty cache and create a closure with 3 paths. Arrange for the uploads to overlap and remain active long enough to observe.
2. Publish the closure with `--pool 3` in an interactive terminal.
3. Check that progress appears in the form `Uploading <speed>/s` and reflects the combined compressed upload rate.
4. Check that each completed path is reported as `<store-name> <compressed-size>`.
5. Check that the progress line is cleared when publishing completes.

### 9. User configures the pool

1. Start a cache containing 6 paths from a 12-path closure. Arrange for cache checks and uploads to remain open until 3 requests are in progress.
2. Publish the closure with `--pool 3` and observe both phases.
3. Check that the peak concurrency is 3 for cache checks and 3 for uploads.
4. Check that publishing succeeds and all 12 paths are available from the cache.
