use super::support::{Client, Fixture, Result, Server, UPLOAD_TOKEN, run};
use serde_json::{Value, json};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[test]
fn user_publishes_package_when_cache_is_full() -> Result<()> {
    let server = Server::start(&["--storage-limit", "3MiB"], None)?;
    let fixture = Fixture::create()?;
    let client = Client::create(&server, &fixture);
    let files = tempfile::tempdir()?;
    let (a, a_size) = create_path(&fixture, &files, "a", 1_150_000, 1)?;
    let (b, b_size) = create_path(&fixture, &files, "b", 1_150_000, 2)?;
    let (c, c_size) = create_path(&fixture, &files, "c", 1_150_000, 3)?;
    for size in [a_size, b_size, c_size] {
        assert!((1_100_000..=1_200_000).contains(&size));
    }

    run(&mut client.publish(&a))?;
    run(&mut client.publish(&b))?;
    assert_eq!(get_narinfo_status(&server, &a)?, 200);
    assert_eq!(get_narinfo_status(&server, &b)?, 200);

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
        &a,
    ]))?;
    run(&mut client.publish(&c))?;

    assert_eq!(get_narinfo_status(&server, &a)?, 404);
    assert_eq!(get_narinfo_status(&server, &b)?, 200);
    assert_eq!(get_narinfo_status(&server, &c)?, 200);
    let consumer = tempfile::tempdir()?;
    let consumer_store = format!("local?root={}", consumer.path().display());
    run(Command::new("nix").args([
        "copy",
        "--from",
        &server.url,
        "--to",
        &consumer_store,
        "--option",
        "trusted-public-keys",
        &fixture.public_key,
        "--option",
        "substituters",
        "",
        &b,
        &c,
    ]))?;
    assert_eq!(
        fs::read(consumer.path().join(b.trim_start_matches('/')))?,
        fs::read(files.path().join("b"))?
    );
    assert_eq!(
        fs::read(consumer.path().join(c.trim_start_matches('/')))?,
        fs::read(files.path().join("c"))?
    );
    assert!(calculate_stored_bytes(&server.get_storage_path())? <= 3 * 1024 * 1024);
    Ok(())
}

#[test]
fn user_publishes_package_that_exceeds_storage_limit() -> Result<()> {
    let server = Server::start(&["--storage-limit", "2MiB"], None)?;
    let fixture = Fixture::create()?;
    let client = Client::create(&server, &fixture);
    let files = tempfile::tempdir()?;
    let (a, a_size) = create_path(&fixture, &files, "a", 1_150_000, 4)?;
    let (b, b_size) = create_path(&fixture, &files, "b", 2_250_000, 5)?;
    assert!(a_size < 2 * 1024 * 1024);
    assert!(b_size > 2 * 1024 * 1024);
    run(&mut client.publish(&a))?;
    assert_eq!(get_narinfo_status(&server, &a)?, 200);

    let upload = client.publish(&b).output()?;
    assert!(!upload.status.success());
    assert_eq!(upload.stdout.len(), 0);
    assert!(String::from_utf8_lossy(&upload.stderr).contains(&b));
    assert_eq!(get_narinfo_status(&server, &b)?, 404);
    assert!(calculate_stored_bytes(&server.get_storage_path())? <= 2 * 1024 * 1024);
    Ok(())
}

#[test]
fn user_configures_storage_limit_through_environment_variable() -> Result<()> {
    let server = Server::start(&[], Some("2MiB"))?;
    let fixture = Fixture::create()?;
    let client = Client::create(&server, &fixture);
    let files = tempfile::tempdir()?;
    let (package, size) = create_path(&fixture, &files, "oversized", 2_250_000, 6)?;
    assert!(size > 2 * 1024 * 1024);

    let upload = client.publish(&package).output()?;
    assert!(!upload.status.success());
    assert_eq!(get_narinfo_status(&server, &package)?, 404);
    Ok(())
}

#[test]
fn users_publish_packages_concurrently_when_cache_is_full() -> Result<()> {
    let server = Server::start(&["--storage-limit", "2560KiB"], None)?;
    let fixture = Fixture::create()?;
    let client = Client::create(&server, &fixture);
    let files = tempfile::tempdir()?;
    let (b1, _) = create_path(&fixture, &files, "b1", 1_000_000, 10)?;
    let (b2, _) = create_path(&fixture, &files, "b2", 1_400_000, 11)?;
    let (a1, _) = create_path(&fixture, &files, "a1", 1_500_000, 12)?;
    let (a2, _) = create_path(&fixture, &files, "a2", 1_500_000, 13)?;
    run(&mut client.publish(&b1))?;
    run(&mut client.publish(&b2))?;

    let mut first = StreamingUpload::start(&server, &fixture, &a1)?;
    first.send(1_200_000)?;
    wait_for_temporary_bytes(&server, 1_190_000)?;
    let mut second = StreamingUpload::start(&server, &fixture, &a2)?;
    second.send(1_200_000)?;
    wait_for_temporary_bytes(&server, 2_380_000)?;
    assert_eq!(get_narinfo_status(&server, &b1)?, 404);
    assert_eq!(get_narinfo_status(&server, &b2)?, 404);

    first.send(250_000)?;
    assert_eq!(first.status()?, 400);
    assert_eq!(second.finish()?, 201);
    assert_eq!(get_narinfo_status(&server, &a1)?, 404);
    assert_eq!(get_narinfo_status(&server, &a2)?, 200);
    run(Command::new("nix").args([
        "copy",
        "--from",
        &server.url,
        "--to",
        &fixture.consumer_store,
        "--option",
        "trusted-public-keys",
        &server.public_key,
        "--option",
        "substituters",
        "",
        &a2,
    ]))?;
    assert_eq!(
        fs::read(fixture.consumer.join(a2.trim_start_matches('/')))?,
        fs::read(files.path().join("a2"))?
    );
    assert!(calculate_stored_bytes(&server.get_storage_path())? <= 5 * 1024 * 1024 / 2);
    Ok(())
}

