//! Lightweight Amazon S3 & S3-compatible storage adapter (`S3StorageAdapter`)
//! using AWS Signature Version 4 (SigV4) over `reqwest`.
//!
//! Compatible with AWS S3, MinIO, Cloudflare R2, DigitalOcean Spaces, and LocalStack
//! without pulling in heavy SDK dependencies.

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use reqwest::{Client, Method, StatusCode};
use std::collections::BTreeMap;
use std::time::Duration;
use url::Url;

use crate::auth::hmac_sha256;
use crate::config::S3StorageConfig;
use crate::error::AppError;
use crate::storage::{
    sha256_base64, sha256_hex, validate_blob_key, ObjectMetadata, SignedUpload, SignedUrl,
    StorageAdapter, StoredObject,
};

const MAX_PRESIGN_EXPIRES_SECS: u64 = 7 * 24 * 60 * 60; // AWS SigV4 max: 7 days

struct SignRequestParams<'a> {
    method: &'a str,
    canonical_uri: &'a str,
    query: &'a [(String, String)],
    host: &'a str,
    extra_headers: &'a BTreeMap<String, String>,
    payload_hash: &'a str,
    now: DateTime<Utc>,
}

/// Amazon S3 and S3-compatible [`StorageAdapter`] implementation.
#[derive(Debug, Clone)]
pub struct S3StorageAdapter {
    config: S3StorageConfig,
    client: Client,
    use_path_style: bool,
}

impl S3StorageAdapter {
    /// Creates a new [`S3StorageAdapter`] from [`S3StorageConfig`].
    pub fn new(config: S3StorageConfig) -> Result<Self, AppError> {
        if config.bucket.trim().is_empty() {
            return Err(AppError::Config(
                "S3 storage adapter requires a non-empty 'bucket'".to_string(),
            ));
        }
        if config.region.trim().is_empty() {
            return Err(AppError::Config(
                "S3 storage adapter requires a non-empty 'region'".to_string(),
            ));
        }
        let client = Client::builder()
            .build()
            .map_err(|e| AppError::Config(format!("Failed to initialize S3 HTTP client: {}", e)))?;
        let use_path_style = config.force_path_style || config.endpoint.is_some();

        Ok(Self {
            config,
            client,
            use_path_style,
        })
    }

    fn require_credentials(&self) -> Result<(&str, &str), AppError> {
        if self.config.access_key_id.is_empty() || self.config.secret_access_key.is_empty() {
            return Err(AppError::Config(
                "S3 storage adapter is missing credentials (set access_key_id/secret_access_key or AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY)".to_string(),
            ));
        }
        Ok((&self.config.access_key_id, &self.config.secret_access_key))
    }

    fn object_key(&self, key: &str) -> Result<String, AppError> {
        validate_blob_key(key)?;
        match &self.config.prefix {
            Some(prefix) if !prefix.trim_matches('/').is_empty() => {
                Ok(format!("{}/{}", prefix.trim_matches('/'), key))
            }
            _ => Ok(key.to_string()),
        }
    }

    /// Resolves `(base_origin, host_header, canonical_uri)` for `object_key`.
    fn resolve_target(&self, object_key: &str) -> Result<(String, String, String), AppError> {
        let encoded_key = encode_uri_path(object_key);
        let encoded_bucket = aws_percent_encode(&self.config.bucket);

        if let Some(endpoint) = &self.config.endpoint {
            let trimmed = endpoint.trim().trim_end_matches('/');
            let parsed = Url::parse(trimmed).map_err(|e| {
                AppError::Config(format!("Invalid S3 endpoint URL '{}': {}", endpoint, e))
            })?;
            let host = match parsed.port() {
                Some(port) => format!("{}:{}", parsed.host_str().unwrap_or(""), port),
                None => parsed.host_str().unwrap_or("").to_string(),
            };
            let base_path = parsed.path().trim_end_matches('/');
            let origin = format!("{}://{}", parsed.scheme(), host);
            let uri = if self.use_path_style {
                format!("{}/{}/{}", base_path, encoded_bucket, encoded_key)
            } else {
                format!("{}/{}", base_path, encoded_key)
            };
            let canonical_uri = if uri.starts_with('/') {
                uri
            } else {
                format!("/{}", uri)
            };
            Ok((origin, host, canonical_uri))
        } else if self.use_path_style {
            let host = format!("s3.{}.amazonaws.com", self.config.region);
            let origin = format!("https://{}", host);
            let canonical_uri = format!("/{}/{}", encoded_bucket, encoded_key);
            Ok((origin, host, canonical_uri))
        } else {
            let host = format!(
                "{}.s3.{}.amazonaws.com",
                self.config.bucket, self.config.region
            );
            let origin = format!("https://{}", host);
            let canonical_uri = format!("/{}", encoded_key);
            Ok((origin, host, canonical_uri))
        }
    }

