mod http;
mod storage;

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post},
};
use clap::Parser;
use nix_bin::signatures::{CacheSigningKey, DEFAULT_UPSTREAM_KEY, parse_upstream_keys};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::Mutex;

#[derive(Parser)]
struct Arguments {
    #[arg(long)]
    listen: String,
    #[arg(long, env = "NIX_BIN_STORAGE")]
    storage: PathBuf,
    #[arg(long, env = "NIX_BIN_UPLOAD_TOKEN", hide_env_values = true)]
    upload_token: String,
    #[arg(long, env = "NIX_BIN_STORAGE_LIMIT", default_value = "10GiB", value_parser = parse_size)]
    storage_limit: u64,
    #[arg(long, env = "NIX_BIN_SKIP_SIGNED_BY", value_delimiter = ',', default_value = DEFAULT_UPSTREAM_KEY)]
    skip_signed_by: Vec<String>,
}

fn parse_size(value: &str) -> std::result::Result<u64, String> {
    let (number, multiplier) = if let Some(number) = value.strip_suffix("GiB") {
        (number, 1024_u64.pow(3))
    } else if let Some(number) = value.strip_suffix("MiB") {
        (number, 1024_u64.pow(2))
    } else if let Some(number) = value.strip_suffix("KiB") {
        (number, 1024_u64)
    } else {
        return Err("size must use KiB, MiB or GiB".into());
    };
    number
        .parse::<u64>()
        .ok()
        .and_then(|size| size.checked_mul(multiplier))
        .filter(|size| *size > 0)
        .ok_or_else(|| "invalid storage limit".into())
}

#[tokio::main]
async fn main() -> Result<()> {
    let arguments = Arguments::parse();
    ensure!(
        !arguments.upload_token.is_empty(),
        "upload token must not be empty"
    );
    let signing_key = CacheSigningKey::parse(
        &std::env::var("NIX_BIN_SIGNING_KEY").context("missing cache signing key")?,
    )?;
    let storage = storage::Storage::open(arguments.storage, arguments.storage_limit)?;
    let listener = tokio::net::TcpListener::bind(&arguments.listen).await?;
    let state = Arc::new(http::State {
        storage: Arc::new(Mutex::new(storage)),
        token: arguments.upload_token,
        upstream_keys: parse_upstream_keys(&arguments.skip_signed_by)?,
        signing_key,
    });
    let app = Router::new()
        .route("/nix-cache-info", get(http::serve_cache_info))
        .route("/upload", post(http::upload))
        .route("/nar/{name}", get(http::serve_archive))
        .route("/{name}", get(http::serve_narinfo))
        .layer(DefaultBodyLimit::disable())
        .with_state(state);
    axum::serve(listener, app).await?;
    Ok(())
}
