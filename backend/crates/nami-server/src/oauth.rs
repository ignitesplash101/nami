//! Built-in OAuth 2.1 + PKCE (S256) + Dynamic Client Registration (RFC 7591)
//! Authorization Server for the embedded remote MCP endpoint (`/mcp`).
//!
//! Backed directly by nami's configured admin `PASSCODE` (zero external identity
//! provider required) and the document store (`oauth_clients`, `oauth_codes`) so
//! registrations and single-use authorization codes survive service
//! multi-instance scaling. Rotating `PASSCODE` immediately invalidates all
//! issued OAuth access and refresh tokens.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::{Extension, Query, State};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration, Utc};
use hmac::{Hmac, Mac};
use http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, LOCATION, PRAGMA, SET_COOKIE, WWW_AUTHENTICATE,
};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use nami_core::config::Config;
use nami_core::schemas::{OAuthAuthCodeRecord, OAuthClientRecord};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::context::RequestContext;
use crate::errors::{map_store_error, ApiError};
use crate::routes::extract_context;
use crate::security;
use crate::state::AppState;

type HmacSha256 = Hmac<Sha256>;

pub const OAUTH_SCOPE_ADMIN: &str = "nami:admin";
pub const ACCESS_TOKEN_TTL_SECS: i64 = 3_600; // 1 hour (renewed seamlessly via refresh_token)
pub const REFRESH_TOKEN_TTL_SECS: i64 = 2_592_000; // 30 days absolute session ceiling
pub const AUTH_CODE_TTL_SECS: i64 = 300; // 5 minutes
const CSRF_TTL_SECS: i64 = 600; // 10 minutes
const CSRF_COOKIE_NAME: &str = "nami_oauth_csrf";
/// How long someone has to finish approving a newly registered client.
const ABANDONED_CLIENT_MINUTES: i64 = 10;
const MAX_OAUTH_BODY_BYTES: usize = 16 * 1024;

const ACCESS_TOKEN_PREFIX: &str = "nami_oat_";
const REFRESH_TOKEN_PREFIX: &str = "nami_ort_";
const PURPOSE_ACCESS: &str = "nami.oauth.v1.access";
const PURPOSE_REFRESH: &str = "nami.oauth.v1.refresh";
const PURPOSE_CSRF: &str = "nami.oauth.v1.csrf";

const MAX_REDIRECT_URIS: usize = 10;
const MAX_REDIRECT_URI_LEN: usize = 512;
const MAX_CLIENT_NAME_CHARS: usize = 120;

const X_CONTENT_SECURITY_POLICY: HeaderName = HeaderName::from_static("content-security-policy");

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OAuthTokenClaims {
    sub: String,
    typ: String,
    client_id: String,
    aud: String,
    scope: String,
    iat: i64,
    exp: i64,
    /// Original authorization timestamp; caps absolute refresh session lifetime to 30 days.
    #[serde(default)]
    auth_time: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CsrfClaims {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    state: String,
    #[serde(default)]
    scope: String,
    resource: String,
    exp: i64,
}

/// Verified caller identity attached to authenticated `/mcp` requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpCaller {
    pub auth_method: &'static str,
    pub client_id: String,
    pub scope: String,
}

impl McpCaller {
    /// Returns true if the caller's granted OAuth scope satisfies `required_scope`
    /// (`nami:admin` acts as the backward-compatible superset).
    pub fn has_scope(&self, required_scope: &str) -> bool {
        nami_core::security::scope_grants(&self.scope, required_scope)
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(protected_resource_metadata).options(oauth_cors_preflight),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(protected_resource_metadata).options(oauth_cors_preflight),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp/compact",
            get(protected_resource_metadata).options(oauth_cors_preflight),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp/full",
            get(protected_resource_metadata).options(oauth_cors_preflight),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(authorization_server_metadata).options(oauth_cors_preflight),
        )
        .route(
            "/.well-known/oauth-authorization-server/mcp",
            get(authorization_server_metadata).options(oauth_cors_preflight),
        )
        .route(
            "/.well-known/openid-configuration",
            get(authorization_server_metadata).options(oauth_cors_preflight),
        )
        .route(
            "/.well-known/openid-configuration/mcp",
            get(authorization_server_metadata).options(oauth_cors_preflight),
        )
        .route(
            "/oauth/register",
            post(register_client)
                .options(oauth_cors_preflight)
                .layer(axum::extract::DefaultBodyLimit::max(MAX_OAUTH_BODY_BYTES)),
        )
        .route(
            "/oauth/authorize",
            get(authorize_get)
                .post(authorize_post)
                .layer(axum::extract::DefaultBodyLimit::max(MAX_OAUTH_BODY_BYTES)),
        )
        .route(
            "/oauth/token",
            post(token_endpoint)
                .options(oauth_cors_preflight)
                .layer(axum::extract::DefaultBodyLimit::max(MAX_OAUTH_BODY_BYTES)),
        )
        .route(
            "/oauth/revoke",
            post(revoke_endpoint)
                .options(oauth_cors_preflight)
                .layer(axum::extract::DefaultBodyLimit::max(MAX_OAUTH_BODY_BYTES)),
        )
}

/// Strictly validate an HTTP `Host` authority (`hostname[:port]` or `[ipv6][:port]`)
/// so untrusted header characters (`"`, `,`, `;`, `?`, `#`, `\`, whitespace) can never
/// inject into OAuth discovery URLs or `WWW-Authenticate` challenges.
fn is_valid_host_authority(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    let (host_part, port_part) = if let Some(rest) = host.strip_prefix('[') {
        let Some((v6, after)) = rest.split_once(']') else {
            return false;
        };
        if v6.is_empty()
            || !v6
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.'))
        {
            return false;
        }
        let port = match after {
            "" => None,
            s if s.starts_with(':') => Some(&s[1..]),
            _ => return false,
        };
        (v6, port)
    } else if let Some((h, p)) = host.rsplit_once(':') {
        if h.contains(':') {
            return false;
        }
        (h, Some(p))
    } else {
        (host, None)
    };

    if let Some(p) = port_part {
        if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if p.parse::<u16>().ok().filter(|&n| n > 0).is_none() {
            return false;
        }
    }

    if host.starts_with('[') {
        return true;
    }
    !host_part.is_empty()
        && !host_part.starts_with('.')
        && !host_part.ends_with('.')
        && !host_part.contains("..")
        && host_part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

/// Derive canonical public origin (`https://host`) from `PUBLIC_BASE_URL` or the validated
/// `Host` header + rightmost `X-Forwarded-Proto`. Untrusted `X-Forwarded-Host` is ignored
/// because the ingress proxy validates `Host` for routing while forwarding `X-Forwarded-Host`
/// untouched from arbitrary callers.
pub fn public_origin(config: &Config, headers: &HeaderMap) -> String {
    if let Some(ref configured) = config.public_base_url {
        let trimmed = configured.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.rsplit(',').next())
        .map(str::trim)
        .filter(|p| p.eq_ignore_ascii_case("http") || p.eq_ignore_ascii_case("https"))
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| {
            if config.environment.eq_ignore_ascii_case("prod") {
                "https".to_string()
            } else {
                "http".to_string()
            }
        });

    let host = headers
        .get(http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|h| is_valid_host_authority(h))
        .unwrap_or("localhost:8080");

    format!("{proto}://{host}")
}

/// Canonical RFC 8707 protected resource URI for the MCP endpoint.
pub fn mcp_resource_uri(config: &Config, headers: &HeaderMap) -> String {
    format!("{}/mcp", public_origin(config, headers))
}

/// Build an HTTP 401 response advertising RFC 9728 protected-resource metadata so
/// remote MCP clients initiate OAuth 2.1 discovery automatically.
pub fn mcp_unauthorized_response(config: &Config, headers: &HeaderMap, detail: &str) -> Response {
    let origin = public_origin(config, headers);
    let metadata_url = format!("{origin}/.well-known/oauth-protected-resource");
    let challenge = format!(
        "Bearer realm=\"nami-mcp\", resource_metadata=\"{metadata_url}\", scope=\"{OAUTH_SCOPE_ADMIN}\""
    );
    let mut resp = (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": "unauthorized",
            "detail": detail,
            "resource_metadata": metadata_url,
        })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&challenge) {
        resp.headers_mut().insert(WWW_AUTHENTICATE, val);
    }
    apply_open_cors(resp.headers_mut());
    resp
}

