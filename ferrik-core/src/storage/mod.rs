//! ActiveStorage-inspired file storage engine for Ferrik.
//!
//! Provides:
//! - A pluggable [`StorageAdapter`] trait with built-in [`LocalStorageAdapter`] (filesystem)
//!   and [`S3StorageAdapter`] (AWS S3, MinIO, Cloudflare R2, DigitalOcean Spaces via SigV4).
//! - A multi-service [`StorageService`] registry configured via `config/storage.toml`.
//! - ActiveStorage-style SeaORM entities ([`models::storage_blobs`] &
//!   [`models::storage_attachments`]) and [`models::StorageStore`] helpers.
//! - Upload extractors for HTML forms (`multipart/form-data`) and APIs (multipart, raw binary,
//!   JSON Base64, and Direct Uploads with signed URLs).
//! - Ready-to-mount HTTP endpoints via [`routes::storage_router`].

pub mod local;
pub mod models;
pub mod routes;
pub mod s3;
pub mod upload;

use async_trait::async_trait;
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use rand::Rng;
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::auth::{constant_time_eq, hmac_sha256};
use crate::config::{
    ephemeral_dev_secret, LocalStorageConfig, StorageAdapterConfig, StorageConfig,
    DEFAULT_MAX_FILE_SIZE_BYTES,
};
use crate::error::AppError;

pub use local::LocalStorageAdapter;
pub use models::{
    storage_attachments, storage_blobs, BlobSummary, DirectUploadResponse, StorageStore,
};
pub use routes::storage_router;
pub use s3::S3StorageAdapter;
pub use upload::{Base64FileUpload, MultipartForm, RawFileUpload, UploadPolicy, UploadedFile};

/// Default expiration for signed download/upload URLs (5 minutes, matching Rails ActiveStorage).
pub const DEFAULT_SIGNED_URL_TTL: Duration = Duration::from_secs(300);

/// Metadata describing an object stored in a [`StorageAdapter`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ObjectMetadata {
    pub key: String,
    pub byte_size: u64,
    pub content_type: Option<String>,
    pub checksum: Option<String>,
}

/// A downloaded object payload together with its metadata.
#[derive(Debug, Clone)]
pub struct StoredObject {
    pub data: Bytes,
    pub metadata: ObjectMetadata,
}

/// A time-limited signed URL for downloading a stored object.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedUrl {
    pub url: String,
    pub expires_at: DateTime<Utc>,
}

/// A time-limited signed URL and required HTTP headers for direct client-to-storage uploads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedUpload {
    pub url: String,
    pub method: String,
    pub headers: BTreeMap<String, String>,
    pub expires_at: DateTime<Utc>,
}

/// Pluggable storage backend trait inspired by Rails `ActiveStorage::Service`.
#[async_trait]
pub trait StorageAdapter: Send + Sync {
    /// Human-readable adapter type identifier (e.g. `"local"`, `"s3"`).
    fn adapter_type(&self) -> &'static str;

    /// Uploads raw bytes under `key`.
    async fn put(
        &self,
        key: &str,
        data: Bytes,
        content_type: &str,
    ) -> Result<ObjectMetadata, AppError>;

    /// Downloads the complete object stored under `key`.
    async fn get(&self, key: &str) -> Result<StoredObject, AppError>;

    /// Deletes the object stored under `key` (idempotent if already missing).
    async fn delete(&self, key: &str) -> Result<(), AppError>;

    /// Returns `true` if an object exists at `key`.
    async fn exists(&self, key: &str) -> Result<bool, AppError>;

    /// Fetches metadata for `key` without downloading the full body.
    async fn head(&self, key: &str) -> Result<ObjectMetadata, AppError>;

    /// Generates a time-limited signed URL to download `key`.
    async fn signed_download_url(
        &self,
        key: &str,
        filename: Option<&str>,
        content_type: Option<&str>,
        expires_in: Duration,
    ) -> Result<SignedUrl, AppError>;

    /// Generates a time-limited signed URL + headers to upload directly to `key`.
    async fn signed_upload_url(
        &self,
        key: &str,
        content_type: &str,
        content_length: Option<u64>,
        checksum_sha256: Option<&str>,
        expires_in: Duration,
    ) -> Result<SignedUpload, AppError>;
}

/// Trait implemented by an application's `AppState` so Ferrik's built-in storage routes
/// (`storage_router`) can access the [`StorageService`] and [`DatabaseConnection`].
pub trait HasStorage: Clone + Send + Sync + 'static {
    fn storage(&self) -> &StorageService;
    fn storage_db(&self) -> &DatabaseConnection;
}

