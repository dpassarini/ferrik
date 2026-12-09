//! Local filesystem storage adapter (`LocalStorageAdapter`), inspired by Rails
//! `ActiveStorage::Service::DiskService`.
//!
//! Stores objects under `<root>/<k0..2>/<k2..4>/<key>` using atomic write-then-rename
//! semantics and generates HMAC-SHA256 signed URLs for `/storage/disk/{token}`.

use async_trait::async_trait;
use bytes::Bytes;
use chrono::Utc;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::fs;

use crate::config::LocalStorageConfig;
use crate::error::AppError;
use crate::storage::{
    sha256_base64, sign_disk_token, validate_blob_key, LocalDiskTokenClaims, ObjectMetadata,
    SignedUpload, SignedUrl, StorageAdapter,
};

/// Local filesystem [`StorageAdapter`] implementation.
#[derive(Debug, Clone)]
pub struct LocalStorageAdapter {
    root: PathBuf,
    public_base_url: Option<String>,
    signing_secret: String,
}

impl LocalStorageAdapter {
    /// Creates a new [`LocalStorageAdapter`] from configuration and an HMAC signing secret.
    pub fn new(config: LocalStorageConfig, signing_secret: impl Into<String>) -> Self {
        Self {
            root: PathBuf::from(config.root),
            public_base_url: config
                .public_base_url
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty()),
            signing_secret: signing_secret.into(),
        }
    }

    /// Returns the root directory path on disk.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolves a validated blob `key` to its sharded on-disk path (`<root>/<ab>/<cd>/<key>`).
    pub fn path_for(&self, key: &str) -> Result<PathBuf, AppError> {
        validate_blob_key(key)?;
        let flat = key.replace('/', "_");
        let path = if flat.len() >= 4 {
            self.root.join(&flat[0..2]).join(&flat[2..4]).join(&flat)
        } else {
            self.root.join(&flat)
        };
        Ok(path)
    }

    fn build_disk_url(&self, token: &str) -> String {
        match &self.public_base_url {
            Some(base) => format!("{}/storage/disk/{}", base, token),
            None => format!("/storage/disk/{}", token),
        }
    }
}

