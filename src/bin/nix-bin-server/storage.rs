use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use nix_bin::signatures::{self, SignatureStatus, UpstreamKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fmt::Write as _,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    task::{Context as TaskContext, Poll},
};
use tempfile::NamedTempFile;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf},
    process::Command,
    sync::{Mutex, OwnedMutexGuard},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    store_path: String,
    info: PathInfo,
    compressed_size: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathInfo {
    nar_hash: String,
    nar_size: u64,
    references: Vec<String>,
    #[serde(default)]
    signatures: Vec<String>,
    deriver: Option<String>,
    ca: Option<String>,
}

impl Upload {
    pub fn check_signatures(&self, keys: &[UpstreamKey]) -> Result<SignatureStatus> {
        signatures::check_signatures(
            keys,
            &self.store_path,
            &self.info.nar_hash,
            self.info.nar_size,
            &self.info.references,
            &self.info.signatures,
        )
    }
}

struct Entry {
    metadata: String,
    archive: String,
}

pub struct Storage {
    directory: PathBuf,
    limit: u64,
    used: u64,
    entries: VecDeque<Entry>,
}

impl Storage {
    pub fn open(directory: PathBuf, limit: u64) -> Result<Self> {
        fs::create_dir_all(directory.join("nar"))?;
        let mut entries = Vec::new();
        for file in fs::read_dir(&directory)? {
            let file = file?;
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with(".tmp") && file.file_type()?.is_file() {
                fs::remove_file(file.path())?;
                continue;
            }
            let Some(hash) = name.strip_suffix(".narinfo") else {
                continue;
            };
            if !is_valid_store_hash(hash) || !file.file_type()?.is_file() {
                continue;
            }
            let metadata = fs::read_to_string(file.path())?;
            let archive = parse_archive_name(&metadata)?.to_owned();
            if !directory.join("nar").join(&archive).is_file() {
                fs::remove_file(file.path())?;
                continue;
            }
            entries.push((
                file.metadata()?.modified()?,
                Entry {
                    metadata: name,
                    archive,
                },
            ));
        }
        entries.sort_by_key(|(modified, _)| *modified);
        let entries: VecDeque<_> = entries.into_iter().map(|(_, entry)| entry).collect();
        for file in fs::read_dir(directory.join("nar"))? {
            let file = file?;
            let name = file.file_name().to_string_lossy().into_owned();
            if file.file_type()?.is_file()
                && is_valid_archive_name(&name)
                && !entries.iter().any(|entry| entry.archive == name)
            {
                fs::remove_file(file.path())?;
            }
        }
        let used = calculate_directory_size(&directory)?;
        let mut storage = Self {
            directory,
            limit,
            used,
            entries,
        };
        storage.evict_until_fits(0)?;
        Ok(storage)
    }

