//! Agent-native authentication (`ferrik_ak_...` scoped API keys, HMAC-signed `ferrik_at_...`
//! ephemeral OAuth2 access tokens, and `AuthActor` extractor).

use async_trait::async_trait;
use axum::extract::FromRequestParts;
use axum::http::header;
use axum::http::request::Parts;
use chrono::Utc;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;

use crate::config::ephemeral_dev_secret;
use crate::error::{AppError, FormattedError};
use crate::response::Format;

/// Prefix for all long-lived Ferrik Agent API keys.
pub const AGENT_KEY_PREFIX: &str = "ferrik_ak_";

/// Prefix for short-lived HMAC-signed OAuth2 access tokens issued by `POST /ai/auth/token`.
pub const AGENT_TOKEN_PREFIX: &str = "ferrik_at_";

/// Default lifetime (in seconds) for OAuth2 access tokens issued by `POST /ai/auth/token`.
pub const DEFAULT_OAUTH_TOKEN_TTL_SECS: u64 = 3600;

/// Cookie name storing signed human [`UserSession`] state.
pub const SESSION_COOKIE_NAME: &str = "ferrik_session";

/// Default lifetime (in seconds) for signed human session cookies (7 days).
pub const DEFAULT_SESSION_TTL_SECS: u64 = 604_800;

/// Authenticated human user session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserSession {
    pub user_id: String,
    pub email: Option<String>,
}

/// Authenticated AI agent principal resolved from a scoped Agent API key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentPrincipal {
    pub agent_id: i32,
    pub name: String,
    pub scopes: Vec<String>,
}

impl AgentPrincipal {
    /// Checks whether this agent holds the requested scope (supports `*` and `<prefix>:*`).
    pub fn has_scope(&self, required: &str) -> bool {
        if self.scopes.iter().any(|s| s == "*" || s == required) {
            return true;
        }
        if let Some((prefix, _)) = required.split_once(':') {
            let wildcard = format!("{}:*", prefix);
            if self.scopes.iter().any(|s| s == &wildcard) {
                return true;
            }
        }
        false
    }
}

/// Unified controller extractor representing either a human user or an AI agent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum AuthActor {
    Human(UserSession),
    Agent(AgentPrincipal),
}

impl AuthActor {
    /// Ensures the authenticated actor has the required scope.
    ///
    /// Human sessions are authorized by default; AI agents must hold `scope`.
    pub fn require_scope(&self, scope: &str) -> Result<(), AppError> {
        match self {
            AuthActor::Human(_) => Ok(()),
            AuthActor::Agent(agent) => {
                if agent.has_scope(scope) {
                    Ok(())
                } else {
                    Err(AppError::Forbidden(format!(
                        "Agent '{}' is missing required scope '{}'",
                        agent.name, scope
                    )))
                }
            }
        }
    }
}

/// Generates a new cryptographically random Agent API key (`ferrik_ak_...`) and its SHA-256 hex digest.
pub fn generate_agent_key() -> (String, String) {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    let raw_key = format!("{}{}", AGENT_KEY_PREFIX, hex::encode(bytes));
    let key_hash = hash_agent_key(&raw_key);
    (raw_key, key_hash)
}

/// Extracts a non-secret display prefix (e.g. `ferrik_ak_a1b2c3d4`) from a raw Agent API key
/// for safe storage and audit logging.
pub fn agent_key_prefix(raw_key: &str) -> String {
    let max_len = AGENT_KEY_PREFIX.len() + 8;
    raw_key.chars().take(max_len).collect()
}

/// Computes the deterministic SHA-256 hex digest of a raw Agent API key.
pub fn hash_agent_key(raw_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw_key.as_bytes());
    hex::encode(hasher.finalize())
}

/// Compares two byte slices in constant time when their lengths match.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

