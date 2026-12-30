use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use criterion::{Criterion, criterion_group, criterion_main};
use std::collections::BTreeSet;
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const PATH_COUNT: usize = 42;
const TOKEN: &str = "benchmark-upload-token";

struct Fixture {
    directory: TempDir,
    store: String,
    roots: Vec<String>,
    paths: BTreeSet<String>,
    signing_key: String,
}

impl Fixture {
    fn create() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let store = format!("local?root={}", directory.path().join("store").display());
        let signing_key = run(Command::new("nix").args([
            "key",
            "generate-secret",
            "--key-name",
            "benchmark-cache",
        ]))?;
        let mut paths = BTreeSet::new();
        let mut roots = Vec::new();
        for client in 0..2 {
            let (root, closure) = create_closure(directory.path(), &store, client)?;
            ensure!(paths.is_disjoint(&closure), "fixture closures overlap");
            paths.extend(closure);
            roots.push(root);
        }
        Ok(Self {
            directory,
            store,
            roots,
            paths,
            signing_key,
        })
    }

    fn verify(&self, server: &Server, outputs: &[Output]) -> Result<()> {
        for output in outputs {
            ensure!(
                output.status.success(),
                "client failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        for path in &self.paths {
            let hash = path
                .strip_prefix("/nix/store/")
                .and_then(|name| name.split_once('-'))
                .context("invalid store path")?
                .0;
            let metadata = fs::read_to_string(
                server
                    .directory
                    .path()
                    .join("cache")
                    .join(format!("{hash}.narinfo")),
            )?;
            let size: u64 = metadata
                .lines()
                .find_map(|line| line.strip_prefix("FileSize: "))
                .context("missing compressed size")?
                .parse()?;
            ensure!(
                (95 * 1024..=105 * 1024).contains(&size),
                "compressed NAR for {path} is {size} bytes, expected 95–105 KiB"
            );
            let archive = metadata
                .lines()
                .find_map(|line| line.strip_prefix("URL: "))
                .context("missing archive URL")?;
            ensure!(
                server
                    .directory
                    .path()
                    .join("cache")
                    .join(archive)
                    .is_file(),
                "missing archive for {path}"
            );
        }
        Ok(())
    }
}

fn create_closure(
    directory: &Path,
    store: &str,
    client: usize,
) -> Result<(String, BTreeSet<String>)> {
    let mut paths = BTreeSet::new();
    for index in 0..PATH_COUNT {
        let file = directory.join(format!("payload-{client}-{index}"));
        fs::write(&file, create_payload(client * PATH_COUNT + index))?;
        if index < PATH_COUNT - 1 {
            let path = run(Command::new("nix")
                .args(["store", "add", "--store", store, "--mode", "flat"])
                .arg(file))?;
            ensure!(paths.insert(path), "duplicate fixture path");
        }
    }
    let references = paths
        .iter()
        .map(|path| format!("(builtins.storePath \"{path}\")"))
        .collect::<Vec<_>>()
        .join(" ");
    let root_file = directory.join(format!("payload-{client}-{}", PATH_COUNT - 1));
    let root_file = serde_json::to_string(root_file.to_str().context("invalid fixture path")?)?;
    let expression = format!(
        "builtins.toFile \"benchmark-root\" ((builtins.readFile {root_file}) + (builtins.concatStringsSep \"\\n\" [{references}]))"
    );
    let root = run(Command::new("nix").args([
        "eval",
        "--store",
        store,
        "--impure",
        "--raw",
        "--expr",
        &expression,
    ]))?;
    ensure!(paths.insert(root.clone()), "duplicate root path");
    let closure =
        run(Command::new("nix-store").args(["--store", store, "--query", "--requisites", &root]))?;
    ensure!(
        closure.lines().map(str::to_owned).collect::<BTreeSet<_>>() == paths,
        "fixture closure does not contain exactly {PATH_COUNT} expected paths"
    );
    Ok((root, paths))
}

fn create_payload(index: usize) -> String {
    let mut state = (index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let bytes: Vec<u8> = (0..100 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    STANDARD.encode(bytes)
}

struct Server {
    process: Child,
    directory: TempDir,
    url: String,
}

impl Server {
    fn start(fixture: &Fixture) -> Result<Self> {
        let directory = tempfile::tempdir_in(fixture.directory.path())?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        drop(listener);
        let status = fs::read_to_string("/proc/self/status")?;
        let cpu: u32 = status
            .lines()
            .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
            .context("missing allowed CPU list")?
            .trim()
            .split([',', '-'])
            .next()
            .context("empty allowed CPU list")?
            .parse()?;
        let process = Command::new("taskset")
            .args([
                "--cpu-list",
                &cpu.to_string(),
                env!("CARGO_BIN_EXE_nix-bin-server"),
            ])
            .args([
                "--listen",
                &address.to_string(),
                "--upload-token",
                TOKEN,
                "--storage-limit",
                "100MiB",
            ])
            .env("NIX_BIN_STORAGE", directory.path().join("cache"))
            .env("NIX_BIN_SIGNING_KEY", &fixture.signing_key)
            .env("NIX_BIN_SKIP_SIGNED_BY", "")
            .stdout(Stdio::null())
            .spawn()?;
        let mut server = Self {
            process,
            directory,
            url: format!("http://{address}"),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = server.process.try_wait()? {
                bail!("server exited before becoming ready: {status}");
            }
            if TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok() {
                return Ok(server);
            }
            ensure!(Instant::now() < deadline, "server did not become ready");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn run(command: &mut Command) -> Result<String> {
    let output = command
        .output()
        .with_context(|| format!("failed to run {command:?}"))?;
    ensure!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn benchmark_publishing(criterion: &mut Criterion) {
    let fixture = Fixture::create().expect("failed to create publishing fixture");
    criterion.bench_function(
        "publish_2_parallel_closures_42_paths_100_kib_single_cpu_server",
        |bencher| {
            bencher.iter_custom(|iterations| {
                let mut elapsed = Duration::ZERO;
                for _ in 0..iterations {
                    let server = Server::start(&fixture).expect("failed to start benchmark server");
                    let started = Instant::now();
                    let clients: Vec<_> = fixture
                        .roots
                        .iter()
                        .map(|root| {
                            Command::new(env!("CARGO_BIN_EXE_nix-bin"))
                                .args(["--server", &server.url, "--token", TOKEN, root])
                                .env("NIX_REMOTE", &fixture.store)
                                .env("NIX_BIN_SKIP_SIGNED_BY", "")
                                .stdout(Stdio::null())
                                .stderr(Stdio::piped())
                                .spawn()
                                .expect("failed to start client")
                        })
                        .collect();
                    let outputs: Vec<_> = clients
                        .into_iter()
                        .map(|client| {
                            client
                                .wait_with_output()
                                .expect("failed to wait for client")
                        })
                        .collect();
                    elapsed += started.elapsed();
                    fixture
                        .verify(&server, &outputs)
                        .expect("invalid benchmark upload");
                }
                elapsed
            });
        },
    );
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(10).measurement_time(Duration::from_secs(10));
    targets = benchmark_publishing
}
criterion_main!(benches);
