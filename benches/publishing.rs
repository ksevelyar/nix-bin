use anyhow::{Context, Result, bail, ensure};
use axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, Request, State},
    http::{StatusCode, header},
    response::Response,
};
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

const PATH_COUNT: usize = 100;
const CACHED_PATH_COUNT: usize = PATH_COUNT / 2;
const REQUEST_DELAY: Duration = Duration::from_millis(25);
const TOKEN: &str = "benchmark-upload-token";

struct Fixture {
    directory: TempDir,
    store: String,
    roots: Vec<String>,
    cached_roots: Vec<String>,
    paths: BTreeSet<String>,
    signing_key: String,
    public_key: String,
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
        let signing_key_path = directory.path().join("signing-key");
        fs::write(&signing_key_path, &signing_key)?;
        let public_key = run(Command::new("nix")
            .args(["key", "convert-secret-to-public"])
            .stdin(Stdio::from(fs::File::open(&signing_key_path)?)))?;
        let mut paths = BTreeSet::new();
        let mut roots = Vec::new();
        let mut cached_roots = Vec::new();
        for client in 0..2 {
            let (root, cached_root, closure) = create_closure(directory.path(), &store, client)?;
            ensure!(paths.is_disjoint(&closure), "fixture closures overlap");
            paths.extend(closure);
            roots.push(root);
            cached_roots.push(cached_root);
        }
        Ok(Self {
            directory,
            store,
            roots,
            cached_roots,
            paths,
            signing_key,
            public_key,
        })
    }

    fn verify(&self, server: &Server, outputs: &[Output], uploaded_paths: usize) -> Result<()> {
        for output in outputs {
            ensure!(
                output.status.success(),
                "client failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            ensure!(
                String::from_utf8_lossy(&output.stdout).lines().count() == uploaded_paths,
                "client must upload {uploaded_paths} paths"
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
) -> Result<(String, String, BTreeSet<String>)> {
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
    let cached_references = paths
        .iter()
        .take(CACHED_PATH_COUNT)
        .map(|path| format!("(builtins.storePath \"{path}\")"))
        .collect::<Vec<_>>()
        .join(" ");
    let cached_expression = format!(
        "builtins.toFile \"benchmark-cached-root-{client}\" (builtins.concatStringsSep \"\\n\" [{cached_references}])"
    );
    let cached_root = run(Command::new("nix").args([
        "eval",
        "--store",
        store,
        "--impure",
        "--raw",
        "--expr",
        &cached_expression,
    ]))?;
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
    let cached_closure = run(Command::new("nix-store").args([
        "--store",
        store,
        "--query",
        "--requisites",
        &cached_root,
    ]))?;
    ensure!(
        cached_closure
            .lines()
            .filter(|path| paths.contains(*path))
            .count()
            == CACHED_PATH_COUNT,
        "fixture must cache exactly {CACHED_PATH_COUNT} paths"
    );
    Ok((root, cached_root, paths))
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

struct LatencyProxy {
    url: String,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl LatencyProxy {
    fn start(server: &Server) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}", listener.local_addr()?);
        let state = (server.url.clone(), reqwest::Client::new());
        let (shutdown, stopped) = tokio::sync::oneshot::channel();
        let thread = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to create proxy runtime");
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener)
                    .expect("failed to start proxy listener");
                let app = Router::new()
                    .fallback(forward_request)
                    .layer(DefaultBodyLimit::disable())
                    .with_state(state);
                axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = stopped.await;
                    })
                    .await
                    .expect("proxy failed");
            });
        });
        Ok(Self {
            url,
            shutdown: Some(shutdown),
            thread: Some(thread),
        })
    }
}

impl Drop for LatencyProxy {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread.join().expect("proxy thread failed");
        }
    }
}

