//! ActiveStorage-inspired SeaORM entities (`storage_blobs` & `storage_attachments`)
//! and the high-level [`StorageStore`] API for uploading, attaching, downloading, and purging files.

use chrono::{DateTime, FixedOffset, Utc};
use schemars::JsonSchema;
use sea_orm::entity::prelude::*;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, Set, Statement,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::error::AppError;
use crate::storage::upload::UploadedFile;
use crate::storage::{
    generate_blob_key, sanitize_filename, validate_blob_key, SignedUpload, SignedUrl,
    StorageService, StoredObject, DEFAULT_SIGNED_URL_TTL,
};

/// SeaORM entity for `storage_blobs` (mirrors Rails `active_storage_blobs`).
pub mod storage_blobs {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "storage_blobs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(unique)]
        pub key: String,
        pub filename: String,
        pub content_type: String,
        pub service_name: String,
        pub byte_size: i64,
        pub checksum: String,
        pub metadata: Option<String>,
        pub created_at: DateTime<FixedOffset>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(has_many = "super::storage_attachments::Entity")]
        Attachments,
    }

    impl Related<super::storage_attachments::Entity> for Entity {
        fn to() -> RelationDef {
            Relation::Attachments.def()
        }
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// SeaORM entity for `storage_attachments` (mirrors Rails `active_storage_attachments`).
///
/// Polymorphically links a `storage_blobs` record to any domain entity via
/// `(record_type, record_id, name)` — supporting both `has_one_attached` and `has_many_attached`.
pub mod storage_attachments {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "storage_attachments")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub name: String,
        pub record_type: String,
        pub record_id: String,
        pub blob_id: i64,
        pub created_at: DateTime<FixedOffset>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::storage_blobs::Entity",
            from = "Column::BlobId",
            to = "super::storage_blobs::Column::Id",
            on_delete = "Cascade"
        )]
        Blob,
    }

    impl Related<super::storage_blobs::Entity> for Entity {
        fn to() -> RelationDef {
            Relation::Blob.def()
        }
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// Public API representation of a stored blob.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct BlobSummary {
    pub id: i64,
    pub key: String,
    pub filename: String,
    pub content_type: String,
    pub service_name: String,
    pub byte_size: i64,
    pub checksum: String,
    pub url: String,
    pub created_at: DateTime<FixedOffset>,
}

impl From<&storage_blobs::Model> for BlobSummary {
    fn from(b: &storage_blobs::Model) -> Self {
        Self {
            id: b.id,
            key: b.key.clone(),
            filename: b.filename.clone(),
            content_type: b.content_type.clone(),
            service_name: b.service_name.clone(),
            byte_size: b.byte_size,
            checksum: b.checksum.clone(),
            url: format!("/storage/blobs/{}", b.key),
            created_at: b.created_at,
        }
    }
}

impl From<storage_blobs::Model> for BlobSummary {
    fn from(b: storage_blobs::Model) -> Self {
        Self::from(&b)
    }
}

/// Request payload for `POST /storage/direct_uploads` (ActiveStorage Direct Upload).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DirectUploadRequest {
    pub filename: String,
    pub content_type: String,
    pub byte_size: u64,
    #[serde(default)]
    pub checksum: Option<String>,
    #[serde(default)]
    pub service_name: Option<String>,
}

/// Response payload for `POST /storage/direct_uploads`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectUploadResponse {
    pub blob: BlobSummary,
    pub direct_upload: SignedUpload,
}

/// High-level coordinator pairing a [`DatabaseConnection`] with a [`StorageService`].
///
/// Mirrors Rails ActiveStorage's blob creation, polymorphic attachments (`has_one_attached` /
/// `has_many_attached`), signed URLs, and purging.
#[derive(Clone)]
pub struct StorageStore<'a> {
    db: &'a DatabaseConnection,
    service: &'a StorageService,
}

impl<'a> StorageStore<'a> {
    /// Creates a new [`StorageStore`] bound to `db` and `service`.
    pub fn new(db: &'a DatabaseConnection, service: &'a StorageService) -> Self {
        Self { db, service }
    }

