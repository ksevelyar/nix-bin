use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use clap::Parser;
use futures_util::{StreamExt, stream};
use nix_bin::signatures::{
    DEFAULT_UPSTREAM_KEY, SignatureStatus, check_signatures, convert_to_nix32, parse_upstream_keys,
};
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use std::io::{self, IsTerminal, Write, stdout};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio_util::io::ReaderStream;

#[derive(Parser)]
struct Arguments {
    #[arg(long)]
    server: String,
    #[arg(long, env = "NIX_BIN_UPLOAD_TOKEN", hide_env_values = true)]
    token: String,
    #[arg(long, env = "NIX_BIN_SKIP_SIGNED_BY", value_delimiter = ',', default_value = DEFAULT_UPSTREAM_KEY)]
    skip_signed_by: Vec<String>,
    path: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let Arguments {
        server,
        token,
        skip_signed_by,
        path,
    } = Arguments::parse();
    let upstream_keys = parse_upstream_keys(&skip_signed_by)?;
    let output = Command::new("nix")
        .args([
            "path-info",
            "--recursive",
            "--json",
            "--json-format",
            "1",
            "--sigs",
            &path,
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
    let paths: std::collections::BTreeMap<String, Value> = serde_json::from_slice(&output.stdout)?;
    let store_root = resolve_store_root().await?;
    let client = reqwest::Client::new();
    for (store_path, metadata) in paths {
        let nar_hash = metadata["narHash"].as_str().context("missing NAR hash")?;
        let nar_size = metadata["narSize"].as_u64().context("missing NAR size")?;
        let references: Vec<String> = serde_json::from_value(metadata["references"].clone())?;
        let signatures: Vec<String> = serde_json::from_value(metadata["signatures"].clone())?;
        if check_signatures(
            &upstream_keys,
            &store_path,
            nar_hash,
            nar_size,
            &references,
            &signatures,
        )? == SignatureStatus::Valid
        {
            continue;
        }
        if is_cached(&client, &server, &store_path, &metadata).await? {
            continue;
        }
        let compressed_size = publish(&client, &server, &token, &store_path, &store_root, metadata)
            .await
            .with_context(|| format!("failed to publish {store_path}"))?;
        let name = store_path
            .strip_prefix("/nix/store/")
            .context("invalid store path")?;
        println!("{name} {}", format_size(compressed_size as f64));
    }
    Ok(())
}

async fn resolve_store_root() -> Result<PathBuf> {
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

async fn publish(
    client: &reqwest::Client,
    server: &str,
    token: &str,
    path: &str,
    store_root: &Path,
    metadata: Value,
) -> Result<u64> {
    let physical_path = store_root.join(path.trim_start_matches('/'));
    let mut compressor = std::process::Command::new("zstd")
        .args(["--quiet", "--stdout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("failed to start zstd")?;
    let mut input = compressor.stdin.take().context("missing zstd input")?;
    let compressed = tokio::process::ChildStdout::from_std(
        compressor.stdout.take().context("missing zstd output")?,
    )?;
    let encoding = tokio::task::spawn_blocking(move || -> Result<()> {
        let encoded = nix_archive::nar::encode_path(
            &mut input,
            &physical_path,
            nix_archive::nar::CaseHack::native(),
        );
        drop(input);
        let status = compressor.wait()?;
        encoded.context("failed to encode NAR")?;
        ensure!(status.success(), "zstd failed");
        Ok(())
    });
    let uploaded = Arc::new(AtomicU64::new(0));
    let progress = Arc::clone(&uploaded);
    let stream = ReaderStream::new(compressed)
        .inspect(move |chunk| {
            if let Ok(chunk) = chunk {
                progress.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            }
        })
        .chain(stream::once(async move {
            encoding
                .await
                .map_err(io::Error::other)?
                .map_err(|error| io::Error::other(error.to_string()))?;
            Ok(Bytes::new())
        }));
    let form = Form::new()
        .text(
            "metadata",
            json!({"storePath": path, "info": metadata}).to_string(),
        )
        .part("nar", Part::stream(reqwest::Body::wrap_stream(stream)));
    let request = client
        .post(format!("{}/upload", server.trim_end_matches('/')))
        .bearer_auth(token)
        .multipart(form)
        .send();
    tokio::pin!(request);
    let response = if stdout().is_terminal() {
        let started = Instant::now();
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        let name = path
            .strip_prefix("/nix/store/")
            .context("invalid store path")?;
        let response = loop {
            tokio::select! {
                response = &mut request => break response,
                _ = interval.tick() => {
                    let speed = uploaded.load(Ordering::Relaxed) as f64
                        / started.elapsed().as_secs_f64().max(0.001);
                    write!(stdout(), "\r\x1b[2K{name} {}/s", format_size(speed))?;
                    stdout().flush()?;
                }
            }
        };
        write!(stdout(), "\r\x1b[2K")?;
        stdout().flush()?;
        response?
    } else {
        request.await?
    };
    if !response.status().is_success() {
        let status = response.status();
        bail!("upload failed ({status}): {}", response.text().await?);
    }
    Ok(uploaded.load(Ordering::Relaxed))
}

fn format_size(bytes: f64) -> String {
    if bytes >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.2} GiB", bytes / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024.0 * 1024.0 {
        format!("{:.2} MiB", bytes / (1024.0 * 1024.0))
    } else if bytes >= 1024.0 {
        format!("{:.2} KiB", bytes / 1024.0)
    } else {
        format!("{bytes:.0} B")
    }
}

async fn is_cached(
    client: &reqwest::Client,
    server: &str,
    path: &str,
    metadata: &Value,
) -> Result<bool> {
    let name = path
        .strip_prefix("/nix/store/")
        .context("invalid store path")?;
    let hash = name.split_once('-').context("invalid store path")?.0;
    let server = server.trim_end_matches('/');
    let response = client
        .get(format!("{server}/{hash}.narinfo"))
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
    let response = client.head(format!("{server}/{archive}")).send().await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(false);
    }
    response.error_for_status()?;
    Ok(true)
}