async fn forward_request(
    State((server, client)): State<(String, reqwest::Client)>,
    request: Request,
) -> std::result::Result<Response, StatusCode> {
    let (mut parts, body) = request.into_parts();
    parts.headers.remove(header::HOST);
    parts.headers.remove(header::CONNECTION);
    parts.headers.remove(header::TRANSFER_ENCODING);
    tokio::time::sleep(REQUEST_DELAY).await;
    let response = client
        .request(parts.method, format!("{server}{}", parts.uri))
        .headers(parts.headers)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let mut builder = Response::builder().status(response.status());
    let headers = builder.headers_mut().ok_or(StatusCode::BAD_GATEWAY)?;
    *headers = response.headers().clone();
    headers.remove(header::CONNECTION);
    headers.remove(header::TRANSFER_ENCODING);
    builder
        .body(Body::from_stream(response.bytes_stream()))
        .map_err(|_| StatusCode::BAD_GATEWAY)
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

fn publish_closures(fixture: &Fixture, server: &str, roots: &[String]) -> Vec<Output> {
    let clients: Vec<_> = roots
        .iter()
        .map(|root| {
            Command::new(env!("CARGO_BIN_EXE_nix-bin"))
                .args(["--server", server, "--token", TOKEN, root])
                .env("NIX_REMOTE", &fixture.store)
                .env("NIX_BIN_SKIP_SIGNED_BY", "")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("failed to start client")
        })
        .collect();
    clients
        .into_iter()
        .map(|client| {
            client
                .wait_with_output()
                .expect("failed to wait for client")
        })
        .collect()
}

fn benchmark_publishing(criterion: &mut Criterion) {
    let fixture = Fixture::create().expect("failed to create publishing fixture");
    criterion.bench_function(
        "publish_2_parallel_closures_100_paths_half_cached_100_kib_single_cpu_server_25ms",
        |bencher| {
            bencher.iter_custom(|iterations| {
                let mut elapsed = Duration::ZERO;
                for _ in 0..iterations {
                    let server = Server::start(&fixture).expect("failed to start benchmark server");
                    let cached_outputs =
                        publish_closures(&fixture, &server.url, &fixture.cached_roots);
                    for output in cached_outputs {
                        assert!(
                            output.status.success(),
                            "failed to populate cache: {}",
                            String::from_utf8_lossy(&output.stderr)
                        );
                    }
                    let proxy =
                        LatencyProxy::start(&server).expect("failed to start latency proxy");
                    let started = Instant::now();
                    let outputs = publish_closures(&fixture, &proxy.url, &fixture.roots);
                    elapsed += started.elapsed();
                    fixture
                        .verify(&server, &outputs, PATH_COUNT - CACHED_PATH_COUNT)
                        .expect("invalid benchmark upload");
                }
                elapsed
            });
        },
    );
}

fn benchmark_downloading(criterion: &mut Criterion) {
    let fixture = Fixture::create().expect("failed to create downloading fixture");
    let server = Server::start(&fixture).expect("failed to start benchmark server");
    let outputs = publish_closures(&fixture, &server.url, &fixture.roots);
    fixture
        .verify(&server, &outputs, PATH_COUNT)
        .expect("invalid benchmark upload");
    let proxy = LatencyProxy::start(&server).expect("failed to start latency proxy");
    criterion.bench_function(
        "download_2_parallel_closures_100_paths_100_kib_single_cpu_server_25ms",
        |bencher| {
            bencher.iter_custom(|iterations| {
                let mut elapsed = Duration::ZERO;
                for _ in 0..iterations {
                    let destinations = tempfile::tempdir_in(fixture.directory.path())
                        .expect("failed to create destination stores");
                    let stores: Vec<_> = (0..fixture.roots.len())
                        .map(|index| {
                            format!(
                                "local?root={}",
                                destinations.path().join(index.to_string()).display()
                            )
                        })
                        .collect();
                    let started = Instant::now();
                    let clients: Vec<_> = fixture
                        .roots
                        .iter()
                        .zip(&stores)
                        .enumerate()
                        .map(|(index, (root, store))| {
                            Command::new("nix")
                                .args([
                                    "copy",
                                    "--quiet",
                                    "--from",
                                    &proxy.url,
                                    "--to",
                                    store,
                                    "--option",
                                    "trusted-public-keys",
                                    &fixture.public_key,
                                    root,
                                ])
                                .env(
                                    "XDG_CACHE_HOME",
                                    destinations.path().join(format!("cache-{index}")),
                                )
                                .stdout(Stdio::piped())
                                .stderr(Stdio::piped())
                                .spawn()
                                .expect("failed to start download client")
                        })
                        .collect();
                    let outputs: Vec<_> = clients
                        .into_iter()
                        .map(|client| {
                            client
                                .wait_with_output()
                                .expect("failed to wait for download client")
                        })
                        .collect();
                    elapsed += started.elapsed();
                    for output in outputs {
                        assert!(
                            output.status.success(),
                            "download failed: {}",
                            String::from_utf8_lossy(&output.stderr)
                        );
                    }
                    let mut downloaded = BTreeSet::new();
                    for (root, store) in fixture.roots.iter().zip(&stores) {
                        let closure = run(Command::new("nix-store").args([
                            "--store",
                            store,
                            "--query",
                            "--requisites",
                            root,
                        ]))
                        .expect("failed to query downloaded closure");
                        downloaded.extend(closure.lines().map(str::to_owned));
                    }
                    assert_eq!(
                        downloaded, fixture.paths,
                        "downloaded closures differ from fixture"
                    );
                }
                elapsed
            });
        },
    );
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(10).measurement_time(Duration::from_secs(10));
    targets = benchmark_publishing, benchmark_downloading
}
criterion_main!(benches);