#[async_trait]
impl StorageAdapter for LocalStorageAdapter {
    fn adapter_type(&self) -> &'static str {
        "local"
    }

    async fn put(
        &self,
        key: &str,
        data: Bytes,
        content_type: &str,
    ) -> Result<ObjectMetadata, AppError> {
        let dest = self.path_for(key)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).await.map_err(|e| {
                AppError::Internal(format!(
                    "Failed to create storage directory {}: {}",
                    parent.display(),
                    e
                ))
            })?;
        }

        // Write atomically via a sibling temporary file + rename
        let tmp_name = format!(
            ".{}.{}.tmp",
            dest.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("blob"),
            rand::random::<u64>()
        );
        let tmp_path = dest.with_file_name(tmp_name);

        let checksum = sha256_base64(&data);
        let byte_size = data.len() as u64;

        fs::write(&tmp_path, &data).await.map_err(|e| {
            AppError::Internal(format!(
                "Failed to write temporary blob {}: {}",
                tmp_path.display(),
                e
            ))
        })?;

        if let Err(e) = fs::rename(&tmp_path, &dest).await {
            let _ = fs::remove_file(&tmp_path).await;
            return Err(AppError::Internal(format!(
                "Failed to commit blob {}: {}",
                dest.display(),
                e
            )));
        }

        Ok(ObjectMetadata {
            key: key.to_string(),
            byte_size,
            content_type: Some(content_type.to_string()),
            checksum: Some(checksum),
        })
    }

    async fn get(&self, key: &str) -> Result<crate::storage::StoredObject, AppError> {
        let path = self.path_for(key)?;
        let bytes = match fs::read(&path).await {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(AppError::NotFound(format!("Storage object '{}'", key)));
            }
            Err(e) => {
                return Err(AppError::Internal(format!(
                    "Failed to read storage object '{}': {}",
                    key, e
                )));
            }
        };

        let byte_size = bytes.len() as u64;
        let checksum = sha256_base64(&bytes);
        Ok(crate::storage::StoredObject {
            data: Bytes::from(bytes),
            metadata: ObjectMetadata {
                key: key.to_string(),
                byte_size,
                content_type: None,
                checksum: Some(checksum),
            },
        })
    }

    async fn delete(&self, key: &str) -> Result<(), AppError> {
        let path = self.path_for(key)?;
        match fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(AppError::Internal(format!(
                "Failed to delete storage object '{}': {}",
                key, e
            ))),
        }
    }

    async fn exists(&self, key: &str) -> Result<bool, AppError> {
        let path = self.path_for(key)?;
        Ok(fs::try_exists(&path).await.unwrap_or(false))
    }

    async fn head(&self, key: &str) -> Result<ObjectMetadata, AppError> {
        let path = self.path_for(key)?;
        let meta = match fs::metadata(&path).await {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(AppError::NotFound(format!("Storage object '{}'", key)));
            }
            Err(e) => {
                return Err(AppError::Internal(format!(
                    "Failed to stat storage object '{}': {}",
                    key, e
                )));
            }
        };
        Ok(ObjectMetadata {
            key: key.to_string(),
            byte_size: meta.len(),
            content_type: None,
            checksum: None,
        })
    }

    async fn signed_download_url(
        &self,
        key: &str,
        filename: Option<&str>,
        content_type: Option<&str>,
        expires_in: Duration,
    ) -> Result<SignedUrl, AppError> {
        validate_blob_key(key)?;
        let expires_at = Utc::now()
            + chrono::Duration::from_std(expires_in)
                .unwrap_or_else(|_| chrono::Duration::seconds(300));
        let claims = LocalDiskTokenClaims {
            purpose: "download".to_string(),
            key: key.to_string(),
            filename: filename.map(str::to_string),
            content_type: content_type.map(str::to_string),
            content_length: None,
            checksum_sha256: None,
            exp: expires_at.timestamp(),
        };
        let token = sign_disk_token(&claims, &self.signing_secret)?;
        Ok(SignedUrl {
            url: self.build_disk_url(&token),
            expires_at,
        })
    }

    async fn signed_upload_url(
        &self,
        key: &str,
        content_type: &str,
        content_length: Option<u64>,
        checksum_sha256: Option<&str>,
        expires_in: Duration,
    ) -> Result<SignedUpload, AppError> {
        validate_blob_key(key)?;
        let expires_at = Utc::now()
            + chrono::Duration::from_std(expires_in)
                .unwrap_or_else(|_| chrono::Duration::seconds(300));
        let claims = LocalDiskTokenClaims {
            purpose: "upload".to_string(),
            key: key.to_string(),
            filename: None,
            content_type: Some(content_type.to_string()),
            content_length,
            checksum_sha256: checksum_sha256.map(str::to_string),
            exp: expires_at.timestamp(),
        };
        let token = sign_disk_token(&claims, &self.signing_secret)?;
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".to_string(), content_type.to_string());
        if let Some(len) = content_length {
            headers.insert("Content-Length".to_string(), len.to_string());
        }
        Ok(SignedUpload {
            url: self.build_disk_url(&token),
            method: "PUT".to_string(),
            headers,
            expires_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::verify_disk_token;
    use tempfile::tempdir;

    #[tokio::test]
    async fn local_adapter_put_get_head_exists_delete() {
        let dir = tempdir().unwrap();
        let adapter = LocalStorageAdapter::new(
            LocalStorageConfig {
                root: dir.path().to_string_lossy().to_string(),
                public_base_url: Some("https://files.example.com".to_string()),
            },
            "test-secret-key-at-least-32-chars!!",
        );

        let key = "abcd1234efgh5678";
        assert!(!adapter.exists(key).await.unwrap());

        let meta = adapter
            .put(key, Bytes::from_static(b"hello ferrik storage"), "text/plain")
            .await
            .unwrap();
        assert_eq!(meta.byte_size, 20);
        assert!(adapter.exists(key).await.unwrap());

        // Verify 2-level fan-out directory structure
        let expected_path = dir.path().join("ab").join("cd").join(key);
        assert!(expected_path.exists());

        let head = adapter.head(key).await.unwrap();
        assert_eq!(head.byte_size, 20);

        let obj = adapter.get(key).await.unwrap();
        assert_eq!(obj.data.as_ref(), b"hello ferrik storage");
        assert_eq!(obj.metadata.checksum, meta.checksum);

        let dl = adapter
            .signed_download_url(key, Some("hello.txt"), Some("text/plain"), Duration::from_secs(60))
            .await
            .unwrap();
        assert!(dl.url.starts_with("https://files.example.com/storage/disk/"));
        let token = dl.url.rsplit('/').next().unwrap();
        let claims = verify_disk_token(token, "test-secret-key-at-least-32-chars!!", "download").unwrap();
        assert_eq!(claims.key, key);
        assert_eq!(claims.filename.as_deref(), Some("hello.txt"));

        adapter.delete(key).await.unwrap();
        assert!(!adapter.exists(key).await.unwrap());
        // Deleting again is idempotent
        adapter.delete(key).await.unwrap();
    }

    #[tokio::test]
    async fn local_adapter_rejects_path_traversal() {
        let dir = tempdir().unwrap();
        let adapter = LocalStorageAdapter::new(
            LocalStorageConfig {
                root: dir.path().to_string_lossy().to_string(),
                public_base_url: None,
            },
            "secret",
        );
        assert!(adapter.put("../etc/passwd", Bytes::from_static(b"x"), "text/plain").await.is_err());
        assert!(adapter.get("..").await.is_err());
    }
}