    /// Builds signed SigV4 headers for an S3 HTTP request.
    fn sign_request_headers(
        &self,
        params: &SignRequestParams<'_>,
    ) -> Result<BTreeMap<String, String>, AppError> {
        let (access_key, secret_key) = self.require_credentials()?;
        let amz_date = params.now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = params.now.format("%Y%m%d").to_string();
        let credential_scope = format!("{}/{}/s3/aws4_request", date_stamp, self.config.region);

        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        headers.insert("host".to_string(), params.host.to_string());
        headers.insert(
            "x-amz-content-sha256".to_string(),
            params.payload_hash.to_string(),
        );
        headers.insert("x-amz-date".to_string(), amz_date.clone());
        if let Some(token) = &self.config.session_token {
            headers.insert("x-amz-security-token".to_string(), token.clone());
        }
        for (k, v) in params.extra_headers {
            headers.insert(k.to_ascii_lowercase(), v.trim().to_string());
        }

        let canonical_query = build_canonical_query(params.query);
        let (canonical_headers, signed_headers) = build_canonical_headers(&headers);

        let canonical_request = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            params.method,
            params.canonical_uri,
            canonical_query,
            canonical_headers,
            signed_headers,
            params.payload_hash
        );

        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{}\n{}\n{}",
            amz_date,
            credential_scope,
            sha256_hex(canonical_request.as_bytes())
        );

        let signing_key = derive_signing_key(secret_key, &date_stamp, &self.config.region, "s3");
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()));

        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
            access_key, credential_scope, signed_headers, signature
        );

        headers.insert("authorization".to_string(), authorization);
        Ok(headers)
    }

    /// Builds a SigV4 presigned URL for `GET` or `PUT`.
    fn presign_url(
        &self,
        method: &str,
        object_key: &str,
        extra_query: Vec<(String, String)>,
        signed_extra_headers: &BTreeMap<String, String>,
        expires_in: Duration,
        now: DateTime<Utc>,
    ) -> Result<(String, DateTime<Utc>), AppError> {
        let (access_key, secret_key) = self.require_credentials()?;
        let expires_secs = expires_in.as_secs().clamp(1, MAX_PRESIGN_EXPIRES_SECS);
        let expires_at = now + chrono::Duration::seconds(expires_secs as i64);

        let (origin, host, canonical_uri) = self.resolve_target(object_key)?;
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let credential_scope = format!("{}/{}/s3/aws4_request", date_stamp, self.config.region);
        let credential = format!("{}/{}", access_key, credential_scope);

        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        headers.insert("host".to_string(), host);
        for (k, v) in signed_extra_headers {
            headers.insert(k.to_ascii_lowercase(), v.trim().to_string());
        }
        let (canonical_headers, signed_headers) = build_canonical_headers(&headers);

        let mut query = extra_query;
        query.push(("X-Amz-Algorithm".to_string(), "AWS4-HMAC-SHA256".to_string()));
        query.push(("X-Amz-Credential".to_string(), credential));
        query.push(("X-Amz-Date".to_string(), amz_date.clone()));
        query.push(("X-Amz-Expires".to_string(), expires_secs.to_string()));
        query.push(("X-Amz-SignedHeaders".to_string(), signed_headers.clone()));
        if let Some(token) = &self.config.session_token {
            query.push(("X-Amz-Security-Token".to_string(), token.clone()));
        }

        let canonical_query = build_canonical_query(&query);
        let canonical_request = format!(
            "{}\n{}\n{}\n{}\n{}\nUNSIGNED-PAYLOAD",
            method, canonical_uri, canonical_query, canonical_headers, signed_headers
        );

        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{}\n{}\n{}",
            amz_date,
            credential_scope,
            sha256_hex(canonical_request.as_bytes())
        );

        let signing_key = derive_signing_key(secret_key, &date_stamp, &self.config.region, "s3");
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()));

        let full_url = format!(
            "{}{}?{}&X-Amz-Signature={}",
            origin, canonical_uri, canonical_query, signature
        );
        Ok((full_url, expires_at))
    }

    async fn send_signed(
        &self,
        method: Method,
        object_key: &str,
        extra_headers: BTreeMap<String, String>,
        body: Bytes,
    ) -> Result<reqwest::Response, AppError> {
        let (origin, host, canonical_uri) = self.resolve_target(object_key)?;
        let payload_hash = sha256_hex(&body);
        let signed = self.sign_request_headers(&SignRequestParams {
            method: method.as_str(),
            canonical_uri: &canonical_uri,
            query: &[],
            host: &host,
            extra_headers: &extra_headers,
            payload_hash: &payload_hash,
            now: Utc::now(),
        })?;

        let url = format!("{}{}", origin, canonical_uri);
        let mut req = self.client.request(method, &url);
        for (k, v) in signed {
            if k != "host" {
                req = req.header(&k, &v);
            }
        }
        if !body.is_empty() {
            req = req.body(body);
        }

        req.send()
            .await
            .map_err(|e| AppError::Internal(format!("S3 HTTP request failed: {}", e)))
    }
}