/// Multi-service storage registry managing one or more named [`StorageAdapter`] instances.
#[derive(Clone)]
pub struct StorageService {
    default_service: String,
    max_file_size_bytes: usize,
    signing_secret: Arc<String>,
    adapters: Arc<HashMap<String, Arc<dyn StorageAdapter>>>,
}

impl std::fmt::Debug for StorageService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StorageService")
            .field("default_service", &self.default_service)
            .field("max_file_size_bytes", &self.max_file_size_bytes)
            .field("services", &self.adapters.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl StorageService {
    /// Builds a [`StorageService`] from a [`StorageConfig`] and an HMAC signing secret
    /// (typically `app_config.secret_key`).
    pub fn from_config(
        config: &StorageConfig,
        signing_secret: impl Into<String>,
    ) -> Result<Self, AppError> {
        let secret = signing_secret.into();
        let mut adapters: HashMap<String, Arc<dyn StorageAdapter>> = HashMap::new();

        for (name, adapter_cfg) in &config.services {
            let adapter: Arc<dyn StorageAdapter> = match adapter_cfg {
                StorageAdapterConfig::Local(local_cfg) => Arc::new(LocalStorageAdapter::new(
                    local_cfg.clone(),
                    secret.clone(),
                )),
                StorageAdapterConfig::S3(s3_cfg) => {
                    Arc::new(S3StorageAdapter::new(s3_cfg.clone())?)
                }
            };
            adapters.insert(name.clone(), adapter);
        }

        if !adapters.contains_key(&config.default_service) {
            return Err(AppError::Config(format!(
                "Default storage service '{}' not found in configured adapters",
                config.default_service
            )));
        }

        Ok(Self {
            default_service: config.default_service.clone(),
            max_file_size_bytes: config.max_file_size_bytes,
            signing_secret: Arc::new(secret),
            adapters: Arc::new(adapters),
        })
    }

    /// Creates a simple [`StorageService`] backed by a single [`LocalStorageAdapter`].
    pub fn local(root: impl Into<PathBuf>, signing_secret: impl Into<String>) -> Self {
        let secret = signing_secret.into();
        let local_cfg = LocalStorageConfig {
            root: root.into().to_string_lossy().to_string(),
            public_base_url: None,
        };
        let mut adapters: HashMap<String, Arc<dyn StorageAdapter>> = HashMap::new();
        adapters.insert(
            "local".to_string(),
            Arc::new(LocalStorageAdapter::new(local_cfg, secret.clone())),
        );
        Self {
            default_service: "local".to_string(),
            max_file_size_bytes: DEFAULT_MAX_FILE_SIZE_BYTES,
            signing_secret: Arc::new(secret),
            adapters: Arc::new(adapters),
        }
    }

    /// Creates a default local storage service rooted at `storage/blobs` using the dev secret.
    pub fn default_local() -> Self {
        Self::local("storage/blobs", ephemeral_dev_secret())
    }

    /// Registers an additional custom [`StorageAdapter`] under `name`.
    pub fn with_adapter(
        mut self,
        name: impl Into<String>,
        adapter: Arc<dyn StorageAdapter>,
    ) -> Self {
        let mut map = (*self.adapters).clone();
        map.insert(name.into(), adapter);
        self.adapters = Arc::new(map);
        self
    }

    /// Overrides the active default service name.
    pub fn with_default_service(mut self, name: impl Into<String>) -> Result<Self, AppError> {
        let name = name.into();
        if !self.adapters.contains_key(&name) {
            return Err(AppError::Config(format!(
                "Storage service '{}' is not registered",
                name
            )));
        }
        self.default_service = name;
        Ok(self)
    }

    /// Overrides the maximum allowed upload size in bytes.
    pub fn with_max_file_size_bytes(mut self, max_bytes: usize) -> Self {
        self.max_file_size_bytes = max_bytes;
        self
    }

    /// Returns the name of the default storage service.
    pub fn default_service_name(&self) -> &str {
        &self.default_service
    }

    /// Returns the maximum file size in bytes configured for uploads.
    pub fn max_file_size_bytes(&self) -> usize {
        self.max_file_size_bytes
    }

    /// Returns the HMAC signing secret used for local signed URLs.
    pub fn signing_secret(&self) -> &str {
        &self.signing_secret
    }

    /// Returns the default [`StorageAdapter`].
    pub fn default_adapter(&self) -> Arc<dyn StorageAdapter> {
        self.adapters
            .get(&self.default_service)
            .cloned()
            .expect("default_service is guaranteed to exist in adapters")
    }

    /// Looks up a named [`StorageAdapter`].
    pub fn adapter(&self, service_name: &str) -> Result<Arc<dyn StorageAdapter>, AppError> {
        self.adapters.get(service_name).cloned().ok_or_else(|| {
            AppError::Config(format!("Unknown storage service '{}'", service_name))
        })
    }

    /// Returns the names of all registered storage services.
    pub fn service_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.adapters.keys().cloned().collect();
        names.sort();
        names
    }
}

