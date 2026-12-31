use super::support::{Client, Fixture, Result, Server, UPLOAD_TOKEN, run};
use axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, Request, State},
    http::{Method, StatusCode, header},
    response::Response,
};
use std::collections::BTreeSet;
use std::fs::{self, File, FileTimes};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Output, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

#[test]
fn user_publishes_package_from_current_system() -> Result<()> {
    let fixture = Fixture::create()?;
    let package = fixture.build_opossum()?;
    let server = Server::start(&[], None)?;
    let client = Client::create(&server, &fixture);
    let expected_references = run(Command::new("nix-store").args([
        "--store",
        &fixture.publisher_store,
        "--query",
        "--references",
        &package,
    ]))?;
    let expected_closure = run(Command::new("nix-store").args([
        "--store",
        &fixture.publisher_store,
        "--query",
        "--requisites",
        &package,
    ]))?;

    let mut publish = client.publish(&package);
    publish.env("NIX_BIN_UPLOAD_TOKEN", "incorrect-token");
    let output = run(&mut publish)?;
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines.len(), expected_closure.lines().count());
    for path in expected_closure.lines() {
        let name = path
            .strip_prefix("/nix/store/")
            .ok_or("invalid store path")?;
        let line = lines
            .iter()
            .find_map(|line| line.strip_prefix(&format!("{name} ")))
            .ok_or("missing uploaded path")?;
        let hash = name.split_once('-').ok_or("invalid store path")?.0;
        let metadata =
            fs::read_to_string(server.get_storage_path().join(format!("{hash}.narinfo")))?;
        let compressed_size: u64 = metadata
            .lines()
            .find_map(|line| line.strip_prefix("FileSize: "))
            .ok_or("missing compressed size")?
            .parse()?;
        let (size, unit) = line.split_once(' ').ok_or("missing size unit")?;
        let multiplier = match unit {
            "B" => 1.0,
            "KiB" => 1024.0,
            "MiB" => 1024.0_f64.powi(2),
            "GiB" => 1024.0_f64.powi(3),
            _ => return Err("invalid size unit".into()),
        };
        let displayed: f64 = size.parse()?;
        assert!((displayed - compressed_size as f64 / multiplier).abs() <= 0.0051);
    }

    let references = run(Command::new("nix-store").args([
        "--store",
        &server.url,
        "--query",
        "--references",
        &package,
    ]))?;
    assert_eq!(
        references.lines().collect::<BTreeSet<_>>(),
        expected_references.lines().collect::<BTreeSet<_>>()
    );

    run(Command::new("nix").args([
        "copy",
        "--from",
        &server.url,
        "--to",
        &fixture.consumer_store,
        "--option",
        "trusted-public-keys",
        &fixture.public_key,
        "--option",
        "substituters",
        "",
        &package,
    ]))?;
    let closure = run(Command::new("nix-store").args([
        "--store",
        &fixture.consumer_store,
        "--query",
        "--requisites",
        &package,
    ]))?;
    assert_eq!(
        closure.lines().collect::<BTreeSet<_>>(),
        expected_closure.lines().collect::<BTreeSet<_>>()
    );
    Ok(())
}

#[test]
fn user_publishes_package_using_upload_token_from_environment() -> Result<()> {
    let fixture = Fixture::create()?;
    let files = tempfile::tempdir()?;
    let file = files.path().join("package");
    fs::write(&file, "cached package")?;
    let package = fixture.add_file(&file)?;
    let server = Server::start(&[], None)?;
    run(Command::new(env!("CARGO_BIN_EXE_nix-bin"))
        .args(["--server", &server.url, &package])
        .env("NIX_REMOTE", &fixture.publisher_store)
        .env("NIX_BIN_UPLOAD_TOKEN", UPLOAD_TOKEN)
        .env("NIX_BIN_SKIP_SIGNED_BY", ""))?;

    run(Command::new("nix").args(["path-info", "--store", &server.url, &package]))?;
    Ok(())
}