    /// Creates `storage_blobs` and `storage_attachments` tables if they do not exist.
    ///
    /// Useful in tests (`TestApp`) and prototypes; production apps should run the SeaORM
    /// migration generated by `ferrik generate storage`.
    pub async fn ensure_tables(db: &DatabaseConnection) -> Result<(), AppError> {
        let backend = db.get_database_backend();
        let blobs_sql = r#"
            CREATE TABLE IF NOT EXISTS storage_blobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                key VARCHAR(255) NOT NULL UNIQUE,
                filename VARCHAR(255) NOT NULL,
                content_type VARCHAR(255) NOT NULL,
                service_name VARCHAR(128) NOT NULL,
                byte_size BIGINT NOT NULL,
                checksum VARCHAR(128) NOT NULL,
                metadata TEXT NULL,
                created_at TEXT NOT NULL
            )
        "#;
        let attachments_sql = r#"
            CREATE TABLE IF NOT EXISTS storage_attachments (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name VARCHAR(128) NOT NULL,
                record_type VARCHAR(128) NOT NULL,
                record_id VARCHAR(128) NOT NULL,
                blob_id BIGINT NOT NULL,
                created_at TEXT NOT NULL,
                FOREIGN KEY (blob_id) REFERENCES storage_blobs(id) ON DELETE CASCADE
            )
        "#;
        let index_sql = r#"
            CREATE INDEX IF NOT EXISTS idx_storage_attachments_record
            ON storage_attachments (record_type, record_id, name)
        "#;