pub fn apply_open_cors(headers: &mut HeaderMap) {
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, DELETE, OPTIONS"),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Authorization, Content-Type, Accept, Mcp-Session-Id, Mcp-Protocol-Version, Last-Event-ID",
        ),
    );
}

async fn oauth_cors_preflight() -> Response {
    let mut resp = StatusCode::NO_CONTENT.into_response();
    apply_open_cors(resp.headers_mut());
    resp
}

fn derive_signing_key(passcode: &str, purpose: &str) -> Vec<u8> {
    let mut mac =
        HmacSha256::new_from_slice(passcode.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(purpose.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn sign_token<T: Serialize>(
    claims: &T,
    prefix: &str,
    passcode: &str,
    purpose: &str,
) -> std::result::Result<String, ApiError> {
    let payload_bytes = serde_json::to_vec(claims)
        .map_err(|e| ApiError::internal(format!("Failed to serialize token claims: {e}")))?;
    let encoded = URL_SAFE_NO_PAD.encode(&payload_bytes);
    let key = derive_signing_key(passcode, purpose);
    let mut mac = HmacSha256::new_from_slice(&key).expect("HMAC accepts keys of any length");
    mac.update(encoded.as_bytes());
    let sig = hex::encode(mac.finalize().into_bytes());
    Ok(format!("{prefix}{encoded}.{sig}"))
}

fn verify_signed_token<T: for<'de> Deserialize<'de>>(
    raw: &str,
    prefix: &str,
    passcode: &str,
    purpose: &str,
) -> Option<T> {
    let stripped = raw.strip_prefix(prefix)?;
    let (encoded, supplied_sig) = stripped.split_once('.')?;
    if encoded.is_empty() || supplied_sig.len() != 64 {
        return None;
    }
    let key = derive_signing_key(passcode, purpose);
    let mut mac = HmacSha256::new_from_slice(&key).expect("HMAC accepts keys of any length");
    mac.update(encoded.as_bytes());
    let expected_sig = hex::encode(mac.finalize().into_bytes());
    if !bool::from(supplied_sig.as_bytes().ct_eq(expected_sig.as_bytes())) {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn random_token(byte_len: usize) -> String {
    let mut buf = vec![0u8; byte_len];
    OsRng.fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

fn pkce_s256_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Extract `Authorization: Bearer <token>` header value.
pub fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let tok = token.trim();
    if tok.is_empty() {
        None
    } else {
        Some(tok.to_string())
    }
}

/// Verify an incoming `/mcp` Bearer token (OAuth 2.1 access token OR optional static `MCP_API_KEY`).
/// Enforces length-independent constant-time checks, non-empty RFC 8707 audience match,
/// non-revoked client verification against the store, and brute-force rate limiting on failures.
pub async fn authorize_mcp_request(
    state: &AppState,
    headers: &HeaderMap,
    ctx: Option<&RequestContext>,
) -> std::result::Result<McpCaller, Response> {
    let Some(token) = extract_bearer_token(headers) else {
        if let Some(c) = ctx {
            c.tag_access_mode("visitor");
        }
        return Err(mcp_unauthorized_response(
            &state.config,
            headers,
            "Bearer token required for MCP access.",
        ));
    };

    // 1. Optional static MCP API key for headless/CLI MCP clients (length-independent ct_eq).
    if let Some(ref api_key) = state.config.mcp_api_key {
        let expected = api_key.trim();
        if !expected.is_empty() && security::constant_time_secret_eq(&token, expected) {
            if let Some(c) = ctx {
                c.tag_access_mode("admin");
            }
            return Ok(McpCaller {
                auth_method: "api_key",
                client_id: "static_api_key".to_string(),
                scope: OAUTH_SCOPE_ADMIN.to_string(),
            });
        }
    }

    // 2. OAuth 2.1 HMAC-signed access token derived from configured admin PASSCODE.
    let Some(passcode) = state.passcode() else {
        if let Some(c) = ctx {
            c.tag_access_mode("visitor");
        }
        return Err(mcp_unauthorized_response(
            &state.config,
            headers,
            "Admin passcode is not configured on this server.",
        ));
    };

    let verify_with_rotation =
        |prefix: &str, purpose: &str, raw: &str| -> Option<OAuthTokenClaims> {
            verify_signed_token::<OAuthTokenClaims>(raw, prefix, &passcode, purpose).or_else(|| {
                if state.passcode_override.is_some() {
                    return None;
                }
                let prev = state
                    .config
                    .passcode_previous
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?;
                verify_signed_token::<OAuthTokenClaims>(raw, prefix, prev, purpose)
            })
        };

    let Some(claims) = verify_with_rotation(ACCESS_TOKEN_PREFIX, PURPOSE_ACCESS, &token) else {
        if let Some(c) = ctx {
            c.tag_access_mode("visitor");
            // Not the unlock counters: a client retrying a stale token would lock the
            // owner out of the website.
            if state.check_mcp_auth_limit(c).is_err() {
                return Err(oauth_error_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    "Too many failed MCP authentication attempts; retry shortly.",
                ));
            }
        }
        return Err(mcp_unauthorized_response(
            &state.config,
            headers,
            "Invalid or expired Bearer token.",
        ));
    };

    if claims.typ != "access" || claims.sub != "admin" || Utc::now().timestamp() > claims.exp {
        if let Some(c) = ctx {
            c.tag_access_mode("visitor");
        }
        return Err(mcp_unauthorized_response(
            &state.config,
            headers,
            "Access token expired or invalid.",
        ));
    }

    // Audience check (RFC 8707): fail closed on empty `aud`, accept canonical `<origin>/mcp`,
    // `<origin>/mcp/compact`, `<origin>/mcp/full`, or `<origin>`.
    let origin = public_origin(&state.config, headers);
    let expected_resource = format!("{origin}/mcp");
    let expected_compact = format!("{origin}/mcp/compact");
    let expected_full = format!("{origin}/mcp/full");
    let aud_trimmed = claims.aud.trim().trim_end_matches('/');
    if aud_trimmed.is_empty()
        || (aud_trimmed != expected_resource
            && aud_trimmed != expected_compact
            && aud_trimmed != expected_full
            && aud_trimmed != origin)
    {
        if let Some(c) = ctx {
            c.tag_access_mode("visitor");
        }
        return Err(mcp_unauthorized_response(
            &state.config,
            headers,
            "Access token audience mismatch.",
        ));
    }

    // Verify the OAuth client still exists (not revoked via `/oauth/revoke` or `/api/admin/purge`).
    match state.store.get_oauth_client(&claims.client_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            if let Some(c) = ctx {
                c.tag_access_mode("visitor");
            }
            return Err(mcp_unauthorized_response(
                &state.config,
                headers,
                "OAuth client has been revoked.",
            ));
        }
        Err(err) => {
            tracing::warn!(error = %err, "OAuth client lookup failed during MCP authorization");
            if let Some(c) = ctx {
                c.tag_access_mode("visitor");
            }
            return Err(oauth_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "server_error",
                "Authentication store temporarily unavailable.",
            ));
        }
    }

    if let Some(c) = ctx {
        c.tag_access_mode("admin");
    }
    Ok(McpCaller {
        auth_method: "oauth",
        client_id: claims.client_id,
        scope: claims.scope,
    })
}

/// `GET /.well-known/oauth-protected-resource` (RFC 9728)
async fn protected_resource_metadata(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let origin = public_origin(&state.config, &headers);
    let resource = format!("{origin}/mcp");
    let has_static_origin = state
        .config
        .public_base_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty());
    let mut resp = Json(json!({
        "resource": resource,
        "authorization_servers": [origin],
        "scopes_supported": nami_core::security::ALL_SUPPORTED_SCOPES,
        "bearer_methods_supported": ["header"],
        "resource_name": "nami Portfolio Stress Explorer",
    }))
    .into_response();
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static(if has_static_origin {
            "public, max-age=300"
        } else {
            "private, max-age=300"
        }),
    );
    if !has_static_origin {
        resp.headers_mut().insert(
            http::header::VARY,
            HeaderValue::from_static("Host, X-Forwarded-Proto"),
        );
    }
    apply_open_cors(resp.headers_mut());
    resp
}