#[test]
fn user_publishes_package_with_upstream_cached_dependency() -> Result<()> {
    let fixture = Fixture::create()?;
    let package = fixture.build_opossum()?;
    let shell = run(Command::new("nix-store").args([
        "--store",
        &fixture.publisher_store,
        "--query",
        "--references",
        &package,
    ]))?;
    let keys = tempfile::tempdir()?;
    let secret_path = keys.path().join("upstream-key");
    let secret =
        run(Command::new("nix").args(["key", "generate-secret", "--key-name", "upstream"]))?;
    fs::write(&secret_path, format!("{secret}\n"))?;
    let public = run(Command::new("nix")
        .args(["key", "convert-secret-to-public"])
        .stdin(Stdio::from(File::open(&secret_path)?)))?;
    run(Command::new("nix")
        .args([
            "store",
            "sign",
            "--store",
            &fixture.publisher_store,
            "--key-file",
        ])
        .arg(&secret_path)
        .arg(&shell))?;
    let server = Server::start(&[], None)?;
    let mut command = Client::create(&server, &fixture).publish(&package);
    command.env(
        "NIX_BIN_SKIP_SIGNED_BY",
        format!(
            "{},{}",
            public, "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY="
        ),
    );
    run(&mut command)?;
    let package_hash = package
        .strip_prefix("/nix/store/")
        .ok_or("invalid package path")?
        .split_once('-')
        .ok_or("invalid package path")?
        .0;
    let metadata = fs::read_to_string(
        server
            .get_storage_path()
            .join(format!("{package_hash}.narinfo")),
    )?;
    let shell_name = shell
        .strip_prefix("/nix/store/")
        .ok_or("invalid shell path")?;
    assert!(
        metadata.lines().any(
            |line| line
                .strip_prefix("References: ")
                .is_some_and(|references| references
                    .split_whitespace()
                    .any(|reference| reference == shell_name))
        )
    );
    let shell_hash = shell
        .strip_prefix("/nix/store/")
        .ok_or("invalid shell path")?
        .split_once('-')
        .ok_or("invalid shell path")?
        .0;
    assert!(
        !server
            .get_storage_path()
            .join(format!("{shell_hash}.narinfo"))
            .exists()
    );
    Ok(())
}

#[test]
fn user_republishes_package_already_in_cache() -> Result<()> {
    let fixture = Fixture::create()?;
    let files = tempfile::tempdir()?;
    let file = files.path().join("package");
    fs::write(&file, "cached package")?;
    let package = fixture.add_file(&file)?;
    let mut server = Server::start(&[], None)?;
    run(&mut Client::create(&server, &fixture).publish(&package))?;

    let upstream = server.url.clone();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    server.url = format!("http://{}", listener.local_addr()?);
    let mut command = Client::create(&server, &fixture).publish(&package);
    let (output, requests) = observe_cache_requests(listener, &upstream, &mut command)?;
    let hash = package
        .strip_prefix("/nix/store/")
        .ok_or("invalid store path")?
        .split_once('-')
        .ok_or("invalid store path")?
        .0;
    assert!(requests.contains(&format!("GET /{hash}.narinfo")));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    run(Command::new("nix").args([
        "copy",
        "--from",
        &upstream,
        "--to",
        &fixture.consumer_store,
        "--option",
        "trusted-public-keys",
        &fixture.public_key,
        "--option",
        "substituters",
        "",
        &package,
    ]))?;
    assert_eq!(
        fs::read(fixture.consumer.join(package.trim_start_matches('/')))?,
        b"cached package"
    );
    Ok(())
}

#[test]
fn user_submits_duplicate_upload() -> Result<()> {
    let fixture = Fixture::create()?;
    let files = tempfile::tempdir()?;
    let file = files.path().join("package");
    fs::write(&file, "cached package")?;
    let package = fixture.add_file(&file)?;
    let server = Server::start(&[], None)?;
    let (metadata, compressed) = prepare_upload(&fixture, &package)?;

    assert!((200..300).contains(&submit_upload(&server, &metadata, &compressed)?.0));
    let name = std::path::Path::new(&package)
        .file_name()
        .ok_or("missing store name")?
        .to_str()
        .ok_or("invalid store name")?;
    let hash = name.split_once('-').ok_or("invalid store name")?.0;
    let narinfo = server.get_storage_path().join(format!("{hash}.narinfo"));
    let old_time = UNIX_EPOCH + Duration::from_secs(1_000_000);
    File::options()
        .write(true)
        .open(&narinfo)?
        .set_times(FileTimes::new().set_modified(old_time))?;
    let original_time = fs::metadata(&narinfo)?.modified()?;
    let original_metadata = fs::read(&narinfo)?;
    let archive_name = fs::read_to_string(&narinfo)?
        .lines()
        .find_map(|line| line.strip_prefix("URL: "))
        .ok_or("missing archive URL")?
        .to_owned();
    let original_archive = fs::read(server.get_storage_path().join(&archive_name))?;

    assert!((200..300).contains(&submit_upload(&server, &metadata, &compressed)?.0));
    assert_eq!(fs::metadata(&narinfo)?.modified()?, original_time);
    assert_eq!(fs::read(&narinfo)?, original_metadata);
    assert_eq!(
        fs::read(server.get_storage_path().join(archive_name))?,
        original_archive
    );
    Ok(())
}

