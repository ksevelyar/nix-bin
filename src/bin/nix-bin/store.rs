use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use futures_util::{Stream, StreamExt, stream};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use tokio::process::Command;
use tokio_util::io::{ReaderStream, SyncIoBridge};

pub(crate) async fn query_closure(path: &str) -> Result<BTreeMap<String, Value>> {
    let output = Command::new("nix")
        .args([
            "path-info",
            "--recursive",
            "--json",
            "--json-format",
            "1",
            "--sigs",
            path,
        ])
        .output()
        .await
        .context("failed to query Nix store")?;
    if !output.status.success() {
        bail!(
            "nix path-info failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

pub(crate) async fn resolve_store_root() -> Result<PathBuf> {
    let output = Command::new("nix")
        .args(["store", "info", "--json"])
        .output()
        .await
        .context("failed to query Nix store")?;
    ensure!(
        output.status.success(),
        "nix store info failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let info: Value = serde_json::from_slice(&output.stdout)?;
    let url = info["url"].as_str().context("missing Nix store URL")?;
    if url == "daemon" {
        return Ok(PathBuf::from("/"));
    }
    let store = reqwest::Url::parse(url)?;
    ensure!(store.scheme() == "local", "unsupported Nix store: {url}");
    let mut root = PathBuf::from("/");
    for (name, value) in store.query_pairs() {
        ensure!(name == "root", "unsupported Nix store setting: {name}");
        root = PathBuf::from(value.as_ref());
    }
    Ok(root)
}

pub(crate) fn encode_path(
    store_root: &Path,
    path: &str,
) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
    let physical_path = store_root.join(path.trim_start_matches('/'));
    let (writer, compressed) = tokio::io::duplex(64 * 1024);
    let encoding = tokio::task::spawn_blocking(move || -> Result<()> {
        let mut compressor = zstd::stream::write::Encoder::new(SyncIoBridge::new(writer), 0)?;
        compressor.include_checksum(true)?;
        nix_archive::nar::encode_path(
            &mut compressor,
            &physical_path,
            nix_archive::nar::CaseHack::native(),
        )?;
        compressor.finish()?;
        Ok(())
    });
    ReaderStream::new(compressed).chain(stream::once(async move {
        encoding
            .await
            .map_err(io::Error::other)?
            .map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Bytes::new())
    }))
}