#[async_trait]
impl StorageAdapter for S3StorageAdapter {
    fn adapter_type(&self) -> &'static str {
        "s3"
    }

    async fn put(
        &self,
        key: &str,
        data: Bytes,
        content_type: &str,
    ) -> Result<ObjectMetadata, AppError> {
        let object_key = self.object_key(key)?;
        let byte_size = data.len() as u64;
        let checksum = sha256_base64(&data);

        let mut extra = BTreeMap::new();
        extra.insert("content-type".to_string(), content_type.to_string());

        let resp = self
            .send_signed(Method::PUT, &object_key, extra, data)
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "S3 PUT '{}' failed with {}: {}",
                object_key, status, err_body
            )));
        }

        Ok(ObjectMetadata {
            key: key.to_string(),
            byte_size,
            content_type: Some(content_type.to_string()),
            checksum: Some(checksum),
        })
    }

    async fn get(&self, key: &str) -> Result<StoredObject, AppError> {
        let object_key = self.object_key(key)?;
        let resp = self
            .send_signed(Method::GET, &object_key, BTreeMap::new(), Bytes::new())
            .await?;

        if resp.status() == StatusCode::NOT_FOUND {
            return Err(AppError::NotFound(format!("Storage object '{}'", key)));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "S3 GET '{}' failed with {}: {}",
                object_key, status, err_body
            )));
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let data = resp
            .bytes()
            .await
            .map_err(|e| AppError::Internal(format!("Failed to read S3 body: {}", e)))?;
        let byte_size = data.len() as u64;
        let checksum = sha256_base64(&data);

        Ok(StoredObject {
            data,
            metadata: ObjectMetadata {
                key: key.to_string(),
                byte_size,
                content_type,
                checksum: Some(checksum),
            },
        })
    }

    async fn delete(&self, key: &str) -> Result<(), AppError> {
        let object_key = self.object_key(key)?;
        let resp = self
            .send_signed(Method::DELETE, &object_key, BTreeMap::new(), Bytes::new())
            .await?;

        if resp.status() == StatusCode::NOT_FOUND || resp.status().is_success() {
            return Ok(());
        }
        let status = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        Err(AppError::Internal(format!(
            "S3 DELETE '{}' failed with {}: {}",
            object_key, status, err_body
        )))
    }

    async fn exists(&self, key: &str) -> Result<bool, AppError> {
        match self.head(key).await {
            Ok(_) => Ok(true),
            Err(AppError::NotFound(_)) => Ok(false),
            Err(err) => Err(err),
        }
    }

    async fn head(&self, key: &str) -> Result<ObjectMetadata, AppError> {
        let object_key = self.object_key(key)?;
        let resp = self
            .send_signed(Method::HEAD, &object_key, BTreeMap::new(), Bytes::new())
            .await?;

        if resp.status() == StatusCode::NOT_FOUND {
            return Err(AppError::NotFound(format!("Storage object '{}'", key)));
        }
        if !resp.status().is_success() {
            return Err(AppError::Internal(format!(
                "S3 HEAD '{}' failed with {}",
                object_key,
                resp.status()
            )));
        }

        let byte_size = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim_matches('"').to_string());

        Ok(ObjectMetadata {
            key: key.to_string(),
            byte_size,
            content_type,
            checksum: etag,
        })
    }

    async fn signed_download_url(
        &self,
        key: &str,
        filename: Option<&str>,
        content_type: Option<&str>,
        expires_in: Duration,
    ) -> Result<SignedUrl, AppError> {
        let object_key = self.object_key(key)?;
        let mut extra_query = Vec::new();
        if let Some(name) = filename {
            let safe = crate::storage::sanitize_filename(name);
            extra_query.push((
                "response-content-disposition".to_string(),
                format!("inline; filename=\"{}\"", safe),
            ));
        }
        if let Some(ct) = content_type {
            extra_query.push(("response-content-type".to_string(), ct.to_string()));
        }

        let (url, expires_at) = self.presign_url(
            "GET",
            &object_key,
            extra_query,
            &BTreeMap::new(),
            expires_in,
            Utc::now(),
        )?;
        Ok(SignedUrl { url, expires_at })
    }

    async fn signed_upload_url(
        &self,
        key: &str,
        content_type: &str,
        content_length: Option<u64>,
        _checksum_sha256: Option<&str>,
        expires_in: Duration,
    ) -> Result<SignedUpload, AppError> {
        let object_key = self.object_key(key)?;
        let mut signed_headers = BTreeMap::new();
        signed_headers.insert("content-type".to_string(), content_type.to_string());

        let (url, expires_at) = self.presign_url(
            "PUT",
            &object_key,
            Vec::new(),
            &signed_headers,
            expires_in,
            Utc::now(),
        )?;

        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".to_string(), content_type.to_string());
        if let Some(len) = content_length {
            headers.insert("Content-Length".to_string(), len.to_string());
        }

        Ok(SignedUpload {
            url,
            method: "PUT".to_string(),
            headers,
            expires_at,
        })
    }
}