#[test]
fn user_submits_upstream_signed_upload() -> Result<()> {
    let fixture = Fixture::create()?;
    let files = tempfile::tempdir()?;
    let file = files.path().join("package");
    fs::write(&file, "upstream package")?;
    let package = fixture.add_file(&file)?;
    let server = Server::start(&["--skip-signed-by", &fixture.public_key], None)?;
    let (metadata, compressed) = prepare_upload(&fixture, &package)?;
    let (status, body) = submit_upload(&server, &metadata, &compressed)?;
    assert_eq!(status, 400);
    assert!(body.contains("upload is signed by a configured upstream key"));
    assert_eq!(fs::read_dir(server.get_storage_path())?.count(), 1);
    Ok(())
}

#[test]
fn user_submits_upload_with_invalid_upstream_signature() -> Result<()> {
    let fixture = Fixture::create()?;
    let files = tempfile::tempdir()?;
    let file = files.path().join("package");
    fs::write(&file, "invalid signature")?;
    let package = fixture.add_file(&file)?;
    let server = Server::start(&["--skip-signed-by", &fixture.public_key], None)?;
    let (metadata, compressed) = prepare_upload(&fixture, &package)?;
    let mut metadata: serde_json::Value = serde_json::from_str(&metadata)?;
    let signature = metadata["info"]["signatures"][0]
        .as_str()
        .ok_or("missing signature")?;
    let (name, encoded) = signature.split_once(':').ok_or("invalid signature")?;
    let replacement = if encoded.starts_with('A') { "B" } else { "A" };
    metadata["info"]["signatures"] =
        serde_json::json!([format!("{name}:{replacement}{}", &encoded[1..])]);
    let (status, body) = submit_upload(&server, &metadata.to_string(), &compressed)?;
    assert_eq!(status, 400);
    assert!(body.contains("invalid configured upstream signature"));
    assert_eq!(fs::read_dir(server.get_storage_path())?.count(), 1);
    Ok(())
}

#[test]
fn user_watches_upload_in_interactive_terminal() -> Result<()> {
    let fixture = Fixture::create()?;
    let files = tempfile::tempdir()?;
    let file = files.path().join("package");
    fs::write(&file, "interactive package")?;
    let package = fixture.add_file(&file)?;
    let server = Server::start(&[], None)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let proxy_url = format!("http://{}", listener.local_addr()?);
    let upstream = server
        .url
        .strip_prefix("http://")
        .ok_or("invalid URL")?
        .to_owned();
    let proxy = thread::spawn(move || -> io::Result<()> {
        for _ in 0..2 {
            let (mut connection, _) = listener.accept()?;
            let mut reader = BufReader::new(connection.try_clone()?);
            let mut request = String::new();
            reader.read_line(&mut request)?;
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line)?;
                if line == "\r\n" {
                    break;
                }
                if !line.to_ascii_lowercase().starts_with("connection:") {
                    headers.push_str(&line);
                }
            }
            if request.starts_with("POST ") {
                thread::sleep(Duration::from_millis(400));
            }
            let mut target = TcpStream::connect(&upstream)?;
            write!(target, "{request}{headers}Connection: close\r\n\r\n")?;
            if request.starts_with("POST ") {
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line)?;
                    target.write_all(line.as_bytes())?;
                    let size = u64::from_str_radix(line.trim(), 16).map_err(io::Error::other)?;
                    io::copy(&mut (&mut reader).take(size + 2), &mut target)?;
                    if size == 0 {
                        break;
                    }
                }
            }
            io::copy(&mut target, &mut connection)?;
        }
        Ok(())
    });
    let command = format!(
        "'{}' --server '{}' --token '{}' '{}'",
        env!("CARGO_BIN_EXE_nix-bin"),
        proxy_url,
        UPLOAD_TOKEN,
        package
    );
    let output = Command::new("script")
        .args(["--quiet", "--return", "--command", &command, "/dev/null"])
        .env("NIX_REMOTE", &fixture.publisher_store)
        .env("NIX_BIN_SKIP_SIGNED_BY", "")
        .output()?;
    proxy.join().map_err(|_| "proxy panicked")??;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let output = String::from_utf8(output.stdout)?;
    let name = package
        .strip_prefix("/nix/store/")
        .ok_or("invalid store path")?;
    assert!(output.matches(&format!("\r\u{1b}[2K{name} ")).count() >= 3);
    assert!(output.contains("/s"));
    let hash = name.split_once('-').ok_or("invalid store path")?.0;
    let metadata = fs::read_to_string(server.get_storage_path().join(format!("{hash}.narinfo")))?;
    let compressed_size = metadata
        .lines()
        .find_map(|line| line.strip_prefix("FileSize: "))
        .ok_or("missing compressed size")?;
    assert!(output.contains(&format!("\r\u{1b}[2K{name} {compressed_size} B")));
    Ok(())
}