#[test]
fn user_retries_after_interrupted_upload() -> Result<()> {
    let server = Server::start(&["--storage-limit", "2MiB"], None)?;
    let fixture = Fixture::create()?;
    let client = Client::create(&server, &fixture);
    let files = tempfile::tempdir()?;
    let (package, _) = create_path(&fixture, &files, "package", 1_500_000, 14)?;
    let mut upload = StreamingUpload::start(&server, &fixture, &package)?;
    upload.send(1_000_000)?;
    wait_for_temporary_bytes(&server, 990_000)?;
    drop(upload);
    wait_for_temporary_bytes(&server, 0)?;
    assert_eq!(get_narinfo_status(&server, &package)?, 404);
    run(&mut client.publish(&package))?;
    run(Command::new("nix").args([
        "copy",
        "--from",
        &server.url,
        "--to",
        &fixture.consumer_store,
        "--option",
        "trusted-public-keys",
        &server.public_key,
        "--option",
        "substituters",
        "",
        &package,
    ]))?;
    assert_eq!(
        fs::read(fixture.consumer.join(package.trim_start_matches('/')))?,
        fs::read(files.path().join("package"))?
    );
    assert!(calculate_stored_bytes(&server.get_storage_path())? <= 2 * 1024 * 1024);
    Ok(())
}

