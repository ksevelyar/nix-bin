# Publishing benchmark

The benchmark measures two clients concurrently uploading to one empty local server. The server and its child processes are pinned to one available logical CPU; the clients retain their inherited CPU affinity. Each client publishes a distinct closure of 42 store paths, for 84 paths total. Each compressed NAR is checked to be between 95 and 105 KiB. The measurement runs from starting the clients until both finish and includes Nix queries, compression, cache checks, and uploads. Fixture creation, server startup, verification, and cleanup happen outside the timed interval.

```sh
nix develop
cargo bench --locked --bench publishing
```

The benchmark uses a temporary isolated Nix store and a fresh server cache for each iteration. Criterion saves its measurements under `target/criterion` for comparison between runs. Keep the machine, filesystem, Nix and zstd versions, and other workload consistent when comparing results. To check the fixture with a single iteration, append `-- --test` to the benchmark command.