/// Generates a URL-safe random 28-character base36 blob key (inspired by Rails ActiveStorage).
pub fn generate_blob_key() -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(28);
    for _ in 0..28 {
        let idx = rng.gen_range(0..ALPHABET.len());
        out.push(ALPHABET[idx] as char);
    }
    out
}

/// Validates a blob storage key to prevent path traversal or invalid characters.
pub fn validate_blob_key(key: &str) -> Result<(), AppError> {
    if key.is_empty() || key.len() > 255 {
        return Err(AppError::BadRequest(
            "Storage key must be between 1 and 255 characters".to_string(),
        ));
    }
    if key.contains("..") || key.starts_with('/') || key.ends_with('/') || key.contains('\\') {
        return Err(AppError::BadRequest(format!(
            "Invalid storage key '{}': path traversal is not allowed",
            key
        )));
    }
    if !key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
    {
        return Err(AppError::BadRequest(format!(
            "Invalid storage key '{}': contains unsupported characters",
            key
        )));
    }
    Ok(())
}

/// Sanitizes an uploaded filename by stripping directory components and control characters.
pub fn sanitize_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("upload.bin")
        .trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != ';')
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "upload.bin".to_string()
    } else {
        cleaned
    }
}

/// Computes the Base64-encoded SHA-256 digest of `bytes`.
pub fn sha256_base64(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    BASE64_STANDARD.encode(digest)
}

/// Computes the lowercase hex-encoded SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

/// Signed payload embedded inside local disk direct-upload and download tokens.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalDiskTokenClaims {
    pub purpose: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum_sha256: Option<String>,
    pub exp: i64,
}

/// Signs [`LocalDiskTokenClaims`] using HMAC-SHA256 (`<base64url_payload>.<sig_hex>`).
pub fn sign_disk_token(claims: &LocalDiskTokenClaims, secret: &str) -> Result<String, AppError> {
    let json = serde_json::to_vec(claims)
        .map_err(|e| AppError::Internal(format!("Failed to serialize disk token: {}", e)))?;
    let payload = URL_SAFE_NO_PAD.encode(json);
    let msg = format!("ferrik-disk-token:{}", payload);
    let mac = hmac_sha256(secret.as_bytes(), msg.as_bytes());
    Ok(format!("{}.{}", payload, hex::encode(mac)))
}

/// Verifies a signed local disk token and checks expiration and expected `purpose`.
pub fn verify_disk_token(
    token: &str,
    secret: &str,
    expected_purpose: &str,
) -> Result<LocalDiskTokenClaims, AppError> {
    let Some((payload, sig_hex)) = token.trim().split_once('.') else {
        return Err(AppError::Unauthorized("Malformed storage token".to_string()));
    };
    if sig_hex.len() != 64 {
        return Err(AppError::Unauthorized("Malformed storage token".to_string()));
    }
    let msg = format!("ferrik-disk-token:{}", payload);
    let expected_sig = hex::encode(hmac_sha256(secret.as_bytes(), msg.as_bytes()));
    if !constant_time_eq(sig_hex.as_bytes(), expected_sig.as_bytes()) {
        return Err(AppError::Unauthorized(
            "Invalid storage token signature".to_string(),
        ));
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| AppError::Unauthorized("Corrupted storage token payload".to_string()))?;
    let claims: LocalDiskTokenClaims = serde_json::from_slice(&decoded)
        .map_err(|_| AppError::Unauthorized("Invalid storage token claims".to_string()))?;

    if claims.purpose != expected_purpose {
        return Err(AppError::Forbidden(format!(
            "Storage token purpose mismatch (expected '{}')",
            expected_purpose
        )));
    }
    if Utc::now().timestamp() > claims.exp {
        return Err(AppError::Unauthorized(
            "Storage token has expired".to_string(),
        ));
    }
    validate_blob_key(&claims.key)?;
    Ok(claims)
}
