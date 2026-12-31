# Cache benchmarks

The benchmark measures two clients concurrently publishing to one local server. The server and its child processes are pinned to one available logical CPU; the clients retain their inherited CPU affinity. Each client publishes a distinct closure of 100 store paths, for 200 paths total. Before measurement, 50 paths from each closure are populated in the cache. Each client therefore checks 50 cached paths and uploads 50 paths. Each compressed NAR is checked to be between 95 and 105 KiB. The measurement runs from starting the clients until both finish and includes Nix queries, compression, cache checks, and uploads. Fixture creation, server startup, cache population, verification, and cleanup happen outside the timed interval.

The download benchmark measures two concurrent `nix copy` processes. Each downloads one complete 100-path closure from the populated cache to a fresh local store. The measurement includes Nix queries and transfers; cache population, destination setup, closure verification, and cleanup happen outside the timed interval.

```sh
nix develop
cargo bench --locked --bench publishing
```

The benchmark uses a temporary isolated Nix store and a freshly populated server cache for each iteration. A benchmark-only proxy adds 25 ms per request. Keep the machine, filesystem, Nix and zstd versions, and other workload consistent when comparing results. To check the fixture with a single iteration, append `-- --test` to the benchmark command.
