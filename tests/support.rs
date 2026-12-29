use std::error::Error;
use std::fs::{self, File};
use std::io;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub const UPLOAD_TOKEN: &str = "test-upload-token";

pub struct Environment {
    server: Child,
    _directory: TempDir,
    pub cache_url: String,
    pub publisher_store: String,
    pub consumer_store: String,
    pub consumer: PathBuf,
    pub package: String,
    pub public_key: String,
    pub references: String,
    pub closure: String,
}

impl Environment {
    pub fn start() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let publisher = directory.path().join("publisher");
        let consumer = directory.path().join("consumer");
        let publisher_store = format!("local?root={}", publisher.display());
        let consumer_store = format!("local?root={}", consumer.display());
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .ok_or_else(|| io::Error::other("missing workspace directory"))?;
        let expression = r#"
            let pkgs = (builtins.getFlake (toString ./.)).inputs.nixpkgs.legacyPackages.${builtins.currentSystem};
            in pkgs.writeShellScriptBin "opossum-message" ''
              echo "The opossum screams from the bin..."
            ''
        "#;
        let package = run(Command::new("nix").current_dir(workspace).args([
            "build",
            "--impure",
            "--no-link",
            "--print-out-paths",
            "--expr",
            expression,
        ]))?;
        run(Command::new("nix").args([
            "copy",
            "--to",
            &publisher_store,
            "--no-check-sigs",
            &package,
        ]))?;
        let secret_key = directory.path().join("secret-key");
        let secret =
            run(Command::new("nix").args(["key", "generate-secret", "--key-name", "test-cache"]))?;
        fs::write(&secret_key, format!("{secret}\n"))?;
        let public_key = run(Command::new("nix")
            .args(["key", "convert-secret-to-public"])
            .stdin(Stdio::from(File::open(&secret_key)?)))?;
        run(Command::new("nix").args([
            "store",
            "sign",
            "--store",
            &publisher_store,
            "--key-file",
            &secret_key.to_string_lossy(),
            "--recursive",
            &package,
        ]))?;
        let references = run(Command::new("nix-store").args([
            "--store",
            &publisher_store,
            "--query",
            "--references",
            &package,
        ]))?;
        let closure = run(Command::new("nix-store").args([
            "--store",
            &publisher_store,
            "--query",
            "--requisites",
            &package,
        ]))?;
        let (server, cache_url) = start_server(directory.path())?;
        Ok(Self {
            server,
            _directory: directory,
            cache_url,
            publisher_store,
            consumer_store,
            consumer,
            package,
            public_key,
            references,
            closure,
        })
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

pub fn client() -> Result<Command> {
    Ok(Command::new(binary("nix-bin-client")?))
}

pub fn server() -> Result<Command> {
    Ok(Command::new(binary("nix-bin-server")?))
}

fn binary(name: &str) -> Result<PathBuf> {
    let directory = std::env::var_os("NIX_BIN_DIR").ok_or_else(|| {
        io::Error::other("NIX_BIN_DIR must point to the client and server binaries")
    })?;
    Ok(PathBuf::from(directory).join(name))
}

fn start_server(directory: &Path) -> Result<(Child, String)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    drop(listener);
    let mut child = server()?
        .args([
            "--listen",
            &address.to_string(),
            "--storage",
            &directory.join("cache").to_string_lossy(),
            "--upload-token",
            UPLOAD_TOKEN,
        ])
        .stdout(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "cache server exited before becoming ready: {status}"
            ))
            .into());
        }
        if TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok() {
            return Ok((child, format!("http://{address}")));
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::other("cache server did not become ready").into());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn run(command: &mut Command) -> Result<String> {
    let output = command.output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{command:?} failed with {}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ))
        .into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
