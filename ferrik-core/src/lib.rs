//! Core runtime for the Ferrik web framework.
//!
//! Provides the triple-response engine (`ActionResponse<T>`), AI discovery protocol,
//! multi-database SeaORM helpers, unified error handling, and the `testing` harness.

pub mod auth;
pub mod cache;
pub mod config;
pub mod db;
pub mod discovery;
pub mod error;
pub mod extract;
pub mod mcp;
pub mod response;
pub mod security;
pub mod storage;
pub mod testing;

/// Framework version string.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Re-exports of commonly used crates and Ferrik primitives.
pub mod prelude {
    pub use crate::auth::{
        agent_key_prefix, build_session_set_cookie, clear_session_set_cookie, constant_time_eq,
        generate_agent_key, hash_agent_key, hmac_sha256, issue_agent_access_token,
        issue_session_cookie_value, parse_scopes, resolve_agent_credential,
        verify_agent_access_token, verify_session_cookie_value, AgentKeyStore, AgentPrincipal,
        AgentTokenClaims, AuthActor, EmptyAgentKeyStore, HasAgentKeyStore, OAuthTokenRequest,
        OAuthTokenResponse, SessionClaims, UserSession, AGENT_KEY_PREFIX, AGENT_TOKEN_PREFIX,
        DEFAULT_OAUTH_TOKEN_TTL_SECS, DEFAULT_SESSION_TTL_SECS, SESSION_COOKIE_NAME,
    };
    pub use crate::cache::{
        CacheAdapter, CacheOptions, CacheStore, HasCache, MemcachedAdapter, MemoryStore,
        RedisAdapter,
    };
    pub use crate::config::{
        ephemeral_dev_secret, generate_secret_key, AppConfig, CacheAdapterConfig, CacheConfig,
        DatabaseConfig, LocalStorageConfig, MemcachedConfig, MemoryStoreConfig, RedisConfig,
        S3StorageConfig, StorageAdapterConfig, StorageConfig,
    };
    pub use crate::db;
    pub use crate::discovery::{
        discovery_link_header, discovery_router, AgentEndpoint, AgentManifest,
    };
    pub use crate::error::{format_errors_middleware, AppError, FormattedError};
    pub use crate::extract::{
        deserialize_bool_from_anything, deserialize_datetime_from_anything,
        validation_errors_to_vec, ActionInput,
    };
    pub use crate::mcp::{mcp_router, mount_mcp, McpServer};
    pub use crate::response::{ActionAffordance, ActionResponse, Format, ResponseFormat};
    pub use crate::security::{
        csrf_middleware, extract_cookie, generate_csrf_nonce, inject_csrf_hidden_inputs,
        rate_limit_middleware, request_timeout_middleware, security_headers_middleware,
        sign_csrf_token, verify_csrf_token, CsrfConfig, CsrfToken, RateLimiter, TimeoutConfig,
        CSRF_COOKIE_NAME, CSRF_FIELD_NAME, CSRF_HEADER_NAME, DEFAULT_ZERO_JS_CSP,
    };
    pub use crate::storage::{
        storage_router, Base64FileUpload, BlobSummary, DirectUploadResponse, HasStorage,
        LocalStorageAdapter, MultipartForm, ObjectMetadata, RawFileUpload, S3StorageAdapter,
        SignedUpload, SignedUrl, StorageAdapter, StorageService, StorageStore, StoredObject,
        UploadPolicy, UploadedFile,
    };
    pub use askama::Template;
    pub use async_trait::async_trait;
    pub use axum::http::StatusCode;
    pub use axum::response::IntoResponse;
    pub use axum::routing::{delete, get, post, put};
    pub use axum::Router;
    pub use schemars::JsonSchema;
    pub use serde::{Deserialize, Serialize};
    pub use validator::Validate;
}

pub use askama;
pub use async_trait;
pub use axum;
pub use bytes;
pub use chrono;
pub use rust_decimal;
pub use schemars;
pub use sea_orm;
pub use serde;
pub use serde_json;
pub use tokio;
pub use tower;
pub use tower_http;
pub use tracing;
pub use tracing_subscriber;
pub use validator;
