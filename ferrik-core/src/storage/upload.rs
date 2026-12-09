//! Upload extractors and validation helpers for HTML forms (`multipart/form-data`)
//! and APIs (multipart, raw binary body, and JSON Base64).

use axum::extract::{FromRequest, Multipart, Request};
use axum::http::header;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bytes::Bytes;
use http_body_util::BodyExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::error::{AppError, FormattedError};
use crate::response::Format;
use crate::storage::{sanitize_filename, sha256_base64};

/// A single uploaded file extracted from a multipart form, raw binary API request,
/// or JSON Base64 payload.
#[derive(Debug, Clone)]
pub struct UploadedFile {
    /// Form field name (e.g. `"avatar"`, `"file"`, `"documents"`).
    pub field_name: String,
    /// Sanitized original filename (e.g. `"photo.png"`).
    pub filename: String,
    /// MIME content type (defaults to `"application/octet-stream"` when omitted).
    pub content_type: String,
    /// Raw file bytes.
    pub bytes: Bytes,
    /// Base64-encoded SHA-256 checksum of `bytes`.
    pub checksum: String,
}

impl UploadedFile {
    /// Constructs an [`UploadedFile`] from raw parts, sanitizing the filename and computing
    /// its SHA-256 checksum.
    pub fn new(
        field_name: impl Into<String>,
        filename: impl AsRef<str>,
        content_type: impl Into<String>,
        bytes: Bytes,
    ) -> Self {
        let ct = content_type.into();
        let content_type = if ct.trim().is_empty() {
            "application/octet-stream".to_string()
        } else {
            ct.trim().to_string()
        };
        let checksum = sha256_base64(&bytes);
        Self {
            field_name: field_name.into(),
            filename: sanitize_filename(filename.as_ref()),
            content_type,
            bytes,
            checksum,
        }
    }

    /// Size of the uploaded file in bytes.
    pub fn byte_size(&self) -> u64 {
        self.bytes.len() as u64
    }

    /// Validates this file against an [`UploadPolicy`].
    pub fn validate(&self, policy: &UploadPolicy) -> Result<(), AppError> {
        policy.validate(self)
    }
}

/// Declarative validation rules for uploaded files (size limits and MIME/extension allowlists).
#[derive(Debug, Clone, Default)]
pub struct UploadPolicy {
    pub max_bytes: Option<usize>,
    pub allowed_content_types: Vec<String>,
    pub allowed_extensions: Vec<String>,
}

impl UploadPolicy {
    /// Creates an empty policy with no restrictions.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the maximum allowed file size in bytes.
    pub fn max_bytes(mut self, max: usize) -> Self {
        self.max_bytes = Some(max);
        self
    }

    /// Restricts uploads to matching MIME types (supports exact matches like `"application/pdf"`
    /// and wildcard prefixes like `"image/*"`).
    pub fn allow_content_types<I, S>(mut self, types: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_content_types = types
            .into_iter()
            .map(|s| s.into().trim().to_ascii_lowercase())
            .collect();
        self
    }

    /// Restricts uploads to matching file extensions (case-insensitive, with or without leading `.`).
    pub fn allow_extensions<I, S>(mut self, exts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_extensions = exts
            .into_iter()
            .map(|s| {
                s.into()
                    .trim()
                    .trim_start_matches('.')
                    .to_ascii_lowercase()
            })
            .collect();
        self
    }

    /// Validates `file` against this policy, returning [`AppError::Validation`] on failure.
    pub fn validate(&self, file: &UploadedFile) -> Result<(), AppError> {
        let mut errors = Vec::new();

        if let Some(max) = self.max_bytes {
            if file.bytes.len() > max {
                errors.push(format!(
                    "{}: file '{}' ({} bytes) exceeds maximum allowed size of {} bytes",
                    file.field_name,
                    file.filename,
                    file.bytes.len(),
                    max
                ));
            }
        }

        if !self.allowed_content_types.is_empty() {
            let ct = file
                .content_type
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let matched = self.allowed_content_types.iter().any(|allowed| {
                if let Some(prefix) = allowed.strip_suffix("/*") {
                    ct.starts_with(&format!("{}/", prefix))
                } else {
                    ct == *allowed
                }
            });
            if !matched {
                errors.push(format!(
                    "{}: content type '{}' is not allowed",
                    file.field_name, file.content_type
                ));
            }
        }

        if !self.allowed_extensions.is_empty() {
            let ext = file
                .filename
                .rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase())
                .unwrap_or_default();
            if ext.is_empty() || !self.allowed_extensions.iter().any(|a| a == &ext) {
                errors.push(format!(
                    "{}: file extension for '{}' is not allowed",
                    file.field_name, file.filename
                ));
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(AppError::Validation(errors))
        }
    }
}

