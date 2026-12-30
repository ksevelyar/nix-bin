use super::storage::{Storage, Upload};
use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    extract::{Multipart, Path, State as AxumState},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::stream;
use nix_bin::signatures::{CacheSigningKey, SignatureStatus, UpstreamKey};
use std::{
    io,
    sync::{Arc, Mutex},
};
use tokio_util::io::{ReaderStream, StreamReader};

pub struct State {
    pub storage: Arc<Mutex<Storage>>,
    pub token: String,
    pub upstream_keys: Vec<UpstreamKey>,
    pub signing_key: CacheSigningKey,
}

pub async fn serve_cache_info() -> &'static str {
    "StoreDir: /nix/store\nWantMassQuery: 0\nPriority: 40\n"
}

pub async fn serve_narinfo(
    AxumState(state): AxumState<Arc<State>>,
    Path(name): Path<String>,
) -> Response {
    let metadata = state
        .storage
        .lock()
        .expect("storage lock poisoned")
        .read_metadata(&name);
    match metadata.and_then(|data| {
        data.map(|data| state.signing_key.sign_narinfo(&data))
            .transpose()
    }) {
        Ok(Some(data)) => ([("content-type", "text/x-nix-narinfo")], data).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

pub async fn serve_archive(
    AxumState(state): AxumState<Arc<State>>,
    Path(name): Path<String>,
) -> Response {
    match Storage::download(&state.storage, &name) {
        Ok(Some(file)) => Body::from_stream(ReaderStream::new(file)).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

pub async fn upload(
    AxumState(state): AxumState<Arc<State>>,
    headers: HeaderMap,
    multipart: Multipart,
) -> Response {
    let expected = format!("Bearer {}", state.token);
    if headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        != Some(expected.as_str())
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match receive_upload(&state, multipart).await {
        Ok(true) => StatusCode::CREATED.into_response(),
        Ok(false) => StatusCode::OK.into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, format!("{error:#}")).into_response(),
    }
}

async fn receive_upload(state: &State, mut multipart: Multipart) -> Result<bool> {
    let mut field = multipart.next_field().await?.context("missing metadata")?;
    ensure!(field.name() == Some("metadata"), "expected metadata first");
    let mut metadata = Vec::new();
    while let Some(chunk) = field.chunk().await? {
        ensure!(
            metadata.len() + chunk.len() <= 4 * 1024 * 1024,
            "metadata is too large"
        );
        metadata.extend_from_slice(&chunk);
    }
    let upload: Upload = serde_json::from_slice(&metadata)?;
    match upload.check_signatures(&state.upstream_keys)? {
        SignatureStatus::Absent => (),
        SignatureStatus::Valid => anyhow::bail!("upload is signed by a configured upstream key"),
        SignatureStatus::Invalid => anyhow::bail!("invalid configured upstream signature"),
    }
    drop(field);
    let field = multipart.next_field().await?.context("missing NAR")?;
    ensure!(field.name() == Some("nar"), "expected NAR");
    let chunks = stream::try_unfold(field, |mut field| async move {
        match field.chunk().await.map_err(io::Error::other)? {
            Some(chunk) => Ok::<_, io::Error>(Some((chunk, field))),
            None => Ok(None),
        }
    });
    let reader = StreamReader::new(Box::pin(chunks));
    Storage::store(Arc::clone(&state.storage), upload, reader).await
}