fn derive_signing_key(secret: &str, date_stamp: &str, region: &str, service: &str) -> [u8; 32] {
    let k_secret = format!("AWS4{}", secret);
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

fn build_canonical_headers(headers: &BTreeMap<String, String>) -> (String, String) {
    let mut canonical = String::new();
    let mut signed = Vec::with_capacity(headers.len());
    for (k, v) in headers {
        let lower_k = k.to_ascii_lowercase();
        let normalized_v = v.split_whitespace().collect::<Vec<_>>().join(" ");
        canonical.push_str(&lower_k);
        canonical.push(':');
        canonical.push_str(&normalized_v);
        canonical.push('\n');
        signed.push(lower_k);
    }
    (canonical, signed.join(";"))
}

fn build_canonical_query(query: &[(String, String)]) -> String {
    let mut encoded: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (aws_percent_encode(k), aws_percent_encode(v)))
        .collect();
    encoded.sort();
    encoded
        .into_iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join("&")
}

fn encode_uri_path(path: &str) -> String {
    path.split('/')
        .map(aws_percent_encode)
        .collect::<Vec<_>>()
        .join("/")
}

/// AWS SigV4 RFC 3986 percent-encoding (unreserved: `A-Z a-z 0-9 - _ . ~`).
fn aws_percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes as AxumBytes;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode as AxumStatus};
    use axum::response::IntoResponse;
    use axum::routing::any;
    use axum::Router;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    #[test]
    fn generates_valid_sigv4_headers_and_presigned_urls() {
        let adapter = S3StorageAdapter::new(S3StorageConfig {
            bucket: "my-bucket".to_string(),
            region: "us-east-1".to_string(),
            endpoint: None,
            force_path_style: false,
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
            session_token: None,
            prefix: Some("uploads".to_string()),
        })
        .unwrap();

        let fixed_time = DateTime::parse_from_rfc3339("2026-01-15T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let obj_key = adapter.object_key("file123.txt").unwrap();
        assert_eq!(obj_key, "uploads/file123.txt");

        let (origin, host, uri) = adapter.resolve_target(&obj_key).unwrap();
        assert_eq!(origin, "https://my-bucket.s3.us-east-1.amazonaws.com");
        assert_eq!(host, "my-bucket.s3.us-east-1.amazonaws.com");
        assert_eq!(uri, "/uploads/file123.txt");

        let empty_headers = BTreeMap::new();
        let payload_hash = sha256_hex(b"");
        let headers = adapter
            .sign_request_headers(&SignRequestParams {
                method: "GET",
                canonical_uri: &uri,
                query: &[],
                host: &host,
                extra_headers: &empty_headers,
                payload_hash: &payload_hash,
                now: fixed_time,
            })
            .unwrap();
        let auth = headers.get("authorization").unwrap();
        assert!(auth.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20260115/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="
        ));

        let (presigned, _) = adapter
            .presign_url(
                "GET",
                &obj_key,
                vec![(
                    "response-content-disposition".to_string(),
                    "inline; filename=\"report.pdf\"".to_string(),
                )],
                &BTreeMap::new(),
                Duration::from_secs(300),
                fixed_time,
            )
            .unwrap();
        assert!(presigned.starts_with("https://my-bucket.s3.us-east-1.amazonaws.com/uploads/file123.txt?"));
        assert!(presigned.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(presigned.contains("X-Amz-Expires=300"));
        assert!(presigned.contains("X-Amz-Signature="));
    }

    #[tokio::test]
    async fn s3_adapter_roundtrip_against_mock_s3_endpoint() {
        type Store = Arc<Mutex<HashMap<String, (Vec<u8>, String)>>>;
        let store: Store = Arc::new(Mutex::new(HashMap::new()));

        async fn mock_s3(
            State(store): State<Store>,
            Path((bucket, key)): Path<(String, String)>,
            method: axum::http::Method,
            headers: HeaderMap,
            body: AxumBytes,
        ) -> impl IntoResponse {
            let full_key = format!("{}/{}", bucket, key);
            // Verify SigV4 auth header is present on direct requests
            assert!(
                headers.contains_key("authorization"),
                "Expected SigV4 Authorization header"
            );

            match method {
                axum::http::Method::PUT => {
                    let ct = headers
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("application/octet-stream")
                        .to_string();
                    store
                        .lock()
                        .unwrap()
                        .insert(full_key, (body.to_vec(), ct));
                    AxumStatus::OK.into_response()
                }
                axum::http::Method::GET => {
                    if let Some((data, ct)) = store.lock().unwrap().get(&full_key).cloned() {
                        (
                            AxumStatus::OK,
                            [(axum::http::header::CONTENT_TYPE, ct)],
                            data,
                        )
                            .into_response()
                    } else {
                        AxumStatus::NOT_FOUND.into_response()
                    }
                }
                axum::http::Method::HEAD => {
                    if let Some((data, ct)) = store.lock().unwrap().get(&full_key).cloned() {
                        (
                            AxumStatus::OK,
                            [
                                (axum::http::header::CONTENT_TYPE, ct),
                                (
                                    axum::http::header::CONTENT_LENGTH,
                                    data.len().to_string(),
                                ),
                            ],
                        )
                            .into_response()
                    } else {
                        AxumStatus::NOT_FOUND.into_response()
                    }
                }
                axum::http::Method::DELETE => {
                    store.lock().unwrap().remove(&full_key);
                    AxumStatus::NO_CONTENT.into_response()
                }
                _ => AxumStatus::METHOD_NOT_ALLOWED.into_response(),
            }
        }

        let app = Router::new()
            .route("/{bucket}/{*key}", any(mock_s3))
            .with_state(store);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let adapter = S3StorageAdapter::new(S3StorageConfig {
            bucket: "ferrik-test".to_string(),
            region: "us-east-1".to_string(),
            endpoint: Some(format!("http://{}", addr)),
            force_path_style: true,
            access_key_id: "minioadmin".to_string(),
            secret_access_key: "minioadmin".to_string(),
            session_token: None,
            prefix: Some("blobs".to_string()),
        })
        .unwrap();

        assert!(!adapter.exists("doc1").await.unwrap());

        let meta = adapter
            .put("doc1", Bytes::from_static(b"s3 payload"), "text/plain")
            .await
            .unwrap();
        assert_eq!(meta.byte_size, 10);
        assert!(adapter.exists("doc1").await.unwrap());

        let head = adapter.head("doc1").await.unwrap();
        assert_eq!(head.byte_size, 10);
        assert_eq!(head.content_type.as_deref(), Some("text/plain"));

        let obj = adapter.get("doc1").await.unwrap();
        assert_eq!(obj.data.as_ref(), b"s3 payload");

        let upload = adapter
            .signed_upload_url("doc2", "image/png", Some(128), None, Duration::from_secs(120))
            .await
            .unwrap();
        assert_eq!(upload.method, "PUT");
        assert!(upload.url.contains("X-Amz-Signature="));

        adapter.delete("doc1").await.unwrap();
        assert!(!adapter.exists("doc1").await.unwrap());

        server.abort();
    }
}
