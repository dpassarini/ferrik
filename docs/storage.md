# File Storage (ActiveStorage-inspired)

Ferrik includes a built-in, ActiveStorage-inspired file storage engine (`ferrik::storage`) supporting HTML form uploads, REST/AI API uploads, Direct Uploads, polymorphic attachments (`storage_blobs` + `storage_attachments`), and pluggable storage adapters.

## Built-in Adapters

| Adapter | Config `adapter` | Description |
| :--- | :--- | :--- |
| **LocalStorage** (`LocalStorageAdapter`) | `"local"` | Atomic writes to local disk with 2-level fan-out (`<root>/ab/cd/<key>`) and HMAC-SHA256 signed download/upload URLs (`/storage/disk/{token}`). |
| **Amazon S3** (`S3StorageAdapter`) | `"s3"` | Lightweight AWS Signature Version 4 (SigV4) client over `reqwest` — works with AWS S3, MinIO, Cloudflare R2, DigitalOcean Spaces, and LocalStack, including presigned `GET` and `PUT` URLs. |

You can also register custom backends at runtime via `StorageService::with_adapter("gcs", Arc::new(MyGcsAdapter))`.

## Configuration (`config/storage.toml`)

Every new Ferrik app includes `config/storage.toml`:

```toml
default_service = "local"
max_file_size_bytes = 10485760 # 10 MiB

[services.local]
adapter = "local"
root = "storage/blobs"

[services.s3]
adapter = "s3"
bucket = "my-app-uploads"
region = "us-east-1"
# Optional for MinIO / Cloudflare R2 / Spaces:
# endpoint = "http://127.0.0.1:9000"
# force_path_style = true
# prefix = "uploads"
```

Environment overrides:
- `FERRIK_STORAGE_SERVICE` — active service name (e.g. `s3`)
- `FERRIK_STORAGE_ROOT` — overrides local adapter root directory
- `FERRIK_STORAGE_MAX_FILE_BYTES` — overrides max file size in bytes
- `FERRIK_S3_BUCKET`, `FERRIK_S3_REGION`, `FERRIK_S3_ENDPOINT`
- `FERRIK_S3_ACCESS_KEY_ID` / `AWS_ACCESS_KEY_ID`
- `FERRIK_S3_SECRET_ACCESS_KEY` / `AWS_SECRET_ACCESS_KEY`
- `FERRIK_S3_SESSION_TOKEN` / `AWS_SESSION_TOKEN`

## Enabling Storage in an App

Generate the `storage_blobs` & `storage_attachments` migrations, mount `/storage/*` routes, and scaffold integration tests:

```bash
ferrik generate storage
ferrik db migrate
```

## Uploading from HTML Forms (`multipart/form-data`)

Ferrik's `csrf_middleware` automatically injects `_csrf_token` into `<form method="post">` tags and verifies it for `multipart/form-data` submissions:

```html
<form action="/posts" method="post" enctype="multipart/form-data">
  <label>Title <input type="text" name="title" required></label>
  <label>Cover <input type="file" name="cover" accept="image/*" required></label>
  <button type="submit">Publish</button>
</form>
```

In your controller:

```rust
use axum::extract::State;
use ferrik::prelude::*;

pub async fn create(
    State(state): State<AppState>,
    form: MultipartForm,
) -> Result<impl IntoResponse, AppError> {
    let title = form.field("title").unwrap_or_default();
    let cover = form
        .file("cover")
        .ok_or_else(|| AppError::Validation(vec!["cover: required".into()]))?;

    cover.validate(
        &UploadPolicy::new()
            .max_bytes(5 * 1024 * 1024)
            .allow_content_types(["image/*"])
            .allow_extensions(["png", "jpg", "webp"]),
    )?;

    let store = StorageStore::new(&state.db, &state.storage);
    let blob = store.upload_and_attach_one("Post", post_id, "cover", cover).await?;
    Ok((StatusCode::CREATED, axum::Json(BlobSummary::from(&blob))))
}
```

## Uploading via APIs

`storage_router()` exposes ready-to-use endpoints:

- **`POST /storage/blobs`** — accepts:
  - `multipart/form-data` (single or multiple files)
  - Raw binary body (`Content-Type: application/pdf` + `X-Filename: invoice.pdf` or `?filename=invoice.pdf`)
  - JSON Base64 (`{ "filename": "doc.txt", "content_type": "text/plain", "data_base64": "..." }`)
- **`GET /storage/blobs/{key}`** — serves the file (`?disposition=attachment` to force download)
- **`GET /storage/blobs/{key}/url`** — returns a time-limited signed URL (`S3` presigned URL or `Local` HMAC URL)
- **`DELETE /storage/blobs/{key}`** — purges the object from the adapter and deletes its DB records
- **`POST /storage/direct_uploads`** — ActiveStorage Direct Upload: creates a pending blob row and returns `{ blob, direct_upload: { url, method: "PUT", headers, expires_at } }` so clients upload directly to S3 or `/storage/disk/{token}`