/// `GET /.well-known/oauth-authorization-server` & `/.well-known/openid-configuration` (RFC 8414)
async fn authorization_server_metadata(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let origin = public_origin(&state.config, &headers);
    let has_static_origin = state
        .config
        .public_base_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty());
    let mut resp = Json(json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "registration_endpoint": format!("{origin}/oauth/register"),
        "revocation_endpoint": format!("{origin}/oauth/revoke"),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post", "client_secret_basic"],
        "code_challenge_methods_supported": ["S256"],
        "scopes_supported": nami_core::security::ALL_SUPPORTED_SCOPES,
        "authorization_response_iss_parameter_supported": true,
    }))
    .into_response();
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static(if has_static_origin {
            "public, max-age=300"
        } else {
            "private, max-age=300"
        }),
    );
    if !has_static_origin {
        resp.headers_mut().insert(
            http::header::VARY,
            HeaderValue::from_static("Host, X-Forwarded-Proto"),
        );
    }
    apply_open_cors(resp.headers_mut());
    resp
}

fn validate_redirect_uri(
    uri_str: &str,
    allowed_hosts: &[String],
) -> std::result::Result<String, String> {
    let trimmed = uri_str.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_REDIRECT_URI_LEN {
        return Err("redirect_uri is empty or too long.".to_string());
    }
    if trimmed.contains('#') || trimmed.chars().any(char::is_whitespace) {
        return Err("redirect_uri must not contain fragments or whitespace.".to_string());
    }
    let parsed: Uri = trimmed
        .parse()
        .map_err(|_| format!("Invalid redirect_uri '{trimmed}'."))?;
    let scheme = parsed
        .scheme_str()
        .ok_or_else(|| "redirect_uri missing scheme.".to_string())?
        .to_ascii_lowercase();
    let authority = parsed
        .authority()
        .ok_or_else(|| "redirect_uri missing host.".to_string())?;
    if authority.as_str().contains('@') {
        return Err("redirect_uri must not contain userinfo credentials.".to_string());
    }
    let host = authority.host().to_ascii_lowercase();
    if host.is_empty() {
        return Err("redirect_uri missing host.".to_string());
    }
    let is_loopback = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]");
    if scheme != "https" && !(scheme == "http" && is_loopback) {
        return Err(format!(
            "redirect_uri '{trimmed}' must use https (or http on localhost)."
        ));
    }
    if !allowed_hosts.is_empty() {
        let allowed = allowed_hosts
            .iter()
            .any(|h| h.trim().eq_ignore_ascii_case(&host));
        // When an explicit allowlist is configured, allow loopback only if it is either
        // explicitly listed in the allowlist OR the caller explicitly opted into localhost.
        if !allowed && !is_loopback {
            return Err(format!(
                "redirect_uri host '{host}' is not in MCP_ALLOWED_REDIRECT_HOSTS."
            ));
        }
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Deserialize)]
struct RegisterClientRequest {
    #[serde(default)]
    client_name: Option<String>,
    redirect_uris: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
}

fn oauth_error_response(status: StatusCode, error: &str, description: &str) -> Response {
    let mut resp = (
        status,
        Json(json!({
            "error": error,
            "error_description": description,
        })),
    )
        .into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert(PRAGMA, HeaderValue::from_static("no-cache"));
    apply_open_cors(resp.headers_mut());
    resp
}

/// `POST /oauth/register` — RFC 7591 Dynamic Client Registration.
async fn register_client(
    State(state): State<AppState>,
    ext: Option<Extension<RequestContext>>,
    Json(body): Json<RegisterClientRequest>,
) -> Response {
    let ctx = extract_context(ext);
    if state.passcode().is_none() {
        return oauth_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "Admin passcode is not configured on this server.",
        );
    }
    if let Err(err) = state.check_unlock_limit(&ctx) {
        return oauth_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "invalid_request",
            err.body["detail"]
                .as_str()
                .unwrap_or("Rate limit exceeded."),
        );
    }

    if body.redirect_uris.is_empty() || body.redirect_uris.len() > MAX_REDIRECT_URIS {
        return oauth_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "Provide between 1 and 10 redirect_uris.",
        );
    }

    let mut validated_uris = Vec::with_capacity(body.redirect_uris.len());
    for raw in &body.redirect_uris {
        match validate_redirect_uri(raw, &state.config.mcp_allowed_redirect_hosts) {
            Ok(valid) => {
                if !validated_uris.contains(&valid) {
                    validated_uris.push(valid);
                }
            }
            Err(msg) => {
                return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_redirect_uri", &msg);
            }
        }
    }

    let auth_method = match body
        .token_endpoint_auth_method
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("none") => "none".to_string(),
        Some("client_secret_post") => "client_secret_post".to_string(),
        Some("client_secret_basic") => "client_secret_basic".to_string(),
        Some(other) => {
            return oauth_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                &format!("Unsupported token_endpoint_auth_method '{other}'."),
            );
        }
    };

    let client_name: String = body
        .client_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Remote MCP Client")
        .chars()
        .take(MAX_CLIENT_NAME_CHARS)
        .collect();

    let client_id = format!("nami_cli_{}", random_token(18));
    let (plain_secret, secret_hash) = if matches!(
        auth_method.as_str(),
        "client_secret_post" | "client_secret_basic"
    ) {
        let sec = format!("nami_sec_{}", random_token(24));
        let h = sha256_hex(&sec);
        (Some(sec), Some(h))
    } else {
        (None, None)
    };

    const MAX_OAUTH_CLIENTS: usize = 64;
    if let Ok(existing_count) = state.store.count_oauth_clients().await {
        if existing_count >= MAX_OAUTH_CLIENTS && !drop_abandoned_client(&state).await {
            return oauth_error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "invalid_client_metadata",
                "Maximum number of registered OAuth clients reached; revoke unused clients before registering a new one.",
            );
        }
    }

    let now = Utc::now();
    let record = OAuthClientRecord {
        client_id: client_id.clone(),
        client_name: client_name.clone(),
        redirect_uris: validated_uris.clone(),
        token_endpoint_auth_method: auth_method.clone(),
        client_secret_hash: secret_hash,
        created_at: now,
        pending: true,
    };

    if let Err(err) = state.store.save_oauth_client(&record).await {
        let mapped = map_store_error(err);
        return oauth_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            mapped.body["detail"]
                .as_str()
                .unwrap_or("Failed to persist OAuth client."),
        );
    }

    state
        .audit(
            "oauth.register",
            "oauth_client",
            Some(client_id.clone()),
            Some(&ctx),
        )
        .await;

    let mut payload = json!({
        "client_id": client_id,
        "client_name": client_name,
        "redirect_uris": validated_uris,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": auth_method,
        "client_id_issued_at": now.timestamp(),
        "scope": OAUTH_SCOPE_ADMIN,
    });
    if let Some(sec) = plain_secret {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("client_secret".to_string(), Value::String(sec));
            obj.insert("client_secret_expires_at".to_string(), Value::from(0));
        }
    }

    let mut resp = (StatusCode::CREATED, Json(payload)).into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    apply_open_cors(resp.headers_mut());
    resp
}

#[derive(Debug, Deserialize)]
struct AuthorizeParams {
    #[serde(default)]
    response_type: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    resource: String,
}

fn validate_resource_param(
    resource: &str,
    config: &Config,
    headers: &HeaderMap,
) -> std::result::Result<String, String> {
    let origin = public_origin(config, headers);
    let expected = format!("{origin}/mcp");
    let expected_compact = format!("{origin}/mcp/compact");
    let expected_full = format!("{origin}/mcp/full");
    let trimmed = resource.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(expected);
    }
    if trimmed == expected
        || trimmed == expected_compact
        || trimmed == expected_full
        || trimmed == origin
    {
        Ok(expected)
    } else {
        Err(format!(
            "Invalid resource indicator '{trimmed}'; expected '{expected}'."
        ))
    }
}

