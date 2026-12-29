# Client features

## Publishing
- Select Nix store paths and their runtime closures for upload.
- Skip paths marked with configured upstream cache signatures.
- Serialize NARs and compress them with Zstandard on the client.
- Stream compressed NARs and the metadata needed for Nix binary-cache compatibility to the server.
- Authenticate uploads and support use in GitHub Actions.
- Report upload errors and support retrying failed uploads.

## User Scenarios

### 1. User publishes a package from the current system

1. Start an empty cache with upload credentials and create an `opossum-message` executable in the local Nix store. Its runtime closure contains a shell. Neither path is marked for upstream skipping.
2. Publish the executable's store path using the credentials.
3. Check that the command succeeds and that the cache serves metadata and an archive for every path in the runtime closure.
4. Check that the executable's metadata lists its runtime references.

## Open questions
- How should the client select paths, configure credentials and control compression concurrency?
- How should signatures and metadata be produced and verified?
- How should the client behave when upstream signatures or server availability are uncertain?