/// Computes RFC 2104 HMAC-SHA256 over `message` using `secret`.
pub fn hmac_sha256(secret: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if secret.len() > BLOCK_SIZE {
        let digest = Sha256::digest(secret);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

/// Signed claims embedded in an ephemeral `ferrik_at_...` access token.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentTokenClaims {
    pub sub: i32,
    pub name: String,
    pub scopes: Vec<String>,
    pub iat: i64,
    pub exp: i64,
}

/// Issues a short-lived HMAC-SHA256 signed access token (`ferrik_at_<payload_hex>.<sig_hex>`).
pub fn issue_agent_access_token(
    principal: &AgentPrincipal,
    secret_key: &str,
    ttl_secs: u64,
) -> Result<String, AppError> {
    if secret_key.is_empty() {
        return Err(AppError::Config(
            "Cannot issue access token with empty secret_key".to_string(),
        ));
    }
    let now = Utc::now().timestamp();
    let exp = now.saturating_add(i64::try_from(ttl_secs).unwrap_or(i64::MAX));
    let claims = AgentTokenClaims {
        sub: principal.agent_id,
        name: principal.name.clone(),
        scopes: principal.scopes.clone(),
        iat: now,
        exp,
    };
    let json_bytes = serde_json::to_vec(&claims)
        .map_err(|e| AppError::Internal(format!("Failed to serialize token claims: {}", e)))?;
    let payload_hex = hex::encode(json_bytes);
    let sig = hmac_sha256(secret_key.as_bytes(), payload_hex.as_bytes());
    Ok(format!(
        "{}{}.{}",
        AGENT_TOKEN_PREFIX,
        payload_hex,
        hex::encode(sig)
    ))
}

/// Verifies an ephemeral `ferrik_at_...` token's signature and expiration timestamp.
pub fn verify_agent_access_token(token: &str, secret_key: &str) -> Result<AgentPrincipal, AppError> {
    if secret_key.is_empty() {
        return Err(AppError::Unauthorized(
            "Invalid access token signature".to_string(),
        ));
    }
    let Some(rest) = token.strip_prefix(AGENT_TOKEN_PREFIX) else {
        return Err(AppError::Unauthorized("Malformed access token".to_string()));
    };
    let Some((payload_hex, sig_hex)) = rest.split_once('.') else {
        return Err(AppError::Unauthorized("Malformed access token".to_string()));
    };
    if payload_hex.is_empty() || sig_hex.len() != 64 {
        return Err(AppError::Unauthorized("Malformed access token".to_string()));
    }

    let expected_sig = hex::encode(hmac_sha256(secret_key.as_bytes(), payload_hex.as_bytes()));
    if !constant_time_eq(sig_hex.as_bytes(), expected_sig.as_bytes()) {
        return Err(AppError::Unauthorized(
            "Invalid access token signature".to_string(),
        ));
    }

    let payload_bytes = hex::decode(payload_hex)
        .map_err(|_| AppError::Unauthorized("Malformed access token payload".to_string()))?;
    let claims: AgentTokenClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| AppError::Unauthorized("Malformed access token claims".to_string()))?;

    if Utc::now().timestamp() >= claims.exp {
        return Err(AppError::Unauthorized("Access token has expired".to_string()));
    }

    Ok(AgentPrincipal {
        agent_id: claims.sub,
        name: claims.name,
        scopes: claims.scopes,
    })
}

/// Resolves a bearer credential (`ferrik_ak_...` API key or `ferrik_at_...` ephemeral access token)
/// against an [`AgentKeyStore`] and signing `secret_key`.
pub async fn resolve_agent_credential(
    raw_credential: &str,
    store: &dyn AgentKeyStore,
    secret_key: &str,
) -> Result<Option<AgentPrincipal>, AppError> {
    if raw_credential.starts_with(AGENT_TOKEN_PREFIX) {
        let principal = match verify_agent_access_token(raw_credential, secret_key) {
            Ok(p) => p,
            Err(AppError::Unauthorized(_)) => return Ok(None),
            Err(other) => return Err(other),
        };
        if !store.is_agent_active(principal.agent_id).await? {
            return Ok(None);
        }
        Ok(Some(principal))
    } else {
        let key_hash = hash_agent_key(raw_credential);
        store.resolve_by_hash(&key_hash).await
    }
}

