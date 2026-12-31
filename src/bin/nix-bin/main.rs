mod cache;
mod store;

use anyhow::{Context, Result};
use cache::Cache;
use clap::Parser;
use futures_util::{StreamExt, TryStreamExt, stream};
use nix_bin::signatures::{
    DEFAULT_UPSTREAM_KEY, SignatureStatus, check_signatures, parse_upstream_keys,
};
use std::io::{IsTerminal, Write, stdout};
use std::num::NonZeroUsize;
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
    if missing.iter().all(Option::is_none) {
        return Ok(());
    }
    let total_uploaded = Arc::new(AtomicU64::new(0));
    let uploads = stream::iter(missing.into_iter().flatten())
        .map(|(store_path, metadata)| {
            let cache = &cache;
            let store_root = &store_root;
            let total_uploaded = Arc::clone(&total_uploaded);
            async move {
                let compressed = store::encode_path(store_root, &store_path);
                let compressed_size = cache
                    .upload(&store_path, metadata, compressed, total_uploaded)
                    .await
                    .with_context(|| format!("failed to publish {store_path}"))?;
                Ok::<_, anyhow::Error>((store_path, compressed_size))
            }
        })
        .buffer_unordered(pool.get());
    tokio::pin!(uploads);
    let interactive = stdout().is_terminal();
    let started = Instant::now();
    let mut interval = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            result = uploads.next() => {
                if interactive {
                    write!(stdout(), "\r\x1b[2K")?;
                    stdout().flush()?;
                }
                let Some(result) = result else { break };
                let (store_path, compressed_size) = result?;
                let name = store_path.strip_prefix("/nix/store/").context("invalid store path")?;
                println!("{name} {}", format_size(compressed_size as f64));
            }
            _ = interval.tick(), if interactive => {
                let speed = total_uploaded.load(Ordering::Relaxed) as f64
                    / started.elapsed().as_secs_f64().max(0.001);
                write!(stdout(), "\r\x1b[2KUploading {}/s", format_size(speed))?;
                stdout().flush()?;
            }
        }
    }
    Ok(())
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
