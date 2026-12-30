use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use nix_bin::signatures::{self, SignatureStatus, UpstreamKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fmt::Write as _,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    task::{Context as TaskContext, Poll},
};
use tempfile::NamedTempFile;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    store_path: String,
    info: PathInfo,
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
    downloads: HashMap<String, usize>,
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
            downloads: HashMap::new(),
        };
        storage.evict_until_fits(0)?;
        Ok(storage)
    }

    pub async fn store(
        storage: Arc<Mutex<Self>>,
        upload: Upload,
        mut reader: impl AsyncRead + Unpin,
    ) -> Result<bool> {
        validate_upload(&upload)?;
        let nar_hash = signatures::convert_to_nix32(&upload.info.nar_hash)?;
        let metadata_name = format!("{}.narinfo", &parse_store_name(&upload.store_path)?[..32]);
        let temporary = {
            let state = storage.lock().expect("storage lock poisoned");
            if state.contains_upload(&metadata_name, &upload, &nar_hash)? {
                return Ok(false);
            }
            NamedTempFile::new_in(&state.directory)?
        };
        let mut incoming = IncomingUpload {
            file: Some(tokio::fs::File::from_std(temporary.reopen()?)),
            temporary: Some(temporary),
            storage: Arc::clone(&storage),
            reserved: 0,
        };
        let mut hash = Sha256::new();
        let mut received = 0_u64;
        let mut buffer = vec![0_u8; 65536];
        loop {
            let count = reader.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            let size = u64::try_from(count)?;
            {
                let mut state = storage.lock().expect("storage lock poisoned");
                state.reserve(size)?;
                incoming.reserved += size;
            }
            let file = incoming.file.as_mut().context("missing temporary file")?;
            file.write_all(&buffer[..count]).await?;
            file.flush().await?;
            received += size;
            hash.update(&buffer[..count]);
        }
        drop(incoming.file.take());
        let file_hash =
            signatures::convert_to_nix32(&format!("sha256-{}", STANDARD.encode(hash.finalize())))?;
        let archive = format!("{file_hash}.nar.zst");
        let narinfo = render_narinfo(&upload, &nar_hash, &file_hash, received)?;
        let metadata_size = u64::try_from(narinfo.len())?;
        let mut state = storage.lock().expect("storage lock poisoned");
        if state.contains_upload(&metadata_name, &upload, &nar_hash)? {
            return Ok(false);
        }
        state.reserve(metadata_size)?;
        incoming.reserved += metadata_size;
        let mut metadata_file = NamedTempFile::new_in(&state.directory)?;
        metadata_file.write_all(narinfo.as_bytes())?;
        let metadata_path = state.directory.join(&metadata_name);
        metadata_file
            .persist(&metadata_path)
            .map_err(|error| error.error)?;
        let archive_path = state.directory.join("nar").join(&archive);
        let temporary = incoming
            .temporary
            .take()
            .context("missing temporary file")?;
        if archive_path.exists() {
            drop(temporary);
            state.used -= received;
        } else if let Err(error) = temporary.persist(&archive_path) {
            drop(error.file);
            fs::remove_file(metadata_path)?;
            return Err(error.error.into());
        }
        incoming.reserved = 0;
        state.entries.push_back(Entry {
            metadata: metadata_name,
            archive,
        });
        Ok(true)
    }

    fn contains_upload(
        &self,
        metadata_name: &str,
        upload: &Upload,
        nar_hash: &str,
    ) -> Result<bool> {
        if let Some(entry) = self
            .entries
            .iter()
            .find(|entry| entry.metadata == metadata_name)
        {
            let existing = fs::read_to_string(self.directory.join(&entry.metadata))?;
            ensure!(
                matches_upload_metadata(&existing, upload, nar_hash)
                    && self.directory.join("nar").join(&entry.archive).is_file(),
                "conflicting cache entry"
            );
            return Ok(true);
        }
        Ok(false)
    }

    fn reserve(&mut self, size: u64) -> Result<()> {
        ensure!(size <= self.limit, "entry exceeds storage limit");
        self.evict_until_fits(size)?;
        self.used += size;
        Ok(())
    }

    fn evict_until_fits(&mut self, required: u64) -> Result<()> {
        while self.used > self.limit - required {
            let index = self
                .entries
                .iter()
                .position(|entry| !self.downloads.contains_key(&entry.archive))
                .context("not enough space in cache")?;
            let entry = &self.entries[index];
            let metadata = self.directory.join(&entry.metadata);
            let metadata_size = fs::metadata(&metadata)?.len();
            fs::remove_file(metadata)?;
            self.used -= metadata_size;
            let entry = self.entries.remove(index).context("missing cache entry")?;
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

    pub fn download(storage: &Arc<Mutex<Self>>, name: &str) -> Result<Option<Download>> {
        if !is_valid_archive_name(name) {
            return Ok(None);
        }
        let mut state = storage.lock().expect("storage lock poisoned");
        match fs::File::open(state.directory.join("nar").join(name)) {
            Ok(file) => {
                *state.downloads.entry(name.to_owned()).or_default() += 1;
                Ok(Some(Download {
                    file: tokio::fs::File::from_std(file),
                    _pin: DownloadPin {
                        name: name.to_owned(),
                        storage: Arc::clone(storage),
                    },
                }))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

struct IncomingUpload {
    file: Option<tokio::fs::File>,
    temporary: Option<NamedTempFile>,
    storage: Arc<Mutex<Storage>>,
    reserved: u64,
}

impl Drop for IncomingUpload {
    fn drop(&mut self) {
        drop(self.file.take());
        let temporary = self.temporary.take();
        let reserved = self.reserved;
        if temporary.is_none() && reserved == 0 {
            return;
        }
        let mut state = self.storage.lock().expect("storage lock poisoned");
        drop(temporary);
        state.used -= reserved;
    }
}

pub struct Download {
    file: tokio::fs::File,
    _pin: DownloadPin,
}

struct DownloadPin {
    name: String,
    storage: Arc<Mutex<Storage>>,
}

impl Drop for DownloadPin {
    fn drop(&mut self) {
        let mut state = self.storage.lock().expect("storage lock poisoned");
        let count = state
            .downloads
            .get_mut(&self.name)
            .expect("missing download");
        *count -= 1;
        if *count == 0 {
            state.downloads.remove(&self.name);
        }
    }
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

fn render_narinfo(
    upload: &Upload,
    nar_hash: &str,
    file_hash: &str,
    compressed_size: u64,
) -> Result<String> {
    let references = upload
        .info
        .references
        .iter()
        .map(|path| parse_store_name(path))
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    let mut metadata = format!(
        "StorePath: {}\nURL: nar/{file_hash}.nar.zst\nCompression: zstd\nFileHash: sha256:{file_hash}\nFileSize: {}\nNarHash: sha256:{nar_hash}\nNarSize: {}\nReferences: {references}\n",
        upload.store_path, compressed_size, upload.info.nar_size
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
