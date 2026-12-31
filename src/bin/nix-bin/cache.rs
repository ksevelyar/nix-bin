use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use nix_bin::signatures::convert_to_nix32;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) struct Cache {
    client: reqwest::Client,
    server: String,
    token: String,
}

impl Cache {
    pub(crate) fn create(server: String, token: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            server: server.trim_end_matches('/').to_owned(),
            token,
        }
    }

    pub(crate) async fn check(&self, path: &str, metadata: &Value) -> Result<bool> {
        let name = path
            .strip_prefix("/nix/store/")
            .context("invalid store path")?;
        let hash = name.split_once('-').context("invalid store path")?.0;
        let response = self
            .client
            .get(format!("{}/{hash}.narinfo", self.server))
            .send()
            .await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        let mut response = response.error_for_status()?;
        let mut contents = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                contents.len() + chunk.len() <= 4 * 1024 * 1024,
                "cache metadata is too large"
            );
            contents.extend_from_slice(&chunk);
        }
        let contents = String::from_utf8(contents)?;
        let field = |key: &str| contents.lines().find_map(|line| line.strip_prefix(key));
        let nar_hash = metadata["narHash"].as_str().context("missing NAR hash")?;
        let nar_hash = format!("sha256:{}", convert_to_nix32(nar_hash)?);
        let nar_size = metadata["narSize"]
            .as_u64()
            .context("missing NAR size")?
            .to_string();
        let references = metadata["references"]
            .as_array()
            .context("missing references")?
            .iter()
            .map(|reference| {
                reference
                    .as_str()
                    .and_then(|path| path.strip_prefix("/nix/store/"))
                    .context("invalid reference")
            })
            .collect::<Result<Vec<_>>>()?
            .join(" ");
        if field("StorePath: ") != Some(path)
            || field("NarHash: ") != Some(nar_hash.as_str())
            || field("NarSize: ") != Some(nar_size.as_str())
            || field("References: ").unwrap_or("") != references
        {
            bail!("cache contains conflicting metadata for {path}");
        }
        let archive = field("URL: ").context("missing archive URL")?;
        if !archive.starts_with("nar/") || archive.contains("..") {
            bail!("invalid archive URL");
        }
        Ok(true)
    }

    pub(crate) async fn upload(
        &self,
        path: &str,
        metadata: Value,
        compressed: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
        total_uploaded: Arc<AtomicU64>,
    ) -> Result<u64> {
        let uploaded = Arc::new(AtomicU64::new(0));
        let progress = Arc::clone(&uploaded);
        let stream = compressed.inspect(move |chunk| {
            if let Ok(chunk) = chunk {
                let size = chunk.len() as u64;
                progress.fetch_add(size, Ordering::Relaxed);
                total_uploaded.fetch_add(size, Ordering::Relaxed);
            }
        });
        let form = Form::new()
            .text(
                "metadata",
                json!({"storePath": path, "info": metadata}).to_string(),
            )
            .part("nar", Part::stream(reqwest::Body::wrap_stream(stream)));
        let response = self
            .client
            .post(format!("{}/upload", self.server))
            .bearer_auth(&self.token)
            .multipart(form)
            .send()
            .await?;
        if !response.status().is_success() {
            let status = response.status();
            bail!("upload failed ({status}): {}", response.text().await?);
        }
        Ok(uploaded.load(Ordering::Relaxed))
    }
}
