//! End-to-end integration tests for `ferrik_core::storage`:
//! - `StorageConfig` loading (local + S3)
//! - `StorageStore` ActiveStorage blobs & polymorphic attachments (`has_one` / `has_many`)
//! - Multipart HTML forms with `csrf_middleware` protection
//! - REST API uploads (multipart, raw binary, JSON Base64)
//! - Direct Uploads & signed download URLs

use axum::extract::State;
use axum::http::StatusCode;
use axum::middleware;
use axum::routing::post;
use axum::{Json, Router};
use ferrik_core::config::{AppConfig, StorageAdapterConfig, StorageConfig};
use ferrik_core::error::AppError;
use ferrik_core::security::{csrf_middleware, CsrfConfig};
use ferrik_core::storage::{
    sha256_base64, storage_router, BlobSummary, DirectUploadResponse, HasStorage, MultipartForm,
    SignedUrl, StorageService, StorageStore, UploadPolicy, UploadedFile,
};
use ferrik_core::testing::TestApp;
use sea_orm::DatabaseConnection;
use tempfile::tempdir;

#[derive(Clone)]
struct DemoState {
    db: DatabaseConnection,
    storage: StorageService,
}

impl HasStorage for DemoState {
    fn storage(&self) -> &StorageService {
        &self.storage
    }

    fn storage_db(&self) -> &DatabaseConnection {
        &self.db
    }
}

/// Example controller action accepting an HTML `<form enctype="multipart/form-data">`
/// with both text fields (`title`) and a file (`cover`), validated by `UploadPolicy`.
async fn create_post_with_cover(
    State(state): State<DemoState>,
    form: MultipartForm,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    let title = form
        .field("title")
        .ok_or_else(|| AppError::Validation(vec!["title: cannot be blank".to_string()]))?
        .to_string();
    let cover = form
        .file("cover")
        .ok_or_else(|| AppError::Validation(vec!["cover: file is required".to_string()]))?;

    let policy = UploadPolicy::new()
        .max_bytes(1024 * 1024)
        .allow_content_types(["image/*"])
        .allow_extensions(["png", "jpg", "jpeg", "webp"]);
    cover.validate(&policy)?;

    let store = StorageStore::new(&state.db, &state.storage);
    let blob = store
        .upload_and_attach_one("Post", 101, "cover", cover)
        .await?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "title": title,
            "cover": BlobSummary::from(&blob),
        })),
    ))
}

#[test]
fn loads_storage_toml_with_local_and_s3_adapters() {
    let dir = tempdir().unwrap();
    let cfg_path = dir.path().join("storage.toml");
    std::fs::write(
        &cfg_path,
        r#"
default_service = "local"
max_file_size_bytes = 5242880

[services.local]
adapter = "local"
root = "storage/blobs"

[services.s3]
adapter = "s3"
bucket = "ferrik-prod"
region = "sa-east-1"
endpoint = "http://127.0.0.1:9000"
force_path_style = true
access_key_id = "test-key"
secret_access_key = "test-secret"
prefix = "media"
"#,
    )
    .unwrap();

    let cfg = StorageConfig::load_from_path(&cfg_path).unwrap();
    assert_eq!(cfg.default_service, "local");
    assert_eq!(cfg.max_file_size_bytes, 5_242_880);
    assert!(matches!(
        cfg.services.get("local"),
        Some(StorageAdapterConfig::Local(_))
    ));
    assert!(matches!(
        cfg.services.get("s3"),
        Some(StorageAdapterConfig::S3(_))
    ));

    let service = StorageService::from_config(&cfg, "secret-key").unwrap();
    assert_eq!(service.default_service_name(), "local");
    assert_eq!(service.adapter("local").unwrap().adapter_type(), "local");
    assert_eq!(service.adapter("s3").unwrap().adapter_type(), "s3");
}