fn validate_pkce_challenge(challenge: &str, method: &str) -> std::result::Result<(), String> {
    if method != "S256" {
        return Err("PKCE code_challenge_method must be S256.".to_string());
    }
    let len = challenge.len();
    if !(43..=128).contains(&len)
        || !challenge
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("Invalid PKCE code_challenge.".to_string());
    }
    Ok(())
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn append_query_params(base: &str, params: &[(&str, &str)]) -> String {
    let mut out = base.to_string();
    let mut sep = if base.contains('?') { '&' } else { '?' };
    for (k, v) in params {
        if v.is_empty() {
            continue;
        }
        out.push(sep);
        sep = '&';
        out.push_str(&percent_encode_query(k));
        out.push('=');
        out.push_str(&percent_encode_query(v));
    }
    out
}

/// Registration is open, so clients nobody approved must not hold a slot forever.
/// Approved clients, and those saved before `pending` existed, are never dropped.
async fn drop_abandoned_client(state: &AppState) -> bool {
    let cutoff = Utc::now() - Duration::minutes(ABANDONED_CLIENT_MINUTES);
    let Ok(clients) = state.store.list_oauth_clients().await else {
        return false;
    };
    let oldest = clients
        .into_iter()
        .filter(|c| c.pending && c.created_at < cutoff)
        .min_by_key(|c| c.created_at);
    match oldest {
        Some(c) => state
            .store
            .delete_oauth_client(&c.client_id)
            .await
            .unwrap_or(false),
        None => false,
    }
}

/// What the requested scopes allow, in the words shown before the admin approves.
fn consent_grants(scope: &str) -> String {
    use nami_core::security::{
        scope_grants, OAUTH_SCOPE_ADMIN, SCOPE_ANALYTICS_RUN, SCOPE_MARKET_READ, SCOPE_OPS_ADMIN,
        SCOPE_OPTIMIZE_RUN, SCOPE_PORTFOLIO_ADMIN, SCOPE_PORTFOLIO_READ, SCOPE_PORTFOLIO_WRITE,
        SCOPE_REPORTS_READ, SCOPE_SCENARIO_RUN,
    };
    let allows = |needed: &str| scope_grants(scope, needed);
    let portfolios = if allows(SCOPE_PORTFOLIO_ADMIN) {
        Some("Read, change and delete your saved portfolios, positions, groups, tags and snapshots")
    } else if allows(SCOPE_PORTFOLIO_WRITE) {
        Some("Read and change your saved portfolios, positions, groups, tags and snapshots")
    } else if allows(SCOPE_PORTFOLIO_READ) {
        Some("Read your saved portfolios, positions, groups, tags and snapshots")
    } else {
        None
    };
    let mut lines: Vec<&str> = portfolios.into_iter().collect();
    for (needed, text) in [
        (
            SCOPE_ANALYTICS_RUN,
            "Run risk analytics, factor profiles, stress packs and historical replays (no AI cost)",
        ),
        (
            SCOPE_OPTIMIZE_RUN,
            "Run the portfolio optimizer (no AI cost)",
        ),
        (
            SCOPE_SCENARIO_RUN,
            "Run AI stress scenarios, which use your paid AI budget",
        ),
        (SCOPE_MARKET_READ, "Read market prices and factor data"),
        (SCOPE_REPORTS_READ, "Create and export reports"),
        (SCOPE_OPS_ADMIN, "Read operational status and usage"),
    ] {
        if allows(needed) {
            lines.push(text);
        }
    }
    if scope
        .split_whitespace()
        .any(|granted| granted == OAUTH_SCOPE_ADMIN)
    {
        lines.push("Use every other admin feature this server offers");
    }
    lines
        .iter()
        .map(|line| format!("      <li>{}</li>\n", escape_html(line)))
        .collect()
}

