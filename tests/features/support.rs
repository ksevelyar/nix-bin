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

pub struct Server {
    process: Child,
    directory: TempDir,
    pub url: String,
    pub public_key: String,
}

impl Server {
    pub fn start(arguments: &[&str], storage_limit_env: Option<&str>) -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let secret_key = directory.path().join("signing-key");
        let secret =
            run(Command::new("nix").args(["key", "generate-secret", "--key-name", "test-server"]))?;
        fs::write(&secret_key, format!("{secret}\n"))?;
        let public_key = run(Command::new("nix")
            .args(["key", "convert-secret-to-public"])
            .stdin(Stdio::from(File::open(&secret_key)?)))?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        drop(listener);
        let mut command = Command::new(get_binary_path("nix-bin-server")?);
        command.args([
            "--listen",
            &address.to_string(),
            "--upload-token",
            UPLOAD_TOKEN,
        ]);
        command
            .args(arguments)
            .env("NIX_BIN_STORAGE", directory.path().join("cache"))
            .env("NIX_BIN_SIGNING_KEY", secret)
            .env("NIX_BIN_SKIP_SIGNED_BY", "")
            .stdout(Stdio::null());
        if let Some(limit) = storage_limit_env {
            command.env("NIX_BIN_STORAGE_LIMIT", limit);
        } else {
            command.env_remove("NIX_BIN_STORAGE_LIMIT");
        }
        let mut server = Self {
            process: command.spawn()?,
            directory,
            url: format!("http://{address}"),
            public_key,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = server.process.try_wait()? {
                return Err(io::Error::other(format!(
                    "cache server exited before becoming ready: {status}"
                ))
                .into());
            }
            if TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok() {
                return Ok(server);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("cache server did not become ready").into());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn get_storage_path(&self) -> PathBuf {
        self.directory.path().join("cache")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

pub struct Client<'a> {
    executable: PathBuf,
    server: &'a Server,
    fixture: &'a Fixture,
}

impl<'a> Client<'a> {
    pub fn create(server: &'a Server, fixture: &'a Fixture) -> Result<Self> {
        Ok(Self {
            executable: get_binary_path("nix-bin")?,
            server,
            fixture,
        })
    }

    pub fn publish(&self, path: &str) -> Command {
        let mut command = Command::new(&self.executable);
        command.args(["--server", &self.server.url, "--token", UPLOAD_TOKEN, path]);
        command.env("NIX_REMOTE", &self.fixture.publisher_store);
        command.env("NIX_BIN_SKIP_SIGNED_BY", "");
        command
    }
}

pub struct Fixture {
    directory: TempDir,
    pub publisher_store: String,
    pub consumer_store: String,
    pub consumer: PathBuf,
    pub public_key: String,
}

impl Fixture {
    pub fn create() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let publisher_store = format!(
            "local?root={}",
            directory.path().join("publisher").display()
        );
        let consumer = directory.path().join("consumer");
        let consumer_store = format!("local?root={}", consumer.display());
        let secret_key = directory.path().join("secret-key");
        let secret =
            run(Command::new("nix").args(["key", "generate-secret", "--key-name", "test-cache"]))?;
        fs::write(&secret_key, format!("{secret}\n"))?;
        let public_key = run(Command::new("nix")
            .args(["key", "convert-secret-to-public"])
            .stdin(Stdio::from(File::open(secret_key)?)))?;
        Ok(Self {
            directory,
            publisher_store,
            consumer_store,
            consumer,
            public_key,
        })
    }

    pub fn build_opossum(&self) -> Result<String> {
        let package = self.build_unsigned_opossum()?;
        self.sign(&package)?;
        Ok(package)
    }

    pub fn build_unsigned_opossum(&self) -> Result<String> {
        let project = Path::new(env!("CARGO_MANIFEST_DIR"));
        let expression = r#"
            let pkgs = (builtins.getFlake (toString ./.)).inputs.nixpkgs.legacyPackages.${builtins.currentSystem};
            in pkgs.writeShellScriptBin "opossum-message" ''
              echo "The opossum screams from the bin..."
            ''
        "#;
        let package = run(Command::new("nix").current_dir(project).args([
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
            &self.publisher_store,
            "--no-check-sigs",
            &package,
        ]))?;
        Ok(package)
    }

    pub fn add_file(&self, path: &Path) -> Result<String> {
        let package = run(Command::new("nix")
            .args([
                "store",
                "add",
                "--store",
                &self.publisher_store,
                "--mode",
                "flat",
            ])
            .arg(path))?;
        self.sign(&package)?;
        Ok(package)
    }

    fn sign(&self, package: &str) -> Result<()> {
        run(Command::new("nix")
            .args([
                "store",
                "sign",
                "--store",
                &self.publisher_store,
                "--key-file",
            ])
            .arg(self.directory.path().join("secret-key"))
            .args(["--recursive", package]))?;
        Ok(())
    }
}

pub fn get_binary_path(name: &str) -> Result<PathBuf> {
    let directory = std::env::var_os("NIX_BIN_DIR").ok_or_else(|| {
        io::Error::other("NIX_BIN_DIR must point to the client and server binaries")
    })?;
    Ok(PathBuf::from(directory).join(name))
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