/// Axum extractor for `multipart/form-data` requests supporting both HTML forms
/// (`<form enctype="multipart/form-data" method="post">`) and REST API file uploads.
///
/// Captures all text fields and all uploaded files in a single pass.
#[derive(Debug, Clone, Default)]
pub struct MultipartForm {
    fields: HashMap<String, Vec<String>>,
    files: Vec<UploadedFile>,
}

impl MultipartForm {
    /// Returns the first text value for form field `name`.
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .get(name)
            .and_then(|v| v.first())
            .map(String::as_str)
    }

    /// Returns all text values for form field `name`.
    pub fn field_values(&self, name: &str) -> &[String] {
        self.fields.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Returns all text fields as a single-value map (first value per key).
    pub fn fields_map(&self) -> HashMap<String, String> {
        self.fields
            .iter()
            .filter_map(|(k, v)| v.first().map(|val| (k.clone(), val.clone())))
            .collect()
    }

    /// Returns the first uploaded file matching `field_name`.
    pub fn file(&self, field_name: &str) -> Option<&UploadedFile> {
        self.files.iter().find(|f| f.field_name == field_name)
    }

    /// Returns the first uploaded file regardless of field name (useful for generic API endpoints).
    pub fn first_file(&self) -> Option<&UploadedFile> {
        self.files.first()
    }

    /// Returns all uploaded files matching `field_name` (for `<input type="file" multiple>`).
    pub fn files_for(&self, field_name: &str) -> Vec<&UploadedFile> {
        self.files
            .iter()
            .filter(|f| f.field_name == field_name)
            .collect()
    }

    /// Returns all uploaded files across all fields.
    pub fn all_files(&self) -> &[UploadedFile] {
        &self.files
    }

    /// Consumes the form and returns all uploaded files.
    pub fn into_files(self) -> Vec<UploadedFile> {
        self.files
    }
}

impl<S> FromRequest<S> for MultipartForm
where
    S: Send + Sync,
{
    type Rejection = FormattedError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let format = Format::negotiate(req.uri().path(), req.headers());
        let mut multipart = Multipart::from_request(req, state)
            .await
            .map_err(|err| AppError::BadRequest(err.body_text()).with_format(format))?;

        let mut form = MultipartForm::default();

        while let Some(field) = multipart
            .next_field()
            .await
            .map_err(|err| AppError::BadRequest(err.body_text()).with_format(format))?
        {
            let name = field.name().unwrap_or("file").to_string();
            let file_name = field.file_name().map(str::to_string);
            let content_type = field.content_type().map(str::to_string);

            if let Some(filename) = file_name {
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|err| AppError::BadRequest(err.body_text()).with_format(format))?;
                // Skip empty unselected `<input type="file">` controls in HTML forms
                if filename.trim().is_empty() && bytes.is_empty() {
                    continue;
                }
                let ct = content_type.unwrap_or_else(|| "application/octet-stream".to_string());
                form.files.push(UploadedFile::new(name, filename, ct, bytes));
            } else {
                let value = field
                    .text()
                    .await
                    .map_err(|err| AppError::BadRequest(err.body_text()).with_format(format))?;
                form.fields.entry(name).or_default().push(value);
            }
        }

        Ok(form)
    }
}

/// Axum extractor for raw binary API file uploads (`POST` / `PUT` with raw bytes in the body).
///
/// Determines filename from (in order):
/// 1. `X-Filename` header
/// 2. `Content-Disposition: attachment; filename="..."` header
/// 3. `?filename=...` query parameter
/// 4. Fallback `"upload.bin"`
#[derive(Debug, Clone)]
pub struct RawFileUpload(pub UploadedFile);

