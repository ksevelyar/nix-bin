use super::support::{Client, Fixture, Result, Server, run};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

#[test]
fn user_publishes_package_when_cache_is_full() -> Result<()> {
    let server = Server::start(&["--storage-limit", "3MiB"], None)?;
    let fixture = Fixture::create()?;
    let client = Client::create(&server, &fixture)?;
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
    let client = Client::create(&server, &fixture)?;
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
    assert_eq!(get_narinfo_status(&server, &a)?, 200);
    Ok(())
}

#[test]
fn user_configures_storage_limit_through_environment_variable() -> Result<()> {
    let server = Server::start(&[], Some("2MiB"))?;
    let fixture = Fixture::create()?;
    let client = Client::create(&server, &fixture)?;
    let files = tempfile::tempdir()?;
    let (package, size) = create_path(&fixture, &files, "oversized", 2_250_000, 6)?;
    assert!(size > 2 * 1024 * 1024);

    let upload = client.publish(&package).output()?;
    assert!(!upload.status.success());
    assert_eq!(get_narinfo_status(&server, &package)?, 404);
    Ok(())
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
    let mut dump = Command::new("nix")
        .args([
            "store",
            "dump-path",
            "--store",
            &fixture.publisher_store,
            &package,
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let compressed = Command::new("zstd")
        .args(["--quiet", "--stdout"])
        .stdin(Stdio::from(dump.stdout.take().ok_or("missing NAR stream")?))
        .output()?;
    assert!(dump.wait()?.success());
    assert!(compressed.status.success());
    let references = run(Command::new("nix-store").args([
        "--store",
        &fixture.publisher_store,
        "--query",
        "--references",
        &package,
    ]))?;
    assert_eq!(references, "");
    Ok((package, compressed.stdout.len()))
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
