# Client features

## Publishing
- Select Nix store paths and their runtime closures for upload.
- Skip paths marked with configured upstream cache signatures.
- Serialize NARs and compress them with Zstandard on the client.
- Stream compressed NARs and the metadata needed for Nix binary-cache compatibility to the server.
- Authenticate uploads and support use in GitHub Actions.
- Report upload errors and support retrying failed uploads.

## Open questions
- How should the client select paths, configure credentials and control compression concurrency?
- How should signatures and metadata be produced and verified?
- How should the client behave when upstream signatures or server availability are uncertain?