impl<S> FromRequest<S> for RawFileUpload
where
    S: Send + Sync,
{
    type Rejection = FormattedError;

    async fn from_request(req: Request, _state: &S) -> Result<Self, Self::Rejection> {
        let format = Format::negotiate(req.uri().path(), req.headers());
        let (parts, body) = req.into_parts();

        let content_type = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();

        let filename = parts
            .headers
            .get("x-filename")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .or_else(|| extract_content_disposition_filename(&parts.headers))
            .or_else(|| extract_query_param(parts.uri.query(), "filename"))
            .unwrap_or_else(|| "upload.bin".to_string());

        let collected = body
            .collect()
            .await
            .map_err(|e| AppError::BadRequest(format!("Failed to read upload body: {}", e)).with_format(format))?;
        let bytes = collected.to_bytes();

        Ok(RawFileUpload(UploadedFile::new(
            "file",
            filename,
            content_type,
            bytes,
        )))
    }
}

/// JSON DTO for uploading a file encoded as Base64 via a JSON API or AI/MCP tool call.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Base64FileUpload {
    pub filename: String,
    #[serde(default = "default_octet_stream")]
    pub content_type: String,
    /// Base64-encoded file bytes (standard alphabet, optional `data:...;base64,` prefix stripped).
    pub data_base64: String,
    #[serde(default)]
    pub service_name: Option<String>,
}

fn default_octet_stream() -> String {
    "application/octet-stream".to_string()
}

impl Base64FileUpload {
    /// Decodes the Base64 payload into an [`UploadedFile`].
    pub fn into_uploaded_file(self) -> Result<UploadedFile, AppError> {
        let trimmed = self.data_base64.trim();
        let raw_b64 = match trimmed.split_once(";base64,") {
            Some((_, rest)) => rest,
            None => trimmed,
        };
        let decoded = BASE64_STANDARD.decode(raw_b64).map_err(|e| {
            AppError::BadRequest(format!("Invalid base64 file payload: {}", e))
        })?;
        Ok(UploadedFile::new(
            "file",
            self.filename,
            self.content_type,
            Bytes::from(decoded),
        ))
    }
}

fn extract_content_disposition_filename(headers: &axum::http::HeaderMap) -> Option<String> {
    let raw = headers
        .get(header::CONTENT_DISPOSITION)?
        .to_str()
        .ok()?;
    for part in raw.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed
            .strip_prefix("filename=")
            .or_else(|| trimmed.strip_prefix("FILENAME="))
        {
            let unquoted = val.trim().trim_matches('"');
            if !unquoted.is_empty() {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

fn extract_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(
                    url::form_urlencoded::parse(v.as_bytes())
                        .next()
                        .map(|(decoded, _)| decoded.into_owned())
                        .unwrap_or_else(|| v.to_string()),
                );
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_policy_validates_size_mime_and_extension() {
        let file = UploadedFile::new(
            "avatar",
            "../../photo.PNG",
            "image/png; charset=binary",
            Bytes::from(vec![0u8; 256]),
        );
        assert_eq!(file.filename, "photo.PNG");
        assert_eq!(file.byte_size(), 256);

        let ok_policy = UploadPolicy::new()
            .max_bytes(1024)
            .allow_content_types(["image/*"])
            .allow_extensions(["png", "jpg"]);
        assert!(file.validate(&ok_policy).is_ok());

        let bad_size = UploadPolicy::new().max_bytes(100);
        assert!(matches!(file.validate(&bad_size), Err(AppError::Validation(_))));

        let bad_mime = UploadPolicy::new().allow_content_types(["application/pdf"]);
        assert!(matches!(file.validate(&bad_mime), Err(AppError::Validation(_))));

        let bad_ext = UploadPolicy::new().allow_extensions(["pdf"]);
        assert!(matches!(file.validate(&bad_ext), Err(AppError::Validation(_))));
    }

    #[test]
    fn base64_upload_decodes_plain_and_data_uri() {
        let plain = Base64FileUpload {
            filename: "hello.txt".to_string(),
            content_type: "text/plain".to_string(),
            data_base64: "aGVsbG8=".to_string(),
            service_name: None,
        };
        let f1 = plain.into_uploaded_file().unwrap();
        assert_eq!(f1.bytes.as_ref(), b"hello");

        let data_uri = Base64FileUpload {
            filename: "hello.txt".to_string(),
            content_type: "text/plain".to_string(),
            data_base64: "data:text/plain;base64,aGVsbG8=".to_string(),
            service_name: None,
        };
        let f2 = data_uri.into_uploaded_file().unwrap();
        assert_eq!(f2.bytes.as_ref(), b"hello");
    }
}