#[tokio::test]
async fn active_storage_blobs_and_polymorphic_attachments_lifecycle() {
    let dir = tempdir().unwrap();
    let storage_root = dir.path().to_path_buf();
    let app = TestApp::spawn_with(|db| async move {
        StorageStore::ensure_tables(&db).await.unwrap();
        Router::new()
    })
    .await;

    let service = StorageService::local(&storage_root, "test-secret-32-chars-minimum-1234");
    let store = StorageStore::new(app.db(), &service);

    // has_one_attached: upload & attach avatar, then replace it
    let avatar1 = UploadedFile::new("avatar", "v1.png", "image/png", bytes::Bytes::from_static(b"png1"));
    let b1 = store.upload_and_attach_one("User", 7, "avatar", &avatar1).await.unwrap();
    assert_eq!(
        store.attached_one("User", 7, "avatar").await.unwrap().unwrap().key,
        b1.key
    );

    let avatar2 = UploadedFile::new("avatar", "v2.png", "image/png", bytes::Bytes::from_static(b"png2"));
    let b2 = store.upload_and_attach_one("User", 7, "avatar", &avatar2).await.unwrap();
    assert_eq!(
        store.attached_one("User", 7, "avatar").await.unwrap().unwrap().key,
        b2.key
    );

    // has_many_attached: attach multiple gallery images
    let g1 = UploadedFile::new("photos", "a.jpg", "image/jpeg", bytes::Bytes::from_static(b"jpg-a"));
    let g2 = UploadedFile::new("photos", "b.jpg", "image/jpeg", bytes::Bytes::from_static(b"jpg-b"));
    let gallery = store
        .upload_and_attach_many("Post", 55, "photos", &[g1, g2])
        .await
        .unwrap();
    assert_eq!(gallery.len(), 2);
    let fetched = store.attached_many("Post", 55, "photos").await.unwrap();
    assert_eq!(fetched.len(), 2);
    assert_eq!(fetched[0].filename, "a.jpg");
    assert_eq!(fetched[1].filename, "b.jpg");

    // Purge deletes from adapter and DB
    store.purge_blob_by_key(&b2.key).await.unwrap();
    assert!(store.attached_one("User", 7, "avatar").await.unwrap().is_none());
    assert!(!service.default_adapter().exists(&b2.key).await.unwrap());
}