    pub async fn store(
        &mut self,
        upload: Upload,
        mut reader: impl AsyncRead + Unpin,
    ) -> Result<bool> {
        validate_upload(&upload)?;
        let nar_hash = signatures::convert_to_nix32(&upload.info.nar_hash)?;
        let metadata_name = format!("{}.narinfo", &parse_store_name(&upload.store_path)?[..32]);
        if let Some(entry) = self
            .entries
            .iter()
            .find(|entry| entry.metadata == metadata_name)
        {
            let existing = fs::read_to_string(self.directory.join(&entry.metadata))?;
            ensure!(
                matches_upload_metadata(&existing, &upload, &nar_hash)
                    && self.directory.join("nar").join(&entry.archive).is_file(),
                "conflicting cache entry"
            );
            return Ok(false);
        }
        let expected_metadata = render_narinfo(&upload, &nar_hash, &"0".repeat(52))?;
        let metadata_size = u64::try_from(expected_metadata.len())?;
        let required = upload
            .compressed_size
            .checked_add(metadata_size)
            .context("upload size overflow")?;
        ensure!(required <= self.limit, "entry exceeds storage limit");
        self.evict_until_fits(required)?;

        let temporary = NamedTempFile::new_in(&self.directory)?;
        let mut file = tokio::fs::File::from_std(temporary.reopen()?);
        let mut hash = Sha256::new();
        let mut received = 0_u64;
        let mut buffer = vec![0_u8; 65536];
        loop {
            let count = reader.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            received = received
                .checked_add(u64::try_from(count)?)
                .context("archive size overflow")?;
            ensure!(
                received <= upload.compressed_size,
                "archive exceeds declared size"
            );
            file.write_all(&buffer[..count]).await?;
            hash.update(&buffer[..count]);
        }
        file.flush().await?;
        drop(file);
        ensure!(received == upload.compressed_size, "archive size mismatch");
        verify_nar(temporary.path(), &upload.info).await?;
        let file_hash =
            signatures::convert_to_nix32(&format!("sha256-{}", STANDARD.encode(hash.finalize())))?;
        let archive = format!("{file_hash}.nar.zst");
        let narinfo = render_narinfo(&upload, &nar_hash, &file_hash)?;
        ensure!(
            u64::try_from(narinfo.len())? == metadata_size,
            "metadata size changed"
        );
        let mut metadata_file = NamedTempFile::new_in(&self.directory)?;
        metadata_file.write_all(narinfo.as_bytes())?;
        let archive_path = self.directory.join("nar").join(&archive);
        let new_archive = !archive_path.exists();
        if new_archive {
            temporary.persist(&archive_path)?;
            self.used += received;
        }
        if let Err(error) = metadata_file.persist(self.directory.join(&metadata_name)) {
            if new_archive && fs::remove_file(&archive_path).is_ok() {
                self.used -= received;
            }
            return Err(error.into());
        }
        self.used += metadata_size;
        self.entries.push_back(Entry {
            metadata: metadata_name,
            archive,
        });
        Ok(true)
    }

    fn evict_until_fits(&mut self, required: u64) -> Result<()> {
        while self.used > self.limit - required {
            let entry = self.entries.front().context("not enough space in cache")?;
            let metadata = self.directory.join(&entry.metadata);
            let metadata_size = fs::metadata(&metadata)?.len();
            fs::remove_file(metadata)?;
            self.used -= metadata_size;
            let entry = self.entries.pop_front().context("missing cache entry")?;
            if !self
                .entries
                .iter()
                .any(|other| other.archive == entry.archive)
            {
                let archive = self.directory.join("nar").join(entry.archive);
                let size = fs::metadata(&archive)?.len();
                fs::remove_file(archive)?;
                self.used -= size;
            }
        }
        Ok(())
    }