        db.execute_raw(Statement::from_string(backend, blobs_sql))
            .await?;
        db.execute_raw(Statement::from_string(backend, attachments_sql))
            .await?;
        db.execute_raw(Statement::from_string(backend, index_sql))
            .await?;
        Ok(())
    }

    /// Uploads `file` to the configured adapter (default or named `service_name`) and
    /// persists a corresponding `storage_blobs` row.
    pub async fn upload_blob(
        &self,
        file: &UploadedFile,
        service_name: Option<&str>,
    ) -> Result<storage_blobs::Model, AppError> {
        let max_bytes = self.service.max_file_size_bytes();
        if max_bytes > 0 && file.bytes.len() > max_bytes {
            return Err(AppError::Validation(vec![format!(
                "{}: file '{}' ({} bytes) exceeds maximum allowed size of {} bytes",
                file.field_name,
                file.filename,
                file.bytes.len(),
                max_bytes
            )]));
        }

        let target_service = service_name.unwrap_or_else(|| self.service.default_service_name());
        let adapter = self.service.adapter(target_service)?;
        let key = generate_blob_key();

        let meta = adapter
            .put(&key, file.bytes.clone(), &file.content_type)
            .await?;

        let now = Utc::now().fixed_offset();
        let active = storage_blobs::ActiveModel {
            key: Set(key.clone()),
            filename: Set(sanitize_filename(&file.filename)),
            content_type: Set(file.content_type.clone()),
            service_name: Set(target_service.to_string()),
            byte_size: Set(meta.byte_size as i64),
            checksum: Set(meta.checksum.unwrap_or_else(|| file.checksum.clone())),
            metadata: Set(None),
            created_at: Set(now),
            ..Default::default()
        };

        match active.insert(self.db).await {
            Ok(model) => Ok(model),
            Err(db_err) => {
                // Best-effort cleanup of orphan object if DB insert fails
                let _ = adapter.delete(&key).await;
                Err(AppError::Database(db_err))
            }
        }
    }

    /// Creates a pending `storage_blobs` record and returns a signed Direct Upload URL + headers
    /// (presigned PUT for S3 or HMAC-signed PUT for LocalStorage).
    pub async fn create_direct_upload(
        &self,
        req: DirectUploadRequest,
        expires_in: Option<Duration>,
    ) -> Result<DirectUploadResponse, AppError> {
        let max_bytes = self.service.max_file_size_bytes() as u64;
        if max_bytes > 0 && req.byte_size > max_bytes {
            return Err(AppError::Validation(vec![format!(
                "file '{}' ({} bytes) exceeds maximum allowed size of {} bytes",
                req.filename, req.byte_size, max_bytes
            )]));
        }

        let target_service = req
            .service_name
            .as_deref()
            .unwrap_or_else(|| self.service.default_service_name());
        let adapter = self.service.adapter(target_service)?;
        let key = generate_blob_key();
        let filename = sanitize_filename(&req.filename);
        let content_type = if req.content_type.trim().is_empty() {
            "application/octet-stream".to_string()
        } else {
            req.content_type.trim().to_string()
        };
        let checksum = req.checksum.clone().unwrap_or_default();

        let signed = adapter
            .signed_upload_url(
                &key,
                &content_type,
                Some(req.byte_size),
                req.checksum.as_deref(),
                expires_in.unwrap_or(DEFAULT_SIGNED_URL_TTL),
            )
            .await?;

        let now = Utc::now().fixed_offset();
        let active = storage_blobs::ActiveModel {
            key: Set(key),
            filename: Set(filename),
            content_type: Set(content_type),
            service_name: Set(target_service.to_string()),
            byte_size: Set(req.byte_size as i64),
            checksum: Set(checksum),
            metadata: Set(Some(r#"{"direct_upload":true}"#.to_string())),
            created_at: Set(now),
            ..Default::default()
        };
        let blob = active.insert(self.db).await?;

        Ok(DirectUploadResponse {
            blob: BlobSummary::from(&blob),
            direct_upload: signed,
        })
    }

    /// Attaches a single blob to `(record_type, record_id, name)`, replacing any previous
    /// attachment for that slot (equivalent to Rails `has_one_attached`).
    pub async fn attach_one(
        &self,
        record_type: &str,
        record_id: impl ToString,
        name: &str,
        blob_id: i64,
    ) -> Result<storage_attachments::Model, AppError> {
        let record_id = record_id.to_string();
        storage_attachments::Entity::delete_many()
            .filter(storage_attachments::Column::RecordType.eq(record_type))
            .filter(storage_attachments::Column::RecordId.eq(&record_id))
            .filter(storage_attachments::Column::Name.eq(name))
            .exec(self.db)
            .await?;

        let active = storage_attachments::ActiveModel {
            name: Set(name.to_string()),
            record_type: Set(record_type.to_string()),
            record_id: Set(record_id),
            blob_id: Set(blob_id),
            created_at: Set(Utc::now().fixed_offset()),
            ..Default::default()
        };
        Ok(active.insert(self.db).await?)
    }

    /// Appends one or more blobs to `(record_type, record_id, name)`
    /// (equivalent to Rails `has_many_attached`).
    pub async fn attach_many(
        &self,
        record_type: &str,
        record_id: impl ToString,
        name: &str,
        blob_ids: &[i64],
    ) -> Result<Vec<storage_attachments::Model>, AppError> {
        let record_id = record_id.to_string();
        let mut created = Vec::with_capacity(blob_ids.len());
        let now = Utc::now().fixed_offset();
        for &blob_id in blob_ids {
            let active = storage_attachments::ActiveModel {
                name: Set(name.to_string()),
                record_type: Set(record_type.to_string()),
                record_id: Set(record_id.clone()),
                blob_id: Set(blob_id),
                created_at: Set(now),
                ..Default::default()
            };
            created.push(active.insert(self.db).await?);
        }
        Ok(created)
    }

    /// Convenience helper: uploads `file` and attaches it as `has_one_attached`.
    pub async fn upload_and_attach_one(
        &self,
        record_type: &str,
        record_id: impl ToString,
        name: &str,
        file: &UploadedFile,
    ) -> Result<storage_blobs::Model, AppError> {
        let blob = self.upload_blob(file, None).await?;
        self.attach_one(record_type, record_id, name, blob.id)
            .await?;
        Ok(blob)
    }

    /// Convenience helper: uploads all `files` and attaches them as `has_many_attached`.
    pub async fn upload_and_attach_many(
        &self,
        record_type: &str,
        record_id: impl ToString,
        name: &str,
        files: &[UploadedFile],
    ) -> Result<Vec<storage_blobs::Model>, AppError> {
        let record_id = record_id.to_string();
        let mut blobs = Vec::with_capacity(files.len());
        let mut ids = Vec::with_capacity(files.len());
        for file in files {
            let blob = self.upload_blob(file, None).await?;
            ids.push(blob.id);
            blobs.push(blob);
        }
        self.attach_many(record_type, record_id, name, &ids).await?;
        Ok(blobs)
    }

    /// Returns the attached blob for a `has_one_attached` slot, if any.
    pub async fn attached_one(
        &self,
        record_type: &str,
        record_id: impl ToString,
        name: &str,
    ) -> Result<Option<storage_blobs::Model>, AppError> {
        let record_id = record_id.to_string();
        let attachment = storage_attachments::Entity::find()
            .filter(storage_attachments::Column::RecordType.eq(record_type))
            .filter(storage_attachments::Column::RecordId.eq(record_id))
            .filter(storage_attachments::Column::Name.eq(name))
            .order_by_desc(storage_attachments::Column::Id)
            .one(self.db)
            .await?;

        match attachment {
            Some(att) => Ok(storage_blobs::Entity::find_by_id(att.blob_id)
                .one(self.db)
                .await?),
            None => Ok(None),
        }
    }

    /// Returns all attached blobs for a `has_many_attached` slot in insertion order.
    pub async fn attached_many(
        &self,
        record_type: &str,
        record_id: impl ToString,
        name: &str,
    ) -> Result<Vec<storage_blobs::Model>, AppError> {
        let record_id = record_id.to_string();
        let attachments = storage_attachments::Entity::find()
            .filter(storage_attachments::Column::RecordType.eq(record_type))
            .filter(storage_attachments::Column::RecordId.eq(record_id))
            .filter(storage_attachments::Column::Name.eq(name))
            .order_by_asc(storage_attachments::Column::Id)
            .all(self.db)
            .await?;

        let mut blobs = Vec::with_capacity(attachments.len());
        for att in attachments {
            if let Some(blob) = storage_blobs::Entity::find_by_id(att.blob_id)
                .one(self.db)
                .await?
            {
                blobs.push(blob);
            }
        }
        Ok(blobs)
    }

    /// Detaches all attachments for `(record_type, record_id, name)` without deleting the blobs.
    pub async fn detach(
        &self,
        record_type: &str,
        record_id: impl ToString,
        name: &str,
    ) -> Result<u64, AppError> {
        let res = storage_attachments::Entity::delete_many()
            .filter(storage_attachments::Column::RecordType.eq(record_type))
            .filter(storage_attachments::Column::RecordId.eq(record_id.to_string()))
            .filter(storage_attachments::Column::Name.eq(name))
            .exec(self.db)
            .await?;
        Ok(res.rows_affected)
    }

    /// Finds a blob by its unique storage `key`.
    pub async fn find_blob_by_key(&self, key: &str) -> Result<storage_blobs::Model, AppError> {
        validate_blob_key(key)?;
        storage_blobs::Entity::find()
            .filter(storage_blobs::Column::Key.eq(key))
            .one(self.db)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("Storage blob '{}'", key)))
    }

    /// Downloads the raw bytes of `blob` from its owning [`StorageAdapter`].
    pub async fn download_blob(
        &self,
        blob: &storage_blobs::Model,
    ) -> Result<StoredObject, AppError> {
        let adapter = self.service.adapter(&blob.service_name)?;
        adapter.get(&blob.key).await
    }

    /// Generates a signed download URL for `blob` using its owning [`StorageAdapter`].
    pub async fn signed_download_url(
        &self,
        blob: &storage_blobs::Model,
        expires_in: Option<Duration>,
    ) -> Result<SignedUrl, AppError> {
        let adapter = self.service.adapter(&blob.service_name)?;
        adapter
            .signed_download_url(
                &blob.key,
                Some(&blob.filename),
                Some(&blob.content_type),
                expires_in.unwrap_or(DEFAULT_SIGNED_URL_TTL),
            )
            .await
    }

    /// Deletes the underlying object from its [`StorageAdapter`] and removes all attachments
    /// and the `storage_blobs` record from the database (equivalent to Rails `blob.purge`).
    pub async fn purge_blob_by_key(&self, key: &str) -> Result<(), AppError> {
        let blob = self.find_blob_by_key(key).await?;
        let adapter = self.service.adapter(&blob.service_name)?;
        adapter.delete(&blob.key).await?;

        storage_attachments::Entity::delete_many()
            .filter(storage_attachments::Column::BlobId.eq(blob.id))
            .exec(self.db)
            .await?;
        storage_blobs::Entity::delete_by_id(blob.id)
            .exec(self.db)
            .await?;
        Ok(())
    }
}