#[tokio::test]
async fn form_multipart_with_csrf_and_api_uploads_and_direct_uploads() {
    let dir = tempdir().unwrap();
    let storage_root = dir.path().to_path_buf();
    let secret = AppConfig::default().secret_key;
    let secret_clone = secret.clone();

    let app = TestApp::spawn_with(move |db| async move {
        StorageStore::ensure_tables(&db).await.unwrap();
        let storage = StorageService::local(&storage_root, secret_clone.clone());
        let state = DemoState { db, storage };
        let csrf_cfg = CsrfConfig::new(secret_clone);

        Router::new()
            .route("/posts", post(create_post_with_cover))
            .merge(storage_router::<DemoState>())
            .layer(middleware::from_fn_with_state(csrf_cfg, csrf_middleware))
            .with_state(state)
    })
    .await;

    // 1. Browser multipart HTML form upload WITH valid CSRF token succeeds
    let created: serde_json::Value = app
        .as_human("1")
        .post_multipart(
            "/posts",
            &[("title", "Rust Storage")],
            &[("cover", "hero.png", "image/png", b"\x89PNG\r\n\x1a\nfake")],
        )
        .await
        .assert_status(StatusCode::CREATED)
        .json();
    assert_eq!(created["title"], "Rust Storage");
    let cover_url = created["cover"]["url"].as_str().unwrap().to_string();

    // Download the attached cover via /storage/blobs/{key}
    let dl = app.get_json(&cover_url).await;
    dl.assert_ok();
    assert_eq!(dl.bytes(), b"\x89PNG\r\n\x1a\nfake");
    dl.assert_header_contains("content-type", "image/png");
    dl.assert_header_contains("x-content-type-options", "nosniff");

    // 2. Browser multipart HTML form upload WITHOUT CSRF token is rejected with 403
    app.as_human("1")
        .without_csrf()
        .post_multipart(
            "/posts",
            &[("title", "No CSRF")],
            &[("cover", "hero.png", "image/png", b"png")],
        )
        .await
        .assert_status(StatusCode::FORBIDDEN);

    // 3. UploadPolicy rejects disallowed file type on /posts
    app.as_human("1")
        .post_multipart(
            "/posts",
            &[("title", "Bad Type")],
            &[("cover", "evil.exe", "application/octet-stream", b"MZ")],
        )
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);

    // 4. API raw binary upload via POST /storage/blobs
    let raw_blob: BlobSummary = app
        .post_bytes(
            "/storage/blobs",
            "application/pdf",
            &[("x-filename", "invoice.pdf")],
            b"%PDF-1.7 test".to_vec(),
        )
        .await
        .assert_status(StatusCode::CREATED)
        .json();
    assert_eq!(raw_blob.filename, "invoice.pdf");
    assert_eq!(raw_blob.content_type, "application/pdf");

    // Signed download URL flow (GET /storage/blobs/{key}/url -> GET /storage/disk/{token})
    let signed: SignedUrl = app
        .get_json(&format!("{}/url", raw_blob.url))
        .await
        .assert_ok()
        .json();
    assert!(signed.url.starts_with("/storage/disk/"));
    let signed_dl = app.get_json(&signed.url).await;
    signed_dl.assert_ok();
    assert_eq!(signed_dl.bytes(), b"%PDF-1.7 test");

    // 5. API JSON Base64 upload via POST /storage/blobs
    let b64_blob: BlobSummary = app
        .post_json(
            "/storage/blobs",
            &serde_json::json!({
                "filename": "notes.txt",
                "content_type": "text/plain",
                "data_base64": "ZmVycmlrLWJhc2U2NA=="
            }),
        )
        .await
        .assert_status(StatusCode::CREATED)
        .json();
    let b64_dl = app.get_json(&b64_blob.url).await;
    b64_dl.assert_ok();
    assert_eq!(b64_dl.bytes(), b"ferrik-base64");

    // 6. ActiveStorage Direct Upload flow with SHA-256 checksum verification
    let payload = b"direct-upload-content";
    let checksum = sha256_base64(payload);
    let direct: DirectUploadResponse = app
        .post_json(
            "/storage/direct_uploads",
            &serde_json::json!({
                "filename": "archive.bin",
                "content_type": "application/octet-stream",
                "byte_size": payload.len(),
                "checksum": checksum
            }),
        )
        .await
        .assert_status(StatusCode::CREATED)
        .json();

    // Tampered payload rejected by checksum check
    app.put_bytes(
        &direct.direct_upload.url,
        "application/octet-stream",
        &[],
        b"wrong-upload-content!".to_vec(),
    )
    .await
    .assert_status(StatusCode::BAD_REQUEST);

    // Valid payload accepted
    app.put_bytes(
        &direct.direct_upload.url,
        "application/octet-stream",
        &[],
        payload.to_vec(),
    )
    .await
    .assert_status(StatusCode::NO_CONTENT);

    let direct_dl = app.get_json(&direct.blob.url).await;
    direct_dl.assert_ok();
    assert_eq!(direct_dl.bytes(), payload);

    // 7. Multi-file multipart upload, attachment disposition, and RawFileUpload query param
    let multi: serde_json::Value = app
        .post_multipart(
            "/storage/blobs",
            &[],
            &[
                ("files", "one.txt", "text/plain", b"111"),
                ("files", "two.txt", "text/plain", b"222"),
            ],
        )
        .await
        .assert_status(StatusCode::CREATED)
        .json();
    assert_eq!(multi["blobs"].as_array().unwrap().len(), 2);

    let first_url = multi["blobs"][0]["url"].as_str().unwrap();
    let att_dl = app.get_json(&format!("{}?disposition=attachment", first_url)).await;
    att_dl.assert_ok();
    att_dl.assert_header_contains("content-disposition", "attachment;");

    let query_raw: BlobSummary = app
        .post_bytes(
            "/storage/blobs?filename=via_query.txt",
            "text/plain",
            &[],
            b"query-body".to_vec(),
        )
        .await
        .assert_status(StatusCode::CREATED)
        .json();
    assert_eq!(query_raw.filename, "via_query.txt");

    // Delete blob via DELETE /storage/blobs/{key}
    app.delete(&query_raw.url)
        .await
        .assert_status(StatusCode::NO_CONTENT);
    app.get_json(&query_raw.url)
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[test]
fn storage_service_helpers_and_disk_token_edge_cases() {
    use ferrik_core::storage::{
        sanitize_filename, sign_disk_token, validate_blob_key, verify_disk_token,
        LocalDiskTokenClaims,
    };

    let dir = tempdir().unwrap();
    let svc = StorageService::local(dir.path(), "secret-key-for-tests-32-bytes!!")
        .with_max_file_size_bytes(4096);
    assert_eq!(svc.max_file_size_bytes(), 4096);
    assert_eq!(svc.service_names(), vec!["local"]);
    assert!(svc.adapter("missing").is_err());
    assert!(svc.clone().with_default_service("missing").is_err());
    assert!(format!("{:?}", svc).contains("StorageService"));

    assert_eq!(sanitize_filename("../foo/bar.png"), "bar.png");
    assert_eq!(sanitize_filename(".."), "upload.bin");
    assert!(validate_blob_key("").is_err());
    assert!(validate_blob_key("bad key!").is_err());

    let claims = LocalDiskTokenClaims {
        purpose: "download".to_string(),
        key: "validkey1234".to_string(),
        filename: Some("a.txt".to_string()),
        content_type: Some("text/plain".to_string()),
        content_length: None,
        checksum_sha256: None,
        exp: chrono::Utc::now().timestamp() + 60,
    };
    let tok = sign_disk_token(&claims, "secret").unwrap();
    assert!(verify_disk_token(&tok, "secret", "download").is_ok());
    assert!(verify_disk_token(&tok, "wrong-secret", "download").is_err());
    assert!(verify_disk_token(&tok, "secret", "upload").is_err());
    assert!(verify_disk_token("malformed", "secret", "download").is_err());

    let expired = LocalDiskTokenClaims {
        exp: chrono::Utc::now().timestamp() - 10,
        ..claims
    };
    let exp_tok = sign_disk_token(&expired, "secret").unwrap();
    assert!(verify_disk_token(&exp_tok, "secret", "download").is_err());
}