fn render_consent_page(
    client_name: &str,
    redirect_uri: &str,
    params: &AuthorizeParams,
    csrf_token: &str,
    mfa_required: bool,
    error_message: Option<&str>,
) -> String {
    let redirect_host = redirect_uri
        .parse::<Uri>()
        .ok()
        .and_then(|u| u.host().map(str::to_string))
        .unwrap_or_else(|| redirect_uri.to_string());

    let grants_html = consent_grants(&params.scope);
    let error_html = match error_message {
        Some(msg) => format!(
            "<div class=\"err\" role=\"alert\">{}</div>",
            escape_html(msg)
        ),
        None => String::new(),
    };

    let mfa_html = if mfa_required {
        "<label>Authenticator code (6-digit TOTP)<input type=\"text\" name=\"totp_code\" inputmode=\"numeric\" pattern=\"[0-9]{6}\" autocomplete=\"one-time-code\" placeholder=\"123456\"></label>"
    } else {
        ""
    };

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Authorize {client_name_esc} — nami</title>
<style>
:root {{ color-scheme: dark; }}
* {{ box-sizing: border-box; }}
body {{ margin: 0; min-height: 100vh; display: grid; place-items: center; padding: 20px; background: #080b10; color: #f1f5f9; font-family: system-ui, sans-serif; }}
.card {{ width: 100%; max-width: 440px; padding: 28px; border-radius: 14px; border: 1px solid rgba(226,232,240,.14); background: #101620; box-shadow: 0 20px 56px rgba(0,0,0,.5); }}
.brand {{ display: flex; align-items: center; gap: 10px; margin-bottom: 16px; }}
.seal {{ width: 34px; height: 34px; border-radius: 8px; display: grid; place-items: center; background: #2454b5; color: #fff; font-weight: 700; font-size: 18px; }}
h1 {{ margin: 0 0 6px; font-size: 1.25rem; line-height: 1.25; }}
p {{ margin: 0 0 14px; color: #cbd5e1; font-size: .92rem; line-height: 1.5; }}
.meta {{ padding: 12px 14px; border-radius: 10px; background: #0b0f16; border: 1px solid rgba(226,232,240,.1); margin-bottom: 16px; font-size: .84rem; color: #94a3b8; }}
.meta strong {{ color: #f1f5f9; }}
.meta ul {{ margin: 8px 0 0; padding-left: 18px; }}
.meta li {{ margin: 4px 0; }}
label {{ display: grid; gap: 6px; margin-bottom: 16px; font-size: .88rem; color: #cbd5e1; }}
input[type=password] {{ width: 100%; padding: 11px 12px; border-radius: 8px; border: 1px solid rgba(226,232,240,.2); background: #0b0f16; color: #f1f5f9; font-size: 1rem; }}
input[type=password]:focus {{ outline: none; border-color: #68a4ff; box-shadow: 0 0 0 3px rgba(104,164,255,.22); }}
.err {{ margin-bottom: 14px; padding: 10px 12px; border-radius: 8px; border: 1px solid rgba(251,113,133,.45); background: rgba(251,113,133,.12); color: #fda4af; font-size: .86rem; }}
.actions {{ display: flex; gap: 10px; }}
button {{ flex: 1; min-height: 42px; padding: 0 14px; border-radius: 8px; font-weight: 600; font-size: .92rem; cursor: pointer; border: 1px solid transparent; }}
.primary {{ background: #68a4ff; color: #060d19; }}
.ghost {{ background: transparent; border-color: rgba(226,232,240,.2); color: #cbd5e1; }}
.foot {{ margin-top: 16px; font-size: .78rem; color: #94a3b8; line-height: 1.45; }}
</style>
</head>
<body>
<main class="card">
  <div class="brand"><span class="seal" aria-hidden="true">波</span><strong>nami MCP Authorization</strong></div>
  <h1>Authorize {client_name_esc}</h1>
  <p>Enter your <strong>nami admin passcode</strong> to grant this client the access listed below through MCP.</p>
  <div class="meta">
    <div><strong>Client:</strong> {client_name_esc}</div>
    <div><strong>Redirect host:</strong> <code>{redirect_host_esc}</code></div>
    <div><strong>Scope:</strong> <code>{scope_esc}</code></div>
    <ul>
{grants_html}    </ul>
  </div>
  {error_html}
  <form method="post" action="/oauth/authorize" autocomplete="off">
    <input type="hidden" name="response_type" value="{response_type_esc}">
    <input type="hidden" name="client_id" value="{client_id_esc}">
    <input type="hidden" name="redirect_uri" value="{redirect_uri_esc}">
    <input type="hidden" name="code_challenge" value="{code_challenge_esc}">
    <input type="hidden" name="code_challenge_method" value="{code_challenge_method_esc}">
    <input type="hidden" name="state" value="{state_esc}">
    <input type="hidden" name="scope" value="{scope_esc}">
    <input type="hidden" name="resource" value="{resource_esc}">
    <input type="hidden" name="csrf_token" value="{csrf_esc}">
    <label>
      Admin passcode
      <input type="password" name="passcode" autocomplete="current-password" autofocus>
    </label>
    {mfa_html}
    <div class="actions">
      <button type="submit" name="decision" value="deny" class="ghost">Deny</button>
      <button type="submit" name="decision" value="approve" class="primary">Authorize</button>
    </div>
  </form>
  <p class="foot">Rotating your nami passcode revokes all issued MCP tokens immediately. Educational/research tool only; not investment advice.</p>
</main>
</body>
</html>"#,
        client_name_esc = escape_html(client_name),
        redirect_host_esc = escape_html(&redirect_host),
        scope_esc = escape_html(if params.scope.trim().is_empty() {
            OAUTH_SCOPE_ADMIN
        } else {
            params.scope.trim()
        }),
        response_type_esc = escape_html(&params.response_type),
        client_id_esc = escape_html(&params.client_id),
        redirect_uri_esc = escape_html(&params.redirect_uri),
        code_challenge_esc = escape_html(&params.code_challenge),
        code_challenge_method_esc = escape_html(&params.code_challenge_method),
        state_esc = escape_html(&params.state),
        resource_esc = escape_html(&params.resource),
        csrf_esc = escape_html(csrf_token),
        mfa_html = mfa_html,
        error_html = error_html,
    )
}

fn html_consent_response(
    status: StatusCode,
    html: String,
    csrf_cookie: Option<HeaderValue>,
) -> Response {
    let mut resp = (status, Html(html)).into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut().insert(
        X_CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'",
        ),
    );
    if let Some(cookie) = csrf_cookie {
        resp.headers_mut().append(SET_COOKIE, cookie);
    }
    resp
}

fn build_csrf_cookie(nonce: &str, is_https: bool, is_prod: bool) -> Option<HeaderValue> {
    let secure = if is_https || is_prod { "; Secure" } else { "" };
    let val = format!(
        "{CSRF_COOKIE_NAME}={nonce}; HttpOnly; SameSite=Lax; Path=/oauth/authorize; Max-Age={CSRF_TTL_SECS}{secure}"
    );
    HeaderValue::from_str(&val).ok()
}

fn build_clear_csrf_cookie(is_https: bool, is_prod: bool) -> HeaderValue {
    let secure = if is_https || is_prod { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{CSRF_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/oauth/authorize; Max-Age=0{secure}"
    ))
    .expect("valid ascii clear cookie")
}

async fn validate_authorize_request(
    state: &AppState,
    headers: &HeaderMap,
    params: &AuthorizeParams,
) -> std::result::Result<(OAuthClientRecord, String, String), Response> {
    if params.response_type != "code" {
        return Err(oauth_error_response(
            StatusCode::BAD_REQUEST,
            "unsupported_response_type",
            "Only response_type=code is supported.",
        ));
    }
    let normalized_scope = match nami_core::security::normalize_and_validate_scopes(&params.scope) {
        Ok(s) => s,
        Err(msg) => {
            return Err(oauth_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_scope",
                &msg,
            ));
        }
    };
    let client = match state.store.get_oauth_client(&params.client_id).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return Err(oauth_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_client",
                "Unknown client_id. Register first via POST /oauth/register.",
            ));
        }
        Err(err) => {
            let mapped = map_store_error(err);
            return Err(oauth_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "server_error",
                mapped.body["detail"]
                    .as_str()
                    .unwrap_or("OAuth store unavailable."),
            ));
        }
    };
    if !client
        .redirect_uris
        .iter()
        .any(|u| u == &params.redirect_uri)
    {
        return Err(oauth_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "redirect_uri does not match registered client redirect_uris.",
        ));
    }
    if let Err(msg) = validate_pkce_challenge(&params.code_challenge, &params.code_challenge_method)
    {
        return Err(oauth_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            &msg,
        ));
    }
    let resource = match validate_resource_param(&params.resource, &state.config, headers) {
        Ok(r) => r,
        Err(msg) => {
            return Err(oauth_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_target",
                &msg,
            ));
        }
    };
    Ok((client, resource, normalized_scope))
}

/// `GET /oauth/authorize` — renders the admin passcode consent form.
async fn authorize_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    ext: Option<Extension<RequestContext>>,
    Query(mut params): Query<AuthorizeParams>,
) -> Response {
    let ctx = extract_context(ext);
    if state.check_llm_limit(&ctx).is_err() {
        return oauth_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many authorization page requests; retry shortly.",
        );
    }
    if state.passcode().is_none() {
        return oauth_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "Admin passcode is not configured on this server.",
        );
    }
    let (client, resource, scope) =
        match validate_authorize_request(&state, &headers, &params).await {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    params.resource = resource.clone();
    params.scope = scope.clone();

    let nonce = random_token(32);
    let csrf_claims = CsrfClaims {
        client_id: params.client_id.clone(),
        redirect_uri: params.redirect_uri.clone(),
        code_challenge: params.code_challenge.clone(),
        state: params.state.clone(),
        scope,
        resource,
        exp: (Utc::now() + Duration::seconds(CSRF_TTL_SECS)).timestamp(),
    };
    let Ok(csrf_token) = sign_token(&csrf_claims, "csrf_", &nonce, PURPOSE_CSRF) else {
        return oauth_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "Failed to generate CSRF token.",
        );
    };

    let (is_https, is_prod) = state.cookie_flags(&headers, &uri);
    let cookie = build_csrf_cookie(&nonce, is_https, is_prod);
    let mfa_required = state
        .config
        .admin_totp_secret
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let html = render_consent_page(
        &client.client_name,
        &params.redirect_uri,
        &params,
        &csrf_token,
        mfa_required,
        None,
    );
    html_consent_response(StatusCode::OK, html, cookie)
}

fn parse_form_urlencoded(body: &[u8]) -> HashMap<String, String> {
    let raw = String::from_utf8_lossy(body);
    let mut map = HashMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode_form(k), percent_decode_form(v));
    }
    map
}

fn percent_decode_form(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// `POST /oauth/authorize` — validates admin passcode, enforces brute-force throttle,
/// issues single-use authorization code, and redirects with RFC 9207 `iss`.
async fn authorize_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    ext: Option<Extension<RequestContext>>,
    body: Bytes,
) -> Response {
    let ctx = extract_context(ext);
    if state.check_llm_limit(&ctx).is_err() {
        return oauth_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many authorization requests; retry shortly.",
        );
    }
    let form = parse_form_urlencoded(&body);
    let get_field = |k: &str| form.get(k).cloned().unwrap_or_default();

    let mut params = AuthorizeParams {
        response_type: get_field("response_type"),
        client_id: get_field("client_id"),
        redirect_uri: get_field("redirect_uri"),
        code_challenge: get_field("code_challenge"),
        code_challenge_method: get_field("code_challenge_method"),
        state: get_field("state"),
        scope: get_field("scope"),
        resource: get_field("resource"),
    };
    let decision = get_field("decision");
    let candidate_passcode = get_field("passcode");
    let csrf_token = get_field("csrf_token");

    let Some(expected_passcode) = state.passcode() else {
        return oauth_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "Admin passcode is not configured on this server.",
        );
    };

    let (client, resource, scope) =
        match validate_authorize_request(&state, &headers, &params).await {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    params.resource = resource.clone();
    params.scope = scope.clone();
    let origin = public_origin(&state.config, &headers);
    let (is_https, is_prod) = state.cookie_flags(&headers, &uri);

    // Verify CSRF cookie + signed CSRF token bound to this authorize request.
    let cookie_nonce = security::extract_cookie(&headers, CSRF_COOKIE_NAME);
    let csrf_valid = cookie_nonce.as_deref().is_some_and(|nonce| {
        verify_signed_token::<CsrfClaims>(&csrf_token, "csrf_", nonce, PURPOSE_CSRF).is_some_and(
            |c| {
                Utc::now().timestamp() <= c.exp
                    && c.client_id == params.client_id
                    && c.redirect_uri == params.redirect_uri
                    && c.code_challenge == params.code_challenge
                    && c.state == params.state
                    && c.scope == scope
                    && c.resource == resource
            },
        )
    });
    if !csrf_valid {
        let fresh_nonce = random_token(32);
        let fresh_claims = CsrfClaims {
            client_id: params.client_id.clone(),
            redirect_uri: params.redirect_uri.clone(),
            code_challenge: params.code_challenge.clone(),
            state: params.state.clone(),
            scope,
            resource,
            exp: (Utc::now() + Duration::seconds(CSRF_TTL_SECS)).timestamp(),
        };
        let fresh_tok =
            sign_token(&fresh_claims, "csrf_", &fresh_nonce, PURPOSE_CSRF).unwrap_or_default();
        let mfa_req_csrf = state
            .config
            .admin_totp_secret
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let html = render_consent_page(
            &client.client_name,
            &params.redirect_uri,
            &params,
            &fresh_tok,
            mfa_req_csrf,
            Some("Authorization form expired. Please try again."),
        );
        return html_consent_response(
            StatusCode::BAD_REQUEST,
            html,
            build_csrf_cookie(&fresh_nonce, is_https, is_prod),
        );
    }

    if decision == "deny" {
        let target = append_query_params(
            &params.redirect_uri,
            &[
                ("error", "access_denied"),
                ("state", &params.state),
                ("iss", &origin),
            ],
        );
        let mut resp = StatusCode::FOUND.into_response();
        if let Ok(loc) = HeaderValue::from_str(&target) {
            resp.headers_mut().insert(LOCATION, loc);
        }
        resp.headers_mut()
            .append(SET_COOKIE, build_clear_csrf_cookie(is_https, is_prod));
        return resp;
    }

    let mfa_required = state
        .config
        .admin_totp_secret
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());

    // Enforce the same sliding-window rate limit + persistent brute-force lockout as `/api/auth/unlock`.
    if state.check_unlock_limit(&ctx).is_err() {
        let html = render_consent_page(
            &client.client_name,
            &params.redirect_uri,
            &params,
            &csrf_token,
            mfa_required,
            Some("Too many authorization attempts; please wait a minute and retry."),
        );
        return html_consent_response(StatusCode::TOO_MANY_REQUESTS, html, None);
    }

    let throttle_key = if ctx.ip_hash.is_empty() {
        "unknown"
    } else {
        ctx.ip_hash.as_str()
    };
    let failure_count = match state
        .store
        .unlock_failure_count(throttle_key, state.config.unlock_window_seconds)
        .await
    {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(error = %err, "OAuth lockout store unavailable; failing closed");
            let html = render_consent_page(
                &client.client_name,
                &params.redirect_uri,
                &params,
                &csrf_token,
                mfa_required,
                Some("Authentication verification is temporarily unavailable; please retry."),
            );
            return html_consent_response(StatusCode::SERVICE_UNAVAILABLE, html, None);
        }
    };
    if failure_count >= state.config.unlock_max_failures {
        let html = render_consent_page(
            &client.client_name,
            &params.redirect_uri,
            &params,
            &csrf_token,
            mfa_required,
            Some("Too many failed attempts; try again later."),
        );
        return html_consent_response(StatusCode::TOO_MANY_REQUESTS, html, None);
    }

    let passcode_ok = security::verify_passcode(&candidate_passcode, Some(&expected_passcode));
    let mfa_secret = state
        .config
        .admin_totp_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mfa_ok = match mfa_secret {
        Some(secret) => {
            if passcode_ok {
                let totp_code = get_field("totp_code");
                let now_unix = Utc::now().timestamp().max(0) as u64;
                security::verify_and_claim_totp_code(secret, &totp_code, now_unix)
            } else {
                false
            }
        }
        None => true,
    };

    if !passcode_ok || !mfa_ok {
        let _ = state
            .store
            .record_failed_unlock(throttle_key, state.config.unlock_window_seconds)
            .await;
        let msg = if mfa_required {
            "Invalid admin passcode or 6-digit authenticator code."
        } else {
            "Incorrect admin passcode."
        };
        let html = render_consent_page(
            &client.client_name,
            &params.redirect_uri,
            &params,
            &csrf_token,
            mfa_required,
            Some(msg),
        );
        return html_consent_response(StatusCode::UNAUTHORIZED, html, None);
    }

    let _ = state.store.clear_unlock_failures(throttle_key).await;

    let raw_code = random_token(32);
    let code_hash = sha256_hex(&raw_code);
    let now = Utc::now();
    let code_record = OAuthAuthCodeRecord {
        code_hash,
        client_id: params.client_id.clone(),
        redirect_uri: params.redirect_uri.clone(),
        code_challenge: params.code_challenge.clone(),
        code_challenge_method: params.code_challenge_method.clone(),
        resource: Some(resource),
        scope: scope.clone(),
        created_at: now,
        expires_at: now + Duration::seconds(AUTH_CODE_TTL_SECS),
    };

    let mut saved = state.store.save_oauth_code(&code_record).await;
    if saved.is_ok() && client.pending {
        let approved = OAuthClientRecord {
            pending: false,
            ..client.clone()
        };
        saved = state.store.save_oauth_client(&approved).await;
    }
    if let Err(err) = saved {
        let mapped = map_store_error(err);
        let html = render_consent_page(
            &client.client_name,
            &params.redirect_uri,
            &params,
            &csrf_token,
            mfa_required,
            Some(
                mapped.body["detail"]
                    .as_str()
                    .unwrap_or("Failed to persist authorization code."),
            ),
        );
        return html_consent_response(StatusCode::SERVICE_UNAVAILABLE, html, None);
    }

    state
        .audit(
            "oauth.authorize",
            "oauth_client",
            Some(params.client_id.clone()),
            Some(&ctx),
        )
        .await;

    let redirect_target = append_query_params(
        &params.redirect_uri,
        &[
            ("code", &raw_code),
            ("state", &params.state),
            ("iss", &origin),
        ],
    );
    let mut resp = StatusCode::FOUND.into_response();
    if let Ok(loc) = HeaderValue::from_str(&redirect_target) {
        resp.headers_mut().insert(LOCATION, loc);
    }
    resp.headers_mut()
        .append(SET_COOKIE, build_clear_csrf_cookie(is_https, is_prod));
    resp
}

#[derive(Debug, Default, Deserialize)]
struct TokenRequest {
    #[serde(default)]
    grant_type: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    code_verifier: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    resource: String,
}

fn parse_token_request(
    headers: &HeaderMap,
    body: &[u8],
) -> std::result::Result<TokenRequest, String> {
    let ct = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ct.contains("application/json") {
        serde_json::from_slice(body).map_err(|e| format!("Invalid JSON token request: {e}"))
    } else {
        let map = parse_form_urlencoded(body);
        Ok(TokenRequest {
            grant_type: map.get("grant_type").cloned().unwrap_or_default(),
            code: map.get("code").cloned().unwrap_or_default(),
            code_verifier: map.get("code_verifier").cloned().unwrap_or_default(),
            redirect_uri: map.get("redirect_uri").cloned().unwrap_or_default(),
            client_id: map.get("client_id").cloned().unwrap_or_default(),
            client_secret: map.get("client_secret").cloned().unwrap_or_default(),
            refresh_token: map.get("refresh_token").cloned().unwrap_or_default(),
            resource: map.get("resource").cloned().unwrap_or_default(),
        })
    }
}

fn extract_basic_client_credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, b64) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    let pair = String::from_utf8(decoded).ok()?;
    let (id, secret) = pair.split_once(':')?;
    Some((percent_decode_form(id), percent_decode_form(secret)))
}

fn mint_token_pair(
    passcode: &str,
    client_id: &str,
    resource: &str,
    scope: &str,
    auth_time_override: Option<i64>,
) -> std::result::Result<Value, ApiError> {
    let now = Utc::now().timestamp();
    let auth_time = auth_time_override.unwrap_or(now);
    let session_ceiling = auth_time + REFRESH_TOKEN_TTL_SECS;
    if now >= session_ceiling {
        return Err(ApiError::unauthorized("OAuth session lifetime expired."));
    }
    let access_exp = (now + ACCESS_TOKEN_TTL_SECS).min(session_ceiling);
    let refresh_exp = (now + REFRESH_TOKEN_TTL_SECS).min(session_ceiling);

    let access_claims = OAuthTokenClaims {
        sub: "admin".to_string(),
        typ: "access".to_string(),
        client_id: client_id.to_string(),
        aud: resource.to_string(),
        scope: scope.to_string(),
        iat: now,
        exp: access_exp,
        auth_time,
    };
    let refresh_claims = OAuthTokenClaims {
        sub: "admin".to_string(),
        typ: "refresh".to_string(),
        client_id: client_id.to_string(),
        aud: resource.to_string(),
        scope: scope.to_string(),
        iat: now,
        exp: refresh_exp,
        auth_time,
    };
    let access_token = sign_token(
        &access_claims,
        ACCESS_TOKEN_PREFIX,
        passcode,
        PURPOSE_ACCESS,
    )?;
    let refresh_token = sign_token(
        &refresh_claims,
        REFRESH_TOKEN_PREFIX,
        passcode,
        PURPOSE_REFRESH,
    )?;

    Ok(json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "expires_in": (access_exp - now).max(1),
        "refresh_token": refresh_token,
        "scope": scope,
    }))
}

/// `POST /oauth/token` — OAuth 2.1 authorization_code (PKCE S256) and refresh_token exchange.
async fn token_endpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    body: Bytes,
) -> Response {
    let ctx = extract_context(ext);
    if state.check_unlock_limit(&ctx).is_err() || state.check_llm_limit(&ctx).is_err() {
        return oauth_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many token requests; retry shortly.",
        );
    }
    let Some(passcode) = state.passcode() else {
        return oauth_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "Admin passcode is not configured on this server.",
        );
    };

    let mut req = match parse_token_request(&headers, &body) {
        Ok(r) => r,
        Err(msg) => return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request", &msg),
    };
    if let Some((basic_id, basic_secret)) = extract_basic_client_credentials(&headers) {
        if req.client_id.is_empty() {
            req.client_id = basic_id;
        }
        if req.client_secret.is_empty() {
            req.client_secret = basic_secret;
        }
    }

    match req.grant_type.as_str() {
        "authorization_code" => {
            if req.code.is_empty()
                || req.code_verifier.is_empty()
                || req.redirect_uri.is_empty()
                || req.client_id.is_empty()
            {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "code, code_verifier, redirect_uri, and client_id are required.",
                );
            }

            let client = match state.store.get_oauth_client(&req.client_id).await {
                Ok(Some(c)) => c,
                Ok(None) => {
                    return oauth_error_response(
                        StatusCode::UNAUTHORIZED,
                        "invalid_client",
                        "Unknown client_id.",
                    );
                }
                Err(err) => {
                    let mapped = map_store_error(err);
                    return oauth_error_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "server_error",
                        mapped.body["detail"]
                            .as_str()
                            .unwrap_or("OAuth store unavailable."),
                    );
                }
            };

            if matches!(
                client.token_endpoint_auth_method.as_str(),
                "client_secret_post" | "client_secret_basic"
            ) {
                let supplied_hash = sha256_hex(&req.client_secret);
                let ok = client
                    .client_secret_hash
                    .as_deref()
                    .is_some_and(|expected| {
                        bool::from(supplied_hash.as_bytes().ct_eq(expected.as_bytes()))
                    });
                if !ok {
                    return oauth_error_response(
                        StatusCode::UNAUTHORIZED,
                        "invalid_client",
                        "Invalid client_secret.",
                    );
                }
            }

            let code_hash = sha256_hex(&req.code);
            let record = match state.store.consume_oauth_code(&code_hash).await {
                Ok(Some(rec)) => rec,
                Ok(None) => {
                    return oauth_error_response(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "Authorization code is invalid, expired, or already used.",
                    );
                }
                Err(err) => {
                    let mapped = map_store_error(err);
                    return oauth_error_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "server_error",
                        mapped.body["detail"]
                            .as_str()
                            .unwrap_or("OAuth store unavailable."),
                    );
                }
            };

            if record.client_id != req.client_id || record.redirect_uri != req.redirect_uri {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "Authorization code client_id or redirect_uri mismatch.",
                );
            }

            if !(43..=128).contains(&req.code_verifier.len()) {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "Invalid PKCE code_verifier length.",
                );
            }
            let computed = pkce_s256_challenge(&req.code_verifier);
            if !bool::from(computed.as_bytes().ct_eq(record.code_challenge.as_bytes())) {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "PKCE code_verifier verification failed.",
                );
            }

            let default_res = mcp_resource_uri(&state.config, &headers);
            let bound_resource = record.resource.unwrap_or(default_res);
            if !req.resource.trim().is_empty() {
                match validate_resource_param(&req.resource, &state.config, &headers) {
                    Ok(r) if r == bound_resource => {}
                    _ => {
                        return oauth_error_response(
                            StatusCode::BAD_REQUEST,
                            "invalid_target",
                            "Resource parameter does not match authorization request.",
                        );
                    }
                }
            }

            let Ok(payload) = mint_token_pair(
                &passcode,
                &record.client_id,
                &bound_resource,
                &record.scope,
                None,
            ) else {
                return oauth_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "Failed to mint OAuth tokens.",
                );
            };

            state
                .audit(
                    "oauth.token",
                    "oauth_client",
                    Some(record.client_id),
                    Some(&ctx),
                )
                .await;

            let mut resp = (StatusCode::OK, Json(payload)).into_response();
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut()
                .insert(PRAGMA, HeaderValue::from_static("no-cache"));
            apply_open_cors(resp.headers_mut());
            resp
        }
        "refresh_token" => {
            if req.refresh_token.is_empty() {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "refresh_token is required.",
                );
            }
            let Some(claims) = verify_signed_token::<OAuthTokenClaims>(
                &req.refresh_token,
                REFRESH_TOKEN_PREFIX,
                &passcode,
                PURPOSE_REFRESH,
            )
            .or_else(|| {
                if state.passcode_override.is_some() {
                    return None;
                }
                let prev = state
                    .config
                    .passcode_previous
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?;
                verify_signed_token::<OAuthTokenClaims>(
                    &req.refresh_token,
                    REFRESH_TOKEN_PREFIX,
                    prev,
                    PURPOSE_REFRESH,
                )
            }) else {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "Invalid refresh_token.",
                );
            };
            if claims.typ != "refresh"
                || claims.sub != "admin"
                || Utc::now().timestamp() > claims.exp
            {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "Expired refresh_token.",
                );
            }
            if !req.client_id.is_empty() && claims.client_id != req.client_id {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "refresh_token client_id mismatch.",
                );
            }
            let client = match state.store.get_oauth_client(&claims.client_id).await {
                Ok(Some(c)) => c,
                Ok(None) => {
                    return oauth_error_response(
                        StatusCode::UNAUTHORIZED,
                        "invalid_client",
                        "OAuth client no longer registered.",
                    );
                }
                Err(err) => {
                    let mapped = map_store_error(err);
                    return oauth_error_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "server_error",
                        mapped.body["detail"]
                            .as_str()
                            .unwrap_or("OAuth store unavailable."),
                    );
                }
            };
            if matches!(
                client.token_endpoint_auth_method.as_str(),
                "client_secret_post" | "client_secret_basic"
            ) {
                let supplied_hash = sha256_hex(&req.client_secret);
                let ok = client
                    .client_secret_hash
                    .as_deref()
                    .is_some_and(|expected| {
                        bool::from(supplied_hash.as_bytes().ct_eq(expected.as_bytes()))
                    });
                if !ok {
                    return oauth_error_response(
                        StatusCode::UNAUTHORIZED,
                        "invalid_client",
                        "Invalid client_secret.",
                    );
                }
            }
            let orig_auth_time = if claims.auth_time > 0 {
                claims.auth_time
            } else {
                claims.iat
            };
            if Utc::now().timestamp() >= orig_auth_time + REFRESH_TOKEN_TTL_SECS {
                return oauth_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "OAuth session maximum lifetime reached; please re-authorize.",
                );
            }
            let Ok(payload) = mint_token_pair(
                &passcode,
                &claims.client_id,
                &claims.aud,
                &claims.scope,
                Some(orig_auth_time),
            ) else {
                return oauth_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "Failed to refresh OAuth tokens.",
                );
            };
            state
                .audit(
                    "oauth.refresh",
                    "oauth_client",
                    Some(claims.client_id),
                    Some(&ctx),
                )
                .await;
            let mut resp = (StatusCode::OK, Json(payload)).into_response();
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut()
                .insert(PRAGMA, HeaderValue::from_static("no-cache"));
            apply_open_cors(resp.headers_mut());
            resp
        }
        _ => oauth_error_response(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "Only authorization_code and refresh_token grants are supported.",
        ),
    }
}

