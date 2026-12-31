mod cache;
mod store;

use anyhow::{Context, Result};
use cache::Cache;
use clap::Parser;
use futures_util::{StreamExt, TryStreamExt, stream};
use nix_bin::signatures::{
    DEFAULT_UPSTREAM_KEY, SignatureStatus, check_signatures, parse_upstream_keys,
};
use serde_json::Value;
use std::io::{IsTerminal, Write, stdout};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Parser)]
struct Arguments {
    #[arg(long)]
    server: String,
    #[arg(long, env = "NIX_BIN_UPLOAD_TOKEN", hide_env_values = true)]
    token: String,
    #[arg(long, env = "NIX_BIN_SKIP_SIGNED_BY", value_delimiter = ',', default_value = DEFAULT_UPSTREAM_KEY)]
    skip_signed_by: Vec<String>,
    #[arg(long, default_value = "10")]
    pool: NonZeroUsize,
    path: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let Arguments {
        server,
        token,
        skip_signed_by,
        pool,
        path,
    } = Arguments::parse();
    let upstream_keys = parse_upstream_keys(&skip_signed_by)?;
    let paths = store::query_closure(&path).await?;
    let store_root = store::resolve_store_root().await?;
    let cache = Cache::create(server, token);
    let missing: Vec<_> = stream::iter(paths)
        .map(|(store_path, metadata)| {
            let cache = &cache;
            let upstream_keys = &upstream_keys;
            async move {
                let nar_hash = metadata["narHash"].as_str().context("missing NAR hash")?;
                let nar_size = metadata["narSize"].as_u64().context("missing NAR size")?;
                let references: Vec<String> =
                    serde_json::from_value(metadata["references"].clone())?;
                let signatures: Vec<String> =
                    serde_json::from_value(metadata["signatures"].clone())?;
                if check_signatures(
                    upstream_keys,
                    &store_path,
                    nar_hash,
                    nar_size,
                    &references,
                    &signatures,
                )? == SignatureStatus::Valid
                    || cache.check(&store_path, &metadata).await?
                {
                    return Ok(None);
                }
                Ok::<_, anyhow::Error>(Some((store_path, metadata)))
            }
        })
        .buffer_unordered(pool.get())
        .try_collect()
        .await?;
    for (store_path, metadata) in missing.into_iter().flatten() {
        let compressed_size = publish(&cache, &store_path, &store_root, metadata)
            .await
            .with_context(|| format!("failed to publish {store_path}"))?;
        let name = store_path
            .strip_prefix("/nix/store/")
            .context("invalid store path")?;
        println!("{name} {}", format_size(compressed_size as f64));
    }
    Ok(())
}

async fn publish(cache: &Cache, path: &str, store_root: &Path, metadata: Value) -> Result<u64> {
    let compressed = store::encode_path(store_root, path);
    let uploaded = Arc::new(AtomicU64::new(0));
    let request = cache.upload(path, metadata, compressed, Arc::clone(&uploaded));
    tokio::pin!(request);
    if stdout().is_terminal() {
        let started = Instant::now();
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        let name = path
            .strip_prefix("/nix/store/")
            .context("invalid store path")?;
        let result = loop {
            tokio::select! {
                result = &mut request => break result,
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
        result
    } else {
        request.await
    }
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