#[test]
fn user_downloads_package_while_another_user_publishes() -> Result<()> {
    let server = Server::start(&["--storage-limit", "128MiB"], None)?;
    let fixture = Fixture::create()?;
    let client = Client::create(&server, &fixture);
    let files = tempfile::tempdir()?;
    let (a, _) = create_path(&fixture, &files, "a", 60 * 1024 * 1024, 20)?;
    let (b, _) = create_path(&fixture, &files, "b", 60 * 1024 * 1024, 21)?;
    let (c, _) = create_path(&fixture, &files, "c", 60 * 1024 * 1024, 22)?;
    run(&mut client.publish(&a))?;
    run(&mut client.publish(&b))?;

    let hash = a
        .strip_prefix("/nix/store/")
        .ok_or("invalid store path")?
        .split_once('-')
        .ok_or("invalid store path")?
        .0;
    let metadata = fs::read_to_string(server.get_storage_path().join(format!("{hash}.narinfo")))?;
    let archive = metadata
        .lines()
        .find_map(|line| line.strip_prefix("URL: "))
        .ok_or("missing archive URL")?;
    let address = server
        .url
        .strip_prefix("http://")
        .ok_or("invalid cache URL")?;
    let mut download = TcpStream::connect(address)?;
    download.set_read_timeout(Some(Duration::from_secs(30)))?;
    write!(
        download,
        "GET /{archive} HTTP/1.0\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        download.read_exact(&mut byte)?;
        header.push(byte[0]);
    }
    assert!(header.starts_with(b"HTTP/1.0 200"));
    let mut publishing = client
        .publish(&c)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    loop {
        assert!(calculate_stored_bytes(&server.get_storage_path())? <= 128 * 1024 * 1024);
        if publishing.try_wait()?.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let output = publishing.wait_with_output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(get_narinfo_status(&server, &a)?, 200);
    assert_eq!(get_narinfo_status(&server, &b)?, 404);
    assert_eq!(get_narinfo_status(&server, &c)?, 200);
    let mut expected = fs::File::open(server.get_storage_path().join(archive))?;
    let mut actual_buffer = vec![0_u8; 65536];
    let mut expected_buffer = vec![0_u8; 65536];
    loop {
        let count = download.read(&mut actual_buffer)?;
        if count == 0 {
            break;
        }
        expected.read_exact(&mut expected_buffer[..count])?;
        assert_eq!(&actual_buffer[..count], &expected_buffer[..count]);
    }
    assert_eq!(expected.read(&mut expected_buffer)?, 0);
    assert!(calculate_stored_bytes(&server.get_storage_path())? <= 128 * 1024 * 1024);
    Ok(())
}

struct StreamingUpload {
    connection: TcpStream,
    archive: Vec<u8>,
    sent: usize,
}

impl StreamingUpload {
    fn start(server: &Server, fixture: &Fixture, path: &str) -> Result<Self> {
        let address = server
            .url
            .strip_prefix("http://")
            .ok_or("invalid cache URL")?;
        let mut connection = TcpStream::connect(address)?;
        connection.set_read_timeout(Some(Duration::from_secs(5)))?;
        connection.set_write_timeout(Some(Duration::from_secs(5)))?;
        write!(
            connection,
            "POST /upload HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {UPLOAD_TOKEN}\r\nContent-Type: multipart/form-data; boundary=upload\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        )?;
        let metadata = run(Command::new("nix").args([
            "path-info",
            "--store",
            &fixture.publisher_store,
            "--json",
            "--json-format",
            "1",
            "--sigs",
            path,
        ]))?;
        let paths: Value = serde_json::from_str(&metadata)?;
        let metadata = json!({"storePath": path, "info": &paths[path]}).to_string();
        let header = format!(
            "--upload\r\nContent-Disposition: form-data; name=\"metadata\"\r\n\r\n{metadata}\r\n--upload\r\nContent-Disposition: form-data; name=\"nar\"; filename=\"archive\"\r\n\r\n"
        );
        write_chunk(&mut connection, header.as_bytes())?;
        Ok(Self {
            connection,
            archive: compress_path(fixture, path)?,
            sent: 0,
        })
    }

    fn send(&mut self, size: usize) -> Result<()> {
        let end = (self.sent + size).min(self.archive.len());
        write_chunk(&mut self.connection, &self.archive[self.sent..end])?;
        self.sent = end;
        Ok(())
    }

    fn finish(mut self) -> Result<u16> {
        let remaining = self.archive.len() - self.sent;
        self.send(remaining)?;
        write_chunk(&mut self.connection, b"\r\n--upload--\r\n")?;
        self.connection.write_all(b"0\r\n\r\n")?;
        self.status()
    }

    fn status(self) -> Result<u16> {
        let mut status = String::new();
        BufReader::new(self.connection).read_line(&mut status)?;
        Ok(status
            .split_whitespace()
            .nth(1)
            .ok_or("missing HTTP status")?
            .parse()?)
    }
}

fn write_chunk(connection: &mut TcpStream, chunk: &[u8]) -> Result<()> {
    write!(connection, "{:x}\r\n", chunk.len())?;
    connection.write_all(chunk)?;
    connection.write_all(b"\r\n")?;
    Ok(())
}

fn wait_for_temporary_bytes(server: &Server, expected: u64) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut size = 0;
        for entry in fs::read_dir(server.get_storage_path())? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && !entry.file_name().to_string_lossy().ends_with(".narinfo")
            {
                size += entry.metadata()?.len();
            }
        }
        if (expected == 0 && size == 0) || (expected > 0 && size >= expected) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(format!(
                "expected temporary uploads of {expected} bytes, found {size}"
            ))
            .into());
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn create_path(
    fixture: &Fixture,
    directory: &TempDir,
    name: &str,
    size: usize,
    mut state: u64,
) -> Result<(String, usize)> {
    let mut bytes = vec![0_u8; size];
    for byte in &mut bytes {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = state as u8;
    }
    let file = directory.path().join(name);
    fs::write(&file, bytes)?;
    let package = fixture.add_file(&file)?;
    let compressed_size = compress_path(fixture, &package)?.len();
    let references = run(Command::new("nix-store").args([
        "--store",
        &fixture.publisher_store,
        "--query",
        "--references",
        &package,
    ]))?;
    assert_eq!(references, "");
    Ok((package, compressed_size))
}

fn compress_path(fixture: &Fixture, path: &str) -> Result<Vec<u8>> {
    let mut dump = Command::new("nix")
        .args([
            "store",
            "dump-path",
            "--store",
            &fixture.publisher_store,
            path,
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let compressed = Command::new("zstd")
        .args(["--quiet", "--stdout"])
        .stdin(Stdio::from(dump.stdout.take().ok_or("missing NAR stream")?))
        .output()?;
    assert!(dump.wait()?.success());
    assert!(compressed.status.success());
    Ok(compressed.stdout)
}

fn get_narinfo_status(server: &Server, path: &str) -> Result<u16> {
    let address = server
        .url
        .strip_prefix("http://")
        .ok_or("invalid cache URL")?;
    let name = Path::new(path)
        .file_name()
        .ok_or("invalid store path")?
        .to_str()
        .ok_or("invalid store path")?;
    let hash = name.split_once('-').ok_or("invalid store path")?.0;
    let mut connection = TcpStream::connect(address)?;
    connection.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        connection,
        "GET /{hash}.narinfo HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut status = String::new();
    BufReader::new(connection).read_line(&mut status)?;
    Ok(status
        .split_whitespace()
        .nth(1)
        .ok_or("missing HTTP status")?
        .parse()?)
}

fn calculate_stored_bytes(path: &Path) -> Result<u64> {
    let mut size = 0;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        size += if metadata.is_dir() {
            calculate_stored_bytes(&entry.path())?
        } else {
            metadata.len()
        };
    }
    Ok(size)
}