/// `POST /oauth/revoke` — RFC 7009 token revocation. Deletes the client record associated
/// with a valid access or refresh token so all tokens for that client immediately stop working.
async fn revoke_endpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<RequestContext>>,
    body: Bytes,
) -> Response {
    let ctx = extract_context(ext);
    if state.check_llm_limit(&ctx).is_err() {
        return oauth_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many revocation requests; retry shortly.",
        );
    }

    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let (raw_token, mut client_id, mut client_secret) = if content_type.contains("application/json")
    {
        let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        (
            parsed
                .get("token")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            parsed
                .get("client_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            parsed
                .get("client_secret")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )
    } else {
        let form = parse_form_urlencoded(&body);
        (
            form.get("token").cloned().unwrap_or_default(),
            form.get("client_id").cloned().unwrap_or_default(),
            form.get("client_secret").cloned().unwrap_or_default(),
        )
    };
    if let Some((basic_id, basic_secret)) = extract_basic_client_credentials(&headers) {
        if client_id.is_empty() {
            client_id = basic_id;
        }
        if client_secret.is_empty() {
            client_secret = basic_secret;
        }
    }

    let not_revoked = |status: StatusCode, code: &str, detail: &str| {
        let mut resp = oauth_error_response(status, code, detail);
        apply_open_cors(resp.headers_mut());
        resp
    };
    if !raw_token.is_empty() {
        if let Some(passcode) = state.passcode() {
            let mut passcodes = vec![passcode];
            if state.passcode_override.is_none() {
                passcodes.extend(state.config.passcode_previous.clone());
            }
            let claims_opt = passcodes
                .iter()
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .find_map(|p| {
                    [
                        (ACCESS_TOKEN_PREFIX, PURPOSE_ACCESS),
                        (REFRESH_TOKEN_PREFIX, PURPOSE_REFRESH),
                    ]
                    .into_iter()
                    .find_map(|(prefix, purpose)| {
                        verify_signed_token::<OAuthTokenClaims>(&raw_token, prefix, p, purpose)
                    })
                });

            if let Some(claims) = claims_opt {
                if client_id.is_empty() || client_id == claims.client_id {
                    let found = match state.store.get_oauth_client(&claims.client_id).await {
                        Ok(found) => found,
                        Err(err) => {
                            tracing::warn!(error = %err, "OAuth client lookup failed during revocation");
                            return not_revoked(
                                StatusCode::SERVICE_UNAVAILABLE,
                                "server_error",
                                "Could not revoke access right now; retry shortly.",
                            );
                        }
                    };
                    if let Some(client) = found {
                        let secret_ok = if matches!(
                            client.token_endpoint_auth_method.as_str(),
                            "client_secret_post" | "client_secret_basic"
                        ) {
                            let supplied_hash = sha256_hex(&client_secret);
                            client
                                .client_secret_hash
                                .as_deref()
                                .is_some_and(|expected| {
                                    security::constant_time_secret_eq(&supplied_hash, expected)
                                })
                        } else {
                            true
                        };
                        if !secret_ok {
                            return not_revoked(
                                StatusCode::UNAUTHORIZED,
                                "invalid_client",
                                "Client authentication failed.",
                            );
                        }
                        if let Err(err) = state.store.delete_oauth_client(&claims.client_id).await {
                            tracing::warn!(error = %err, "OAuth client revocation failed");
                            return not_revoked(
                                StatusCode::SERVICE_UNAVAILABLE,
                                "server_error",
                                "Could not revoke access right now; retry shortly.",
                            );
                        }
                        state
                            .audit(
                                "oauth.revoke",
                                "oauth_client",
                                Some(claims.client_id),
                                Some(&ctx),
                            )
                            .await;
                    }
                }
            }
        }
    }

    let mut resp = StatusCode::OK.into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    apply_open_cors(resp.headers_mut());
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc7636_test_vector() {
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_s256_challenge(verifier), expected);
    }

    #[test]
    fn redirect_uri_validation_enforces_https_or_loopback_and_host_allowlist() {
        assert!(validate_redirect_uri("https://example.com/oauth/callback", &[]).is_ok());
        assert!(validate_redirect_uri("http://localhost:8787/callback", &[]).is_ok());
        assert!(validate_redirect_uri("http://127.0.0.1:3000/cb", &[]).is_ok());
        assert!(validate_redirect_uri("http://evil.example/cb", &[]).is_err());
        assert!(validate_redirect_uri("javascript:alert(1)", &[]).is_err());
        assert!(validate_redirect_uri("https://example.com/cb#frag", &[]).is_err());
        assert!(validate_redirect_uri("https://user:pass@example.com/cb", &[]).is_err());

        let allow = vec!["trusted.example".to_string()];
        assert!(validate_redirect_uri("https://trusted.example/cb", &allow).is_ok());
        assert!(validate_redirect_uri("https://other.example/cb", &allow).is_err());
        assert!(validate_redirect_uri("http://localhost:3000/cb", &allow).is_ok());
    }

    #[test]
    fn token_signing_is_domain_separated_and_invalidated_by_passcode_rotation() {
        let claims = OAuthTokenClaims {
            sub: "admin".to_string(),
            typ: "access".to_string(),
            client_id: "nami_cli_1".to_string(),
            aud: "https://nami.example/mcp".to_string(),
            scope: OAUTH_SCOPE_ADMIN.to_string(),
            iat: Utc::now().timestamp(),
            exp: Utc::now().timestamp() + 3600,
            auth_time: Utc::now().timestamp(),
        };
        let tok = sign_token(&claims, ACCESS_TOKEN_PREFIX, "secret-1", PURPOSE_ACCESS).unwrap();
        assert!(verify_signed_token::<OAuthTokenClaims>(
            &tok,
            ACCESS_TOKEN_PREFIX,
            "secret-1",
            PURPOSE_ACCESS
        )
        .is_some());
        // Different passcode immediately revokes token
        assert!(verify_signed_token::<OAuthTokenClaims>(
            &tok,
            ACCESS_TOKEN_PREFIX,
            "secret-2",
            PURPOSE_ACCESS
        )
        .is_none());
        // Different purpose domain rejects token
        assert!(verify_signed_token::<OAuthTokenClaims>(
            &tok,
            ACCESS_TOKEN_PREFIX,
            "secret-1",
            PURPOSE_REFRESH
        )
        .is_none());
    }

    #[test]
    fn html_escaping_neutralizes_special_chars() {
        assert_eq!(
            escape_html(r#"<script>"x" & 'y'</script>"#),
            "&lt;script&gt;&quot;x&quot; &amp; &#x27;y&#x27;&lt;/script&gt;"
        );
    }

    #[test]
    fn append_query_params_handles_existing_query_and_skips_empty() {
        assert_eq!(
            append_query_params(
                "https://client.example/cb",
                &[
                    ("code", "abc"),
                    ("state", ""),
                    ("iss", "https://nami.example")
                ]
            ),
            "https://client.example/cb?code=abc&iss=https%3A%2F%2Fnami.example"
        );
        assert_eq!(
            append_query_params(
                "https://client.example/cb?mode=1",
                &[("code", "abc"), ("state", "s 1")]
            ),
            "https://client.example/cb?mode=1&code=abc&state=s%201"
        );
    }
}