    pub fn read_metadata(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(hash) = name.strip_suffix(".narinfo") else {
            return Ok(None);
        };
        if !is_valid_store_hash(hash) {
            return Ok(None);
        }
        match fs::read(self.directory.join(name)) {
            Ok(contents) => Ok(Some(contents)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn download(storage: Arc<Mutex<Self>>, name: &str) -> Result<Option<Download>> {
        if !is_valid_archive_name(name) {
            return Ok(None);
        }
        let guard = storage.lock_owned().await;
        match tokio::fs::File::open(guard.directory.join("nar").join(name)).await {
            Ok(file) => Ok(Some(Download {
                file,
                _guard: guard,
            })),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

pub struct Download {
    file: tokio::fs::File,
    _guard: OwnedMutexGuard<Storage>,
}

impl AsyncRead for Download {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.file).poll_read(context, buffer)
    }
}

fn calculate_directory_size(directory: &Path) -> Result<u64> {
    let mut total = 0_u64;
    for file in fs::read_dir(directory)? {
        let file = file?;
        let kind = file.file_type()?;
        let size = if kind.is_dir() {
            calculate_directory_size(&file.path())?
        } else {
            file.metadata()?.len()
        };
        total = total.checked_add(size).context("storage size overflow")?;
    }
    Ok(total)
}

fn validate_upload(upload: &Upload) -> Result<()> {
    parse_store_name(&upload.store_path)?;
    for reference in &upload.info.references {
        parse_store_name(reference)?;
    }
    if let Some(deriver) = &upload.info.deriver {
        parse_store_name(deriver)?;
    }
    for value in upload.info.signatures.iter().chain(upload.info.ca.iter()) {
        ensure!(!value.contains(['\n', '\r']), "invalid metadata");
    }
    ensure!(
        upload.info.nar_hash.starts_with("sha256-"),
        "unsupported NAR hash"
    );
    Ok(())
}

fn parse_store_name(path: &str) -> Result<&str> {
    let name = path
        .strip_prefix("/nix/store/")
        .context("invalid store path")?;
    let bytes = name.as_bytes();
    ensure!(
        bytes.len() > 33 && bytes[32] == b'-' && bytes[..32].iter().copied().all(is_nix_base32),
        "invalid store path"
    );
    ensure!(
        bytes[33..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-._?=".contains(byte)),
        "invalid store path name"
    );
    Ok(name)
}

fn is_valid_store_hash(hash: &str) -> bool {
    hash.len() == 32 && hash.bytes().all(is_nix_base32)
}

fn is_valid_archive_name(name: &str) -> bool {
    name.strip_suffix(".nar.zst")
        .is_some_and(|hash| hash.len() == 52 && hash.bytes().all(is_nix_base32))
}

fn is_nix_base32(byte: u8) -> bool {
    b"0123456789abcdfghijklmnpqrsvwxyz".contains(&byte)
}

fn parse_archive_name(metadata: &str) -> Result<&str> {
    let name = metadata
        .lines()
        .find_map(|line| line.strip_prefix("URL: nar/"))
        .context("missing archive URL")?;
    ensure!(is_valid_archive_name(name), "invalid archive URL");
    Ok(name)
}

fn matches_upload_metadata(metadata: &str, upload: &Upload, nar_hash: &str) -> bool {
    let field = |name: &str| metadata.lines().find_map(|line| line.strip_prefix(name));
    let references = upload
        .info
        .references
        .iter()
        .filter_map(|path| parse_store_name(path).ok())
        .collect::<Vec<_>>()
        .join(" ");
    field("StorePath: ") == Some(upload.store_path.as_str())
        && field("NarHash: ") == Some(format!("sha256:{nar_hash}").as_str())
        && field("NarSize: ") == Some(upload.info.nar_size.to_string().as_str())
        && field("References: ").unwrap_or("") == references
}

fn render_narinfo(upload: &Upload, nar_hash: &str, file_hash: &str) -> Result<String> {
    let references = upload
        .info
        .references
        .iter()
        .map(|path| parse_store_name(path))
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    let mut metadata = format!(
        "StorePath: {}\nURL: nar/{file_hash}.nar.zst\nCompression: zstd\nFileHash: sha256:{file_hash}\nFileSize: {}\nNarHash: sha256:{nar_hash}\nNarSize: {}\nReferences: {references}\n",
        upload.store_path, upload.compressed_size, upload.info.nar_size
    );
    if let Some(deriver) = &upload.info.deriver {
        writeln!(metadata, "Deriver: {}", parse_store_name(deriver)?)?;
    }
    for signature in &upload.info.signatures {
        writeln!(metadata, "Sig: {signature}")?;
    }
    if let Some(ca) = &upload.info.ca {
        writeln!(metadata, "CA: {ca}")?;
    }
    Ok(metadata)
}

async fn verify_nar(path: &Path, info: &PathInfo) -> Result<()> {
    let mut decoder = Command::new("zstd")
        .args(["--quiet", "--decompress", "--stdout"])
        .arg(path)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut output = decoder.stdout.take().context("missing decompressed NAR")?;
    let mut hash = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = vec![0_u8; 65536];
    loop {
        let count = output.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        size = size
            .checked_add(u64::try_from(count)?)
            .context("NAR size overflow")?;
        if size > info.nar_size {
            bail!("NAR exceeds declared size");
        }
        hash.update(&buffer[..count]);
    }
    ensure!(decoder.wait().await?.success(), "invalid compressed NAR");
    ensure!(size == info.nar_size, "NAR size mismatch");
    ensure!(
        format!("sha256-{}", STANDARD.encode(hash.finalize())) == info.nar_hash,
        "NAR hash mismatch"
    );
    Ok(())
}
