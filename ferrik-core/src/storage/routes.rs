//! Ready-to-mount ActiveStorage-inspired HTTP routes (`storage_router`).
//!
//! Endpoints:
//! - `POST   /storage/blobs`          — Upload via `multipart/form-data`, raw binary body, or JSON Base64
//! - `GET    /storage/blobs/{key}`    — Serve blob bytes (`?disposition=attachment` to force download)
//! - `GET    /storage/blobs/{key}/url`— Generate a time-limited signed download URL
//! - `DELETE /storage/blobs/{key}`    — Purge blob from adapter and database
//! - `POST   /storage/direct_uploads` — Create a pending blob + signed direct upload URL (S3 or Local)
//! - `PUT    /storage/disk/{token}`   — LocalStorage signed direct upload receiver
//! - `GET    /storage/disk/{token}`   — LocalStorage signed download receiver

use axum::body::Body;
use axum::extract::{FromRequest, Path, Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde::Deserialize;
use std::time::Duration;

use crate::error::AppError;
use crate::storage::models::{
    BlobSummary, DirectUploadRequest, DirectUploadResponse, StorageStore,
};
use crate::storage::upload::{Base64FileUpload, MultipartForm, RawFileUpload};
use crate::storage::{
    sanitize_filename, sha256_base64, verify_disk_token, HasStorage, DEFAULT_SIGNED_URL_TTL,
};

#[derive(Debug, Deserialize, Default)]
pub struct DownloadQuery {
    #[serde(default)]
    pub disposition: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
}

#[derive(Debug, Deserialize, Default)]
pub struct UploadQuery {
    #[serde(default)]
    pub service: Option<String>,
}

/// Constructs an Axum [`Router`] mounting all Ferrik Storage endpoints for any state
/// implementing [`HasStorage`].
pub fn storage_router<S>() -> Router<S>
where
    S: HasStorage,
{
    Router::new()
        .route("/storage/blobs", post(upload_blob_handler::<S>))
        .route(
            "/storage/blobs/{key}",
            get(download_blob_handler::<S>).delete(delete_blob_handler::<S>),
        )
        .route("/storage/blobs/{key}/url", get(signed_url_handler::<S>))
        .route(
            "/storage/direct_uploads",
            post(create_direct_upload_handler::<S>),
        )
        .route(
            "/storage/disk/{token}",
            get(disk_signed_download_handler::<S>).put(disk_signed_upload_handler::<S>),
        )
}

/// `POST /storage/blobs`
///
/// Accepts:
/// 1. `multipart/form-data` (HTML forms & REST clients; supports single or multiple files)
/// 2. `application/json` (`Base64FileUpload`)
/// 3. Raw binary body (`RawFileUpload` with `X-Filename`, `Content-Disposition`, or `?filename=`)
async fn upload_blob_handler<S: HasStorage>(
    State(state): State<S>,
    Query(query): Query<UploadQuery>,
    req: Request,
) -> Result<Response, AppError> {
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let store = StorageStore::new(state.storage_db(), state.storage());

    if content_type.starts_with("multipart/form-data") {
        let form = MultipartForm::from_request(req, &state)
            .await
            .map_err(|fe| fe.error)?;
        let service_override = query
            .service
            .as_deref()
            .or_else(|| form.field("service_name"));
        let files = form.all_files();
        if files.is_empty() {
            return Err(AppError::BadRequest(
                "Multipart request did not contain any uploaded files".to_string(),
            ));
        }

        let mut summaries = Vec::with_capacity(files.len());
        for file in files {
            let blob = store.upload_blob(file, service_override).await?;
            summaries.push(BlobSummary::from(&blob));
        }

        if summaries.len() == 1 {
            return Ok((StatusCode::CREATED, Json(summaries.remove(0))).into_response());
        }
        return Ok((
            StatusCode::CREATED,
            Json(serde_json::json!({ "blobs": summaries })),
        )
            .into_response());
    }

    if content_type.contains("application/json") {
        let Json(payload) = Json::<Base64FileUpload>::from_request(req, &state)
            .await
            .map_err(|e| AppError::BadRequest(e.body_text()))?;
        let service_override = query
            .service
            .as_deref()
            .or(payload.service_name.as_deref())
            .map(str::to_string);
        let file = payload.into_uploaded_file()?;
        let blob = store.upload_blob(&file, service_override.as_deref()).await?;
        return Ok((StatusCode::CREATED, Json(BlobSummary::from(&blob))).into_response());
    }

    let RawFileUpload(file) = RawFileUpload::from_request(req, &state)
        .await
        .map_err(|fe| fe.error)?;
    let blob = store.upload_blob(&file, query.service.as_deref()).await?;
    Ok((StatusCode::CREATED, Json(BlobSummary::from(&blob))).into_response())
}

/// `GET /storage/blobs/{key}` — Streams/serves blob bytes with safe headers.
async fn download_blob_handler<S: HasStorage>(
    State(state): State<S>,
    Path(key): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> Result<Response, AppError> {
    let store = StorageStore::new(state.storage_db(), state.storage());
    let blob = store.find_blob_by_key(&key).await?;
    let object = store.download_blob(&blob).await?;

    let disposition = match query.disposition.as_deref() {
        Some("attachment") => "attachment",
        _ => "inline",
    };
    Ok(build_file_response(
        object.data,
        &blob.content_type,
        &blob.filename,
        disposition,
        Some(&blob.checksum),
    ))
}

/// `GET /storage/blobs/{key}/url` — Returns a signed download URL JSON payload.
async fn signed_url_handler<S: HasStorage>(
    State(state): State<S>,
    Path(key): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> Result<impl IntoResponse, AppError> {
    let store = StorageStore::new(state.storage_db(), state.storage());
    let blob = store.find_blob_by_key(&key).await?;
    let ttl = query
        .expires_in
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_SIGNED_URL_TTL);
    let signed = store.signed_download_url(&blob, Some(ttl)).await?;
    Ok(Json(signed))
}

/// `DELETE /storage/blobs/{key}` — Purges a blob from both adapter and database.
async fn delete_blob_handler<S: HasStorage>(
    State(state): State<S>,
    Path(key): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let store = StorageStore::new(state.storage_db(), state.storage());
    store.purge_blob_by_key(&key).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /storage/direct_uploads` — Issues a signed Direct Upload URL (S3 or Local).
async fn create_direct_upload_handler<S: HasStorage>(
    State(state): State<S>,
    Json(payload): Json<DirectUploadRequest>,
) -> Result<(StatusCode, Json<DirectUploadResponse>), AppError> {
    let store = StorageStore::new(state.storage_db(), state.storage());
    let resp = store.create_direct_upload(payload, None).await?;
    Ok((StatusCode::CREATED, Json(resp)))
}

/// `PUT /storage/disk/{token}` — Receives a signed Direct Upload for `LocalStorageAdapter`.
async fn disk_signed_upload_handler<S: HasStorage>(
    State(state): State<S>,
    Path(token): Path<String>,
    req: Request,
) -> Result<StatusCode, AppError> {
    let claims = verify_disk_token(&token, state.storage().signing_secret(), "upload")?;
    let max_bytes = state.storage().max_file_size_bytes();

    let body = req.into_body();
    let collected = if max_bytes > 0 {
        http_body_util::Limited::new(body, max_bytes)
            .collect()
            .await
            .map_err(|_| {
                AppError::BadRequest(format!(
                    "Direct upload body exceeds maximum allowed size of {} bytes",
                    max_bytes
                ))
            })?
            .to_bytes()
    } else {
        body.collect()
            .await
            .map_err(|e| AppError::BadRequest(format!("Failed to read upload body: {}", e)))?
            .to_bytes()
    };

    if let Some(expected_len) = claims.content_length {
        if collected.len() as u64 != expected_len {
            return Err(AppError::BadRequest(format!(
                "Direct upload size mismatch: expected {} bytes, got {}",
                expected_len,
                collected.len()
            )));
        }
    }

    if let Some(expected_checksum) = claims.checksum_sha256.as_deref() {
        if !expected_checksum.is_empty() {
            let actual = sha256_base64(&collected);
            if actual != expected_checksum {
                return Err(AppError::BadRequest(
                    "Direct upload SHA-256 checksum mismatch".to_string(),
                ));
            }
        }
    }

    let content_type = claims
        .content_type
        .as_deref()
        .unwrap_or("application/octet-stream");

    let adapter = state
        .storage()
        .adapter("local")
        .unwrap_or_else(|_| state.storage().default_adapter());
    adapter.put(&claims.key, collected, content_type).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /storage/disk/{token}` — Serves a signed download for `LocalStorageAdapter`.
async fn disk_signed_download_handler<S: HasStorage>(
    State(state): State<S>,
    Path(token): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> Result<Response, AppError> {
    let claims = verify_disk_token(&token, state.storage().signing_secret(), "download")?;
    let adapter = state
        .storage()
        .adapter("local")
        .unwrap_or_else(|_| state.storage().default_adapter());
    let obj = adapter.get(&claims.key).await?;

    let content_type = claims
        .content_type
        .as_deref()
        .or(obj.metadata.content_type.as_deref())
        .unwrap_or("application/octet-stream");
    let filename = claims.filename.as_deref().unwrap_or(&claims.key);
    let disposition = match query.disposition.as_deref() {
        Some("attachment") => "attachment",
        _ => "inline",
    };

    Ok(build_file_response(
        obj.data,
        content_type,
        filename,
        disposition,
        obj.metadata.checksum.as_deref(),
    ))
}

fn build_file_response(
    data: bytes::Bytes,
    content_type: &str,
    filename: &str,
    disposition: &str,
    etag: Option<&str>,
) -> Response {
    let safe_name = sanitize_filename(filename);
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_DISPOSITION,
            format!("{}; filename=\"{}\"", disposition, safe_name),
        )
        .header(header::CACHE_CONTROL, "private, max-age=300");

    if let Some(tag) = etag {
        if !tag.is_empty() {
            if let Ok(hv) = HeaderValue::from_str(&format!("\"{}\"", tag)) {
                builder = builder.header(header::ETAG, hv);
            }
        }
    }

    builder
        .body(Body::from(data))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