#[tokio::test]
async fn user_configures_cache_check_pool() -> Result<()> {
    let fixture = Fixture::create()?;
    let files = tempfile::tempdir()?;
    let mut paths = Vec::new();
    for index in 0..11 {
        let file = files.path().join(format!("package-{index}"));
        fs::write(&file, format!("package {index}"))?;
        paths.push(fixture.add_file(&file)?);
    }
    let references = paths
        .iter()
        .map(|path| format!("(builtins.storePath \"{path}\")"))
        .collect::<Vec<_>>()
        .join(" ");
    let root = run(Command::new("nix").args([
        "eval",
        "--store",
        &fixture.publisher_store,
        "--impure",
        "--raw",
        "--expr",
        &format!(
            "builtins.toFile \"pool-test-root\" (builtins.concatStringsSep \"\\n\" [{references}])"
        ),
    ]))?;
    paths.push(root.clone());
    let mut server = Server::start(&[], None)?;
    for path in paths.iter().take(6) {
        run(&mut Client::create(&server, &fixture).publish(path))?;
    }
    let upstream = server.url.clone();
    let observer = CacheCheckObserver {
        upstream: upstream.clone(),
        client: reqwest::Client::new(),
        started: Arc::new(AtomicUsize::new(0)),
        active: Arc::new(AtomicUsize::new(0)),
        peak: Arc::new(AtomicUsize::new(0)),
        barrier: Arc::new(tokio::sync::Barrier::new(3)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    server.url = format!("http://{}", listener.local_addr()?);
    let app = Router::new()
        .fallback(observe_pool_request)
        .layer(DefaultBodyLimit::disable())
        .with_state(observer.clone());
    let proxy = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut command = Client::create(&server, &fixture).publish(&root);
    command.args(["--pool", "3"]);
    let output = tokio::process::Command::from(command).output().await?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(observer.peak.load(Ordering::SeqCst), 3);
    proxy.abort();
    run(Command::new("nix").args([
        "copy",
        "--from",
        &upstream,
        "--to",
        &fixture.consumer_store,
        "--option",
        "trusted-public-keys",
        &server.public_key,
        "--option",
        "substituters",
        "",
        &root,
    ]))?;
    let closure = run(Command::new("nix-store").args([
        "--store",
        &fixture.consumer_store,
        "--query",
        "--requisites",
        &root,
    ]))?;
    assert_eq!(
        closure.lines().collect::<BTreeSet<_>>(),
        paths.iter().map(String::as_str).collect()
    );
    Ok(())
}

#[derive(Clone)]
struct CacheCheckObserver {
    upstream: String,
    client: reqwest::Client,
    started: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    barrier: Arc<tokio::sync::Barrier>,
}

async fn observe_pool_request(
    State(observer): State<CacheCheckObserver>,
    request: Request,
) -> std::result::Result<Response, StatusCode> {
    let (mut parts, body) = request.into_parts();
    let is_check = parts.method == Method::GET;
    if is_check {
        let active = observer.active.fetch_add(1, Ordering::SeqCst) + 1;
        observer.peak.fetch_max(active, Ordering::SeqCst);
        if observer.started.fetch_add(1, Ordering::SeqCst) < 3 {
            tokio::time::timeout(Duration::from_secs(3), observer.barrier.wait())
                .await
                .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    parts.headers.remove(header::HOST);
    parts.headers.remove(header::CONNECTION);
    parts.headers.remove(header::TRANSFER_ENCODING);
    let response = observer
        .client
        .request(parts.method, format!("{}{}", observer.upstream, parts.uri))
        .headers(parts.headers)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    if is_check {
        observer.active.fetch_sub(1, Ordering::SeqCst);
    }
    let mut builder = Response::builder().status(response.status());
    let headers = builder.headers_mut().ok_or(StatusCode::BAD_GATEWAY)?;
    *headers = response.headers().clone();
    headers.remove(header::CONNECTION);
    headers.remove(header::TRANSFER_ENCODING);
    builder
        .body(Body::from_stream(response.bytes_stream()))
        .map_err(|_| StatusCode::BAD_GATEWAY)
}

fn prepare_upload(fixture: &Fixture, package: &str) -> Result<(String, Vec<u8>)> {
    let metadata = run(Command::new("nix").args([
        "path-info",
        "--store",
        &fixture.publisher_store,
        "--json",
        "--json-format",
        "1",
        "--sigs",
        package,
    ]))?;
    let paths: serde_json::Value = serde_json::from_str(&metadata)?;
    let info = paths.get(package).ok_or("missing path metadata")?;
    let mut dump = Command::new("nix")
        .args([
            "store",
            "dump-path",
            "--store",
            &fixture.publisher_store,
            package,
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let compressed = Command::new("zstd")
        .args(["--quiet", "--stdout"])
        .stdin(Stdio::from(dump.stdout.take().ok_or("missing NAR stream")?))
        .output()?;
    assert!(dump.wait()?.success());
    assert!(compressed.status.success());
    let metadata = serde_json::json!({"storePath": package, "info": info, "compressedSize": compressed.stdout.len()}).to_string();
    Ok((metadata, compressed.stdout))
}

fn submit_upload(server: &Server, metadata: &str, archive: &[u8]) -> Result<(u16, String)> {
    let boundary = "nix-bin-feature-test";
    let mut body = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"metadata\"\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"nar\"\r\n\r\n").into_bytes();
    body.extend_from_slice(archive);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let address = server
        .url
        .strip_prefix("http://")
        .ok_or("invalid cache URL")?;
    let mut connection = TcpStream::connect(address)?;
    write!(
        connection,
        "POST /upload HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {UPLOAD_TOKEN}\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    connection.write_all(&body)?;
    let mut reader = BufReader::new(connection);
    let mut status = String::new();
    reader.read_line(&mut status)?;
    let status = status
        .split_whitespace()
        .nth(1)
        .ok_or("missing HTTP status")?
        .parse()?;
    let mut response = String::new();
    reader.read_to_string(&mut response)?;
    Ok((status, response))
}

fn observe_cache_requests(
    listener: TcpListener,
    upstream: &str,
    command: &mut Command,
) -> Result<(Output, Vec<String>)> {
    listener.set_nonblocking(true)?;
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut requests = Vec::new();
    while child.try_wait()?.is_none() {
        match listener.accept() {
            Ok((mut connection, _)) => {
                connection.set_read_timeout(Some(Duration::from_secs(5)))?;
                let mut reader = BufReader::new(connection.try_clone()?);
                let mut request = String::new();
                reader.read_line(&mut request)?;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                        break;
                    }
                }
                let mut parts = request.split_whitespace();
                let method = parts.next().ok_or("missing HTTP method")?;
                let path = parts.next().ok_or("missing HTTP path")?;
                requests.push(format!("{method} {path}"));
                if method == "POST" && path == "/upload" {
                    connection.write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )?;
                } else {
                    let address = upstream
                        .strip_prefix("http://")
                        .ok_or("invalid cache URL")?;
                    let mut target = TcpStream::connect(address)?;
                    write!(
                        target,
                        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
                    )?;
                    io::copy(&mut target, &mut connection)?;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error.into()),
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::other("client did not finish").into());
        }
    }
    Ok((child.wait_with_output()?, requests))
}