/// Parses a comma- or whitespace-separated scope list into clean scope tokens.
pub fn parse_scopes(raw: &str) -> Vec<String> {
    raw.split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Extracts a raw Agent API key from `Authorization: Bearer ...` or `X-Agent-Key`.
pub fn extract_raw_api_key(headers: &axum::http::HeaderMap) -> Option<String> {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let mut parts = auth.trim().splitn(2, char::is_whitespace);
        if let (Some(scheme), Some(token)) = (parts.next(), parts.next()) {
            if scheme.eq_ignore_ascii_case("bearer") {
                let trimmed = token.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    if let Some(key) = headers.get("x-agent-key").and_then(|v| v.to_str().ok()) {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Signed claims embedded in a `ferrik_session` cookie.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionClaims {
    pub user_id: String,
    pub email: Option<String>,
    pub iat: i64,
    pub exp: i64,
}

/// Encodes and signs a [`UserSession`] cookie value (`<payload_hex>.<hmac_hex>`) with domain separation.
pub fn issue_session_cookie_value(
    session: &UserSession,
    secret_key: &str,
    ttl_secs: u64,
) -> Result<String, AppError> {
    if secret_key.is_empty() {
        return Err(AppError::Config(
            "Cannot issue session cookie with empty secret_key".to_string(),
        ));
    }
    let now = Utc::now().timestamp();
    let exp = now.saturating_add(i64::try_from(ttl_secs).unwrap_or(i64::MAX));
    let claims = SessionClaims {
        user_id: session.user_id.clone(),
        email: session.email.clone(),
        iat: now,
        exp,
    };
    let json_bytes = serde_json::to_vec(&claims)
        .map_err(|e| AppError::Internal(format!("Failed to serialize session claims: {}", e)))?;
    let payload_hex = hex::encode(json_bytes);
    let msg = format!("ferrik-session:{}", payload_hex);
    let sig = hmac_sha256(secret_key.as_bytes(), msg.as_bytes());
    Ok(format!("{}.{}", payload_hex, hex::encode(sig)))
}

/// Verifies a signed `ferrik_session` cookie value and returns the authenticated [`UserSession`].
pub fn verify_session_cookie_value(
    cookie_val: &str,
    secret_key: &str,
) -> Result<UserSession, AppError> {
    if secret_key.is_empty() {
        return Err(AppError::Unauthorized("Invalid session cookie".to_string()));
    }
    let Some((payload_hex, sig_hex)) = cookie_val.trim().split_once('.') else {
        return Err(AppError::Unauthorized(
            "Malformed session cookie".to_string(),
        ));
    };
    if payload_hex.is_empty() || sig_hex.len() != 64 {
        return Err(AppError::Unauthorized(
            "Malformed session cookie".to_string(),
        ));
    }
    let msg = format!("ferrik-session:{}", payload_hex);
    let expected_sig = hex::encode(hmac_sha256(secret_key.as_bytes(), msg.as_bytes()));
    if !constant_time_eq(sig_hex.as_bytes(), expected_sig.as_bytes()) {
        return Err(AppError::Unauthorized(
            "Invalid session cookie signature".to_string(),
        ));
    }
    let payload_bytes = hex::decode(payload_hex)
        .map_err(|_| AppError::Unauthorized("Malformed session cookie payload".to_string()))?;
    let claims: SessionClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| AppError::Unauthorized("Malformed session cookie claims".to_string()))?;

    if Utc::now().timestamp() >= claims.exp {
        return Err(AppError::Unauthorized(
            "Session cookie has expired".to_string(),
        ));
    }

    Ok(UserSession {
        user_id: claims.user_id,
        email: claims.email,
    })
}

/// Formats a complete `Set-Cookie` header value for an authenticated [`UserSession`].
pub fn build_session_set_cookie(
    session: &UserSession,
    secret_key: &str,
    ttl_secs: u64,
    secure: bool,
) -> Result<String, AppError> {
    let val = issue_session_cookie_value(session, secret_key, ttl_secs)?;
    let mut header_val = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        SESSION_COOKIE_NAME, val, ttl_secs
    );
    if secure {
        header_val.push_str("; Secure");
    }
    Ok(header_val)
}

/// Returns a `Set-Cookie` header value that immediately clears `ferrik_session`.
pub fn clear_session_set_cookie() -> &'static str {
    "ferrik_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
}

/// Default no-op [`AgentKeyStore`] used before `ferrik generate agent_auth` is scaffolded,
/// allowing `AuthActor` to work immediately with human sessions while rejecting unknown API keys.
#[derive(Debug, Clone, Copy, Default)]
pub struct EmptyAgentKeyStore;

#[async_trait]
impl AgentKeyStore for EmptyAgentKeyStore {
    async fn resolve_by_hash(&self, _key_hash: &str) -> Result<Option<AgentPrincipal>, AppError> {
        Ok(None)
    }

    async fn is_agent_active(&self, _agent_id: i32) -> Result<bool, AppError> {
        Ok(false)
    }
}

/// Storage backend trait used by [`AuthActor`] to verify hashed Agent API keys.
#[async_trait]
pub trait AgentKeyStore: Send + Sync {
    async fn resolve_by_hash(&self, key_hash: &str) -> Result<Option<AgentPrincipal>, AppError>;

    /// Checks whether an agent key ID is still active (not revoked or expired).
    /// Used when validating short-lived `ferrik_at_...` access tokens.
    async fn is_agent_active(&self, _agent_id: i32) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// Implemented by application state structs that support [`AuthActor`] extraction.
pub trait HasAgentKeyStore {
    fn agent_key_store(&self) -> Arc<dyn AgentKeyStore>;

    /// Returns the secret key used to sign and verify ephemeral OAuth2 access tokens and human sessions.
    fn auth_secret_key(&self) -> &str {
        ephemeral_dev_secret()
    }
}

impl<S> FromRequestParts<S> for AuthActor
where
    S: HasAgentKeyStore + Send + Sync,
{
    type Rejection = FormattedError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let format = Format::negotiate(parts.uri.path(), &parts.headers);

        if let Some(raw_credential) = extract_raw_api_key(&parts.headers) {
            let store = state.agent_key_store();
            let principal =
                resolve_agent_credential(&raw_credential, store.as_ref(), state.auth_secret_key())
                    .await
                    .map_err(|e| e.with_format(format))?;

            return match principal {
                Some(agent) => Ok(AuthActor::Agent(agent)),
                None => Err(AppError::Unauthorized(
                    "Invalid, expired, or revoked Agent credentials".to_string(),
                )
                .with_format(format)),
            };
        }

        if let Some(session_cookie) =
            crate::security::extract_cookie(&parts.headers, SESSION_COOKIE_NAME)
        {
            let session = verify_session_cookie_value(&session_cookie, state.auth_secret_key())
                .map_err(|e| e.with_format(format))?;
            return Ok(AuthActor::Human(session));
        }

        Err(AppError::Unauthorized(
            "Authentication required (provide session cookie, Authorization: Bearer <token>, or X-Agent-Key)".to_string(),
        )
        .with_format(format))
    }
}

/// OAuth2 Client Credentials request body for `POST /ai/auth/token`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OAuthTokenRequest {
    pub grant_type: String,
    pub client_id: String,
    pub client_secret: String,
    #[serde(default)]
    pub scope: Option<String>,
}

/// OAuth2 Client Credentials response body from `POST /ai/auth/token`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OAuthTokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub scope: String,
    pub expires_in: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestApp;
    use axum::http::StatusCode;
    use axum::routing::get;
    use axum::{Json, Router};
    use std::collections::HashMap;

    #[derive(Clone)]
    struct InMemoryStore {
        keys: Arc<HashMap<String, AgentPrincipal>>,
    }

    #[async_trait]
    impl AgentKeyStore for InMemoryStore {
        async fn resolve_by_hash(
            &self,
            key_hash: &str,
        ) -> Result<Option<AgentPrincipal>, AppError> {
            Ok(self.keys.get(key_hash).cloned())
        }
    }

    impl HasAgentKeyStore for InMemoryStore {
        fn agent_key_store(&self) -> Arc<dyn AgentKeyStore> {
            Arc::new(self.clone())
        }
    }

    async fn protected(
        actor: AuthActor,
        Format(fmt): Format,
    ) -> Result<Json<AuthActor>, FormattedError> {
        actor
            .require_scope("posts:write")
            .map_err(|e| e.with_format(fmt))?;
        Ok(Json(actor))
    }

    #[test]
    fn generates_and_hashes_agent_keys_and_scopes() {
        let (raw, digest) = generate_agent_key();
        assert!(raw.starts_with(AGENT_KEY_PREFIX));
        assert_eq!(digest, hash_agent_key(&raw));
        assert_eq!(digest.len(), 64);

        let agent = AgentPrincipal {
            agent_id: 1,
            name: "bot".into(),
            scopes: parse_scopes("posts:read, tags:*"),
        };
        assert!(agent.has_scope("posts:read"));
        assert!(!agent.has_scope("posts:write"));
        assert!(agent.has_scope("tags:delete"));

        let human = AuthActor::Human(UserSession {
            user_id: "u1".into(),
            email: Some("dev@ferrik.dev".into()),
        });
        assert!(human.require_scope("anything:write").is_ok());
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_and_verifies_ephemeral_tokens() {
        // RFC 4231 Test Case 2
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex::encode(mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );

        // Key longer than 64-byte block size (RFC 4231 Test Case 6)
        let long_key = [0xaau8; 131];
        let mac_long = hmac_sha256(
            &long_key,
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert_eq!(
            hex::encode(mac_long),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );

        assert!(constant_time_eq(b"ferrik", b"ferrik"));
        assert!(!constant_time_eq(b"ferrik", b"ferril"));
        assert!(!constant_time_eq(b"ferrik", b"short"));

        let (raw_key, _) = generate_agent_key();
        let prefix = agent_key_prefix(&raw_key);
        assert!(prefix.starts_with(AGENT_KEY_PREFIX));
        assert_eq!(prefix.len(), AGENT_KEY_PREFIX.len() + 8);

        let principal = AgentPrincipal {
            agent_id: 7,
            name: "oauth-bot".into(),
            scopes: vec!["posts:read".into(), "posts:write".into()],
        };
        let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let token = issue_agent_access_token(&principal, secret, 3600).unwrap();
        assert!(token.starts_with(AGENT_TOKEN_PREFIX));

        let verified = verify_agent_access_token(&token, secret).unwrap();
        assert_eq!(verified, principal);

        // Wrong secret, tampered signature, malformed token, and expired token all fail
        assert!(verify_agent_access_token(&token, "wrong-secret").is_err());
        assert!(verify_agent_access_token(&format!("{}00", &token[..token.len() - 2]), secret).is_err());
        assert!(verify_agent_access_token("ferrik_at_notvalid", secret).is_err());
        assert!(issue_agent_access_token(&principal, "", 3600).is_err());

        let expired = issue_agent_access_token(&principal, secret, 0).unwrap();
        assert!(verify_agent_access_token(&expired, secret).is_err());

        // Human session cookies: round-trip, domain separation, expiration, and clear header
        let session = UserSession {
            user_id: "u_42".into(),
            email: Some("human@ferrik.dev".into()),
        };
        let cookie_val = issue_session_cookie_value(&session, secret, 3600).unwrap();
        let verified_session = verify_session_cookie_value(&cookie_val, secret).unwrap();
        assert_eq!(verified_session, session);

        let set_cookie = build_session_set_cookie(&session, secret, 3600, true).unwrap();
        assert!(set_cookie.contains("ferrik_session="));
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("Secure"));
        assert!(clear_session_set_cookie().contains("Max-Age=0"));

        // Tampered, expired, or cross-domain tokens must fail session verification
        assert!(verify_session_cookie_value(&cookie_val, "wrong-secret").is_err());
        assert!(verify_session_cookie_value(&token, secret).is_err());
        let expired_session = issue_session_cookie_value(&session, secret, 0).unwrap();
        assert!(verify_session_cookie_value(&expired_session, secret).is_err());
    }

    #[tokio::test]
    async fn enforces_401_403_and_200_with_auth_actor_extractor() {
        let (writer_key, writer_hash) = generate_agent_key();
        let (reader_key, reader_hash) = generate_agent_key();

        let mut map = HashMap::new();
        map.insert(
            writer_hash,
            AgentPrincipal {
                agent_id: 1,
                name: "writer-bot".into(),
                scopes: vec!["posts:write".into()],
            },
        );
        map.insert(
            reader_hash,
            AgentPrincipal {
                agent_id: 2,
                name: "reader-bot".into(),
                scopes: vec!["posts:read".into()],
            },
        );
        let store = InMemoryStore {
            keys: Arc::new(map),
        };

        let app = TestApp::spawn_with(move |_db| async move {
            Router::new()
                .route("/secret", get(protected))
                .with_state(store)
        })
        .await;

        // Missing key -> 401
        app.get_json("/secret")
            .await
            .assert_status(StatusCode::UNAUTHORIZED);

        // Wrong key -> 401
        app.as_agent(&[])
            .with_api_key("ferrik_ak_invalid")
            .get_ai("/secret")
            .await
            .assert_status(StatusCode::UNAUTHORIZED);

        // Valid key, missing scope -> 403
        app.as_agent(&["posts:read"])
            .with_api_key(&reader_key)
            .get_ai("/secret")
            .await
            .assert_status(StatusCode::FORBIDDEN);

        // Valid key with required scope -> 200
        app.as_agent(&["posts:write"])
            .with_api_key(&writer_key)
            .get_ai("/secret")
            .await
            .assert_ok()
            .assert_contains("writer-bot");

        // Signed human session cookie -> 200 via AuthActor::Human
        app.as_human("human-1")
            .with_email("human@ferrik.dev")
            .get_json("/secret")
            .await
            .assert_ok()
            .assert_contains("human-1");
    }
}
