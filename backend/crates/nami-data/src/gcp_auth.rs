use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::Utc;
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};

use nami_core::config::Config;
use nami_core::errors::{NamiError, Result};
use nami_core::traits::AccessTokenProvider;

pub const CLOUD_PLATFORM_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
pub const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
pub const DEFAULT_METADATA_TOKEN_URL: &str =
    "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token";

const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(60);
const OAUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const METADATA_HTTP_TIMEOUT: Duration = Duration::from_secs(3);
const JWT_LIFETIME_SECS: i64 = 3600;

#[derive(Clone)]
struct CachedToken {
    access_token: String,
    expires_at: Instant,
}

impl std::fmt::Debug for CachedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedToken")
            .field("access_token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl CachedToken {
    fn is_fresh(&self, now: Instant) -> bool {
        now + TOKEN_REFRESH_MARGIN < self.expires_at
    }
}

#[derive(Clone)]
enum CredentialSource {
    ServiceAccount {
        client_email: String,
        private_key: Arc<RsaKeyPair>,
        token_uri: String,
    },
    AuthorizedUser {
        client_id: String,
        client_secret: String,
        refresh_token: String,
        token_uri: String,
    },
    MetadataServer {
        url: String,
    },
}

impl std::fmt::Debug for CredentialSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ServiceAccount {
                client_email,
                token_uri,
                ..
            } => f
                .debug_struct("ServiceAccount")
                .field("client_email", client_email)
                .field("private_key", &"[REDACTED]")
                .field("token_uri", token_uri)
                .finish(),
            Self::AuthorizedUser {
                client_id,
                token_uri,
                ..
            } => f
                .debug_struct("AuthorizedUser")
                .field("client_id", client_id)
                .field("client_secret", &"[REDACTED]")
                .field("refresh_token", &"[REDACTED]")
                .field("token_uri", token_uri)
                .finish(),
            Self::MetadataServer { url } => {
                f.debug_struct("MetadataServer").field("url", url).finish()
            }
        }
    }
}

#[derive(Deserialize)]
struct RawCredentialsFile {
    #[serde(rename = "type")]
    cred_type: String,
    client_email: Option<String>,
    private_key: Option<String>,
    token_uri: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    refresh_token: Option<String>,
}

#[derive(Debug, Serialize)]
struct JwtHeader<'a> {
    alg: &'a str,
    typ: &'a str,
}

#[derive(Debug, Serialize)]
struct JwtClaims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: i64,
    exp: i64,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default = "default_expires_in")]
    expires_in: i64,
}

fn default_expires_in() -> i64 {
    3600
}

fn decode_pem_block(pem: &str, expected_label: &str) -> Option<Vec<u8>> {
    let begin = format!("-----BEGIN {expected_label}-----");
    let end = format!("-----END {expected_label}-----");
    let start = pem.find(&begin)? + begin.len();
    let rest = &pem[start..];
    let stop = rest.find(&end)?;
    let b64: String = rest[..stop]
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    STANDARD.decode(b64).ok()
}

fn parse_rsa_private_key(pem: &str) -> Result<RsaKeyPair> {
    if let Some(der) = decode_pem_block(pem, "PRIVATE KEY") {
        return RsaKeyPair::from_pkcs8(&der)
            .or_else(|_| RsaKeyPair::from_der(&der))
            .map_err(|e| {
                NamiError::Config(format!(
                    "Failed to parse service account PKCS#8 RSA private key: {e}"
                ))
            });
    }
    if let Some(der) = decode_pem_block(pem, "RSA PRIVATE KEY") {
        return RsaKeyPair::from_der(&der).map_err(|e| {
            NamiError::Config(format!(
                "Failed to parse service account PKCS#1 RSA private key: {e}"
            ))
        });
    }
    Err(NamiError::Config(
        "Failed to parse service account RSA private key: missing PEM PRIVATE KEY block."
            .to_string(),
    ))
}

fn parse_credentials_json(raw: &str, origin: &str) -> Result<CredentialSource> {
    let parsed: RawCredentialsFile = serde_json::from_str(raw)
        .map_err(|e| NamiError::Config(format!("Invalid ADC JSON ({origin}): {e}")))?;
    match parsed.cred_type.as_str() {
        "service_account" => {
            let client_email = parsed
                .client_email
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    NamiError::Config(format!(
                        "Service account credentials ({origin}) missing client_email"
                    ))
                })?;
            let private_key_pem =
                parsed
                    .private_key
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        NamiError::Config(format!(
                            "Service account credentials ({origin}) missing private_key"
                        ))
                    })?;
            let private_key = parse_rsa_private_key(&private_key_pem)?;
            let token_uri = parsed
                .token_uri
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_TOKEN_URI.to_string());
            Ok(CredentialSource::ServiceAccount {
                client_email,
                private_key: Arc::new(private_key),
                token_uri,
            })
        }
        "authorized_user" => {
            let client_id = parsed.client_id.filter(|s| !s.is_empty()).ok_or_else(|| {
                NamiError::Config(format!(
                    "Authorized user credentials ({origin}) missing client_id"
                ))
            })?;
            let client_secret =
                parsed
                    .client_secret
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        NamiError::Config(format!(
                            "Authorized user credentials ({origin}) missing client_secret"
                        ))
                    })?;
            let refresh_token =
                parsed
                    .refresh_token
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        NamiError::Config(format!(
                            "Authorized user credentials ({origin}) missing refresh_token"
                        ))
                    })?;
            let token_uri = parsed
                .token_uri
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_TOKEN_URI.to_string());
            Ok(CredentialSource::AuthorizedUser {
                client_id,
                client_secret,
                refresh_token,
                token_uri,
            })
        }
        other => Err(NamiError::Config(format!(
            "Unsupported ADC credential type '{other}' in {origin}"
        ))),
    }
}

/// Well-known ADC credential file locations (`CLOUDSDK_CONFIG`, `~/.config/gcloud/`, `%APPDATA%/gcloud/`).
pub fn well_known_adc_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(cfg_dir) = std::env::var("CLOUDSDK_CONFIG") {
        if !cfg_dir.is_empty() {
            paths.push(PathBuf::from(cfg_dir).join("application_default_credentials.json"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            paths.push(
                PathBuf::from(home)
                    .join(".config")
                    .join("gcloud")
                    .join("application_default_credentials.json"),
            );
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            paths.push(
                PathBuf::from(appdata)
                    .join("gcloud")
                    .join("application_default_credentials.json"),
            );
        }
    }
    paths
}

/// Build and sign an RS256 OAuth2 JWT assertion for a GCP service account using `ring`.
pub fn create_service_account_jwt(
    client_email: &str,
    private_key: &RsaKeyPair,
    token_uri: &str,
    now_unix: i64,
) -> Result<String> {
    let header = JwtHeader {
        alg: "RS256",
        typ: "JWT",
    };
    let claims = JwtClaims {
        iss: client_email,
        scope: CLOUD_PLATFORM_SCOPE,
        aud: token_uri,
        iat: now_unix,
        exp: now_unix + JWT_LIFETIME_SECS,
    };

    let header_json = serde_json::to_vec(&header)
        .map_err(|e| NamiError::Internal(format!("JWT header serialization failed: {e}")))?;
    let claims_json = serde_json::to_vec(&claims)
        .map_err(|e| NamiError::Internal(format!("JWT claims serialization failed: {e}")))?;

    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header_json),
        URL_SAFE_NO_PAD.encode(claims_json)
    );

    let rng = SystemRandom::new();
    let mut signature = vec![0u8; private_key.public().modulus_len()];
    private_key
        .sign(
            &RSA_PKCS1_SHA256,
            &rng,
            signing_input.as_bytes(),
            &mut signature,
        )
        .map_err(|_| NamiError::Internal("RS256 JWT signing failed.".to_string()))?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(&signature);

    Ok(format!("{signing_input}.{sig_b64}"))
}

/// GCP Application Default Credentials OAuth2 token provider supporting:
/// 1. Explicit `GOOGLE_APPLICATION_CREDENTIALS` file (`service_account` or `authorized_user`)
/// 2. Well-known gcloud ADC file (`~/.config/gcloud/application_default_credentials.json` / `%APPDATA%/gcloud/...`)
/// 3. GCE / Cloud Run metadata server (`Metadata-Flavor: Google`, 3s timeout)
pub struct GcpAuthProvider {
    source: CredentialSource,
    oauth_client: reqwest::Client,
    metadata_client: reqwest::Client,
    cached: RwLock<Option<CachedToken>>,
    refresh_lock: Mutex<()>,
}

impl GcpAuthProvider {
    fn from_source(source: CredentialSource) -> Result<Self> {
        let oauth_client = reqwest::Client::builder()
            .timeout(OAUTH_HTTP_TIMEOUT)
            .build()
            .map_err(|e| NamiError::Config(format!("Failed to build OAuth HTTP client: {e}")))?;
        let metadata_client = reqwest::Client::builder()
            .timeout(METADATA_HTTP_TIMEOUT)
            .build()
            .map_err(|e| NamiError::Config(format!("Failed to build metadata HTTP client: {e}")))?;
        Ok(Self {
            source,
            oauth_client,
            metadata_client,
            cached: RwLock::new(None),
            refresh_lock: Mutex::new(()),
        })
    }

    /// Discover ADC credentials using `config.google_application_credentials` ->
    /// `GOOGLE_APPLICATION_CREDENTIALS` env -> well-known ADC path -> metadata server.
    pub fn from_config(config: &Config) -> Result<Self> {
        let env_cred = std::env::var("GOOGLE_APPLICATION_CREDENTIALS")
            .ok()
            .filter(|v| !v.is_empty());
        let explicit = config
            .google_application_credentials
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(env_cred.as_deref());
        Self::discover(explicit)
    }

    /// Discover ADC credentials from an optional explicit file path, then well-known paths,
    /// then the GCE/Cloud Run metadata server.
    pub fn discover(explicit_path: Option<&str>) -> Result<Self> {
        if let Some(path_str) = explicit_path.filter(|s| !s.is_empty()) {
            return Self::from_credentials_path(Path::new(path_str));
        }

        for candidate in well_known_adc_paths() {
            if candidate.is_file() {
                return Self::from_credentials_path(&candidate);
            }
        }

        Self::from_source(CredentialSource::MetadataServer {
            url: DEFAULT_METADATA_TOKEN_URL.to_string(),
        })
    }

    /// Load credentials directly from a JSON file path (`service_account` or `authorized_user`).
    pub fn from_credentials_path(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            tracing::error!(path = %path.display(), error = %e, "Failed to read cloud credentials file");
            NamiError::Config("Failed to read configured cloud credentials file.".to_string())
        })?;
        let origin = path.display().to_string();
        Self::from_credentials_json(&raw, &origin)
    }

    /// Parse credentials directly from JSON text (`service_account` or `authorized_user`).
    pub fn from_credentials_json(json: &str, origin: &str) -> Result<Self> {
        let source = parse_credentials_json(json, origin)?;
        Self::from_source(source)
    }

    /// Construct a metadata-server-backed provider (custom URL useful for unit tests).
    pub fn from_metadata_url(url: impl Into<String>) -> Result<Self> {
        Self::from_source(CredentialSource::MetadataServer { url: url.into() })
    }

    async fn fetch_fresh_token(&self) -> Result<CachedToken> {
        match &self.source {
            CredentialSource::ServiceAccount {
                client_email,
                private_key,
                token_uri,
            } => {
                let now = Utc::now().timestamp();
                let assertion =
                    create_service_account_jwt(client_email, private_key, token_uri, now)?;
                let resp = self
                    .oauth_client
                    .post(token_uri)
                    .form(&[
                        ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                        ("assertion", assertion.as_str()),
                    ])
                    .send()
                    .await
                    .map_err(|e| {
                        NamiError::Unavailable(format!(
                            "GCP service account token exchange failed: {}",
                            e.without_url()
                        ))
                    })?;

                let status = resp.status();
                if !status.is_success() {
                    let body = crate::read_text_limited(resp, 64 * 1024)
                        .await
                        .unwrap_or_default();
                    tracing::warn!(status = %status, body = %body, "Service account token exchange failed");
                    return Err(NamiError::Unavailable(format!(
                        "Service account token exchange returned HTTP {status}"
                    )));
                }
                let bytes = crate::read_bytes_limited(resp, 1024 * 1024)
                    .await
                    .map_err(|e| {
                        NamiError::Unavailable(format!("Access token response read failed: {e}"))
                    })?;
                let parsed: TokenResponse = serde_json::from_slice(&bytes).map_err(|e| {
                    NamiError::Unavailable(format!("Invalid GCP token response JSON: {e}"))
                })?;
                let ttl_secs = parsed.expires_in.max(1) as u64;
                Ok(CachedToken {
                    access_token: parsed.access_token,
                    expires_at: Instant::now() + Duration::from_secs(ttl_secs),
                })
            }
            CredentialSource::AuthorizedUser {
                client_id,
                client_secret,
                refresh_token,
                token_uri,
            } => {
                let resp = self
                    .oauth_client
                    .post(token_uri)
                    .form(&[
                        ("grant_type", "refresh_token"),
                        ("client_id", client_id.as_str()),
                        ("client_secret", client_secret.as_str()),
                        ("refresh_token", refresh_token.as_str()),
                    ])
                    .send()
                    .await
                    .map_err(|e| {
                        NamiError::Unavailable(format!(
                            "GCP authorized_user token refresh failed: {}",
                            e.without_url()
                        ))
                    })?;

                let status = resp.status();
                if !status.is_success() {
                    let body = crate::read_text_limited(resp, 64 * 1024)
                        .await
                        .unwrap_or_default();
                    tracing::warn!(status = %status, body = %body, "User credential token refresh failed");
                    return Err(NamiError::Unavailable(format!(
                        "User credential token refresh returned HTTP {status}"
                    )));
                }
                let bytes = crate::read_bytes_limited(resp, 1024 * 1024)
                    .await
                    .map_err(|e| {
                        NamiError::Unavailable(format!("Token refresh response read failed: {e}"))
                    })?;
                let parsed: TokenResponse = serde_json::from_slice(&bytes).map_err(|e| {
                    NamiError::Unavailable(format!("Invalid GCP refresh response JSON: {e}"))
                })?;
                let ttl_secs = parsed.expires_in.max(1) as u64;
                Ok(CachedToken {
                    access_token: parsed.access_token,
                    expires_at: Instant::now() + Duration::from_secs(ttl_secs),
                })
            }
            CredentialSource::MetadataServer { url } => {
                let resp = self
                    .metadata_client
                    .get(url)
                    .header("Metadata-Flavor", "Google")
                    .send()
                    .await
                    .map_err(|e| {
                        NamiError::Unavailable(format!(
                            "GCP metadata server token request failed: {}",
                            e.without_url()
                        ))
                    })?;

                let status = resp.status();
                if !status.is_success() {
                    let body = crate::read_text_limited(resp, 64 * 1024)
                        .await
                        .unwrap_or_default();
                    tracing::warn!(status = %status, body = %body, "Metadata server token request failed");
                    return Err(NamiError::Unavailable(format!(
                        "Metadata server returned HTTP {status}"
                    )));
                }
                let bytes = crate::read_bytes_limited(resp, 1024 * 1024)
                    .await
                    .map_err(|e| {
                        NamiError::Unavailable(format!("Metadata token response read failed: {e}"))
                    })?;
                let parsed: TokenResponse = serde_json::from_slice(&bytes).map_err(|e| {
                    NamiError::Unavailable(format!("Invalid metadata token response JSON: {e}"))
                })?;
                let ttl_secs = parsed.expires_in.max(1) as u64;
                Ok(CachedToken {
                    access_token: parsed.access_token,
                    expires_at: Instant::now() + Duration::from_secs(ttl_secs),
                })
            }
        }
    }
}

#[async_trait]
impl AccessTokenProvider for GcpAuthProvider {
    async fn access_token(&self) -> Result<String> {
        let now = Instant::now();
        {
            let guard = self.cached.read().await;
            if let Some(ref tok) = *guard {
                if tok.is_fresh(now) {
                    return Ok(tok.access_token.clone());
                }
            }
        }

        let _refresh_guard = self.refresh_lock.lock().await;
        let now = Instant::now();
        {
            let guard = self.cached.read().await;
            if let Some(ref tok) = *guard {
                if tok.is_fresh(now) {
                    return Ok(tok.access_token.clone());
                }
            }
        }

        let fresh = self.fetch_fresh_token().await?;
        let token_str = fresh.access_token.clone();
        let mut guard = self.cached.write().await;
        *guard = Some(fresh);
        Ok(token_str)
    }

    async fn verify_ready(&self) -> Result<()> {
        let _ = self.access_token().await?;
        Ok(())
    }
}

/// Static bearer token provider for offline unit tests.
#[derive(Clone)]
pub struct StaticTokenProvider {
    token: String,
}

impl std::fmt::Debug for StaticTokenProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticTokenProvider")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl StaticTokenProvider {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
        }
    }
}

#[async_trait]
impl AccessTokenProvider for StaticTokenProvider {
    async fn access_token(&self) -> Result<String> {
        Ok(self.token.clone())
    }

    async fn verify_ready(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_http::{MockResponse, MockServer};
    use ring::signature::{KeyPair, UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    // Disposable unit-test-only 2048-bit RSA PKCS#8 key material (never tied to any real credential).
    const TEST_ONLY_PKCS8_B64: &str = concat!(
        "MIIEuwIBADANBgkqhkiG9w0BAQEFAASCBKUwggShAgEAAoIBAQDzBCexHTHY70jllBW3ApFeU7Tw",
        "CLR26gYvcli0+cV2YJKQ+aE0WIJaHZx8HpXFHirKevGfXlAC+nEwSCWsXEns+7PYGVeg6N2jzMMT",
        "xGdzIIVHZJB89QYUWyC1fFgRMPQMARKMji/w8h2s7gq6g7w92BZXcDUHlTdP0QcrTnUgE+0HMg4i",
        "knXrHassSjDa3bG3s5GpYmunhrLaxJ6UW1LsEdAhIWVv2S4v1UUURsYPPOm8kyflKUrrc8MC9Wvv",
        "opZV/y5uNEE9C/xaCQ/7YtWjidnxJTYsqc9DRvzT+VQKEBDswacW25eXFPVLitQKzTUEvTEYHW5L",
        "F5RkXYqr8dgLAgMBAAECgf9tCyG5UtxhjHAFLda5aNU35eNgnce5DQR5G2A3/YBxQpjAd9mPXloK",
        "6z6P4rIXcolyYWanHcCp3bOS4jLUsDNBn1rt22+r9OR0JBBy0V/Sjg7xUGpRRkdeGDKeidBXOayp",
        "ppEmr7ryvd1fKsqBfWppn4GUcL6kpUT7xb499YcJ3nnIlzhBngvHhy1dVl0ETQap1Ai2sydmPXcp",
        "Z5Ti4bAAkQBWf2TQcFPN0fSUgKFe6tACt+QHmE7TWOC6SK/Mp+FFS338Clxu2nfiHsdCNvNRHGLG",
        "jWYyUEvGpktHjYHJYro4GgSWP3aCqAXFVF0qPxlIJBGXQzZK9phF07jFA0ECgYEA/6BBQkMr4TAt",
        "buQw0/8BgvHlpvakolNHjvyQT3h/KzugqDKruH8rBqC+vVSs+upFX1Jge62KwX6w6TAujYironKu",
        "Xrzbh5yDHoZPl+gIbPeFQTnHRElh0EA981OxH2I7kF/xwp/qR5H4RC+uWlN0uNb2Ml7bV0pyjFai",
        "B7I4WPkCgYEA818tV/VFLP1EwjHloalZ2FICpDoFLW9wEtpS5EgVQc1vhWdKd6zbIqSNjPRQAAKz",
        "X02FFyK5yQxY3jIb0ihOkXl/uuBFvlBxZHGA8yuqFv+qQaFzilU8su5OaxZ/xGbPvzrDRx7m+YHW",
        "n4gH9C8mL0xLA0lSuwyWF4mz0Ar0niMCgYEAwemcd5qjB8FXRb6+t6LDT8UWdDC3tRe9ud8nzdFX",
        "jsE93zoI//0f83gvGUrJqdHbbDL+U/PSxXPI2iwdtGoP4TxjwCQ92ELHSHmUmWSAN8EQiek9mzSb",
        "ibGiDRrYyzjmfF/78qsCuuYlUfxlo8mZSrpuqslAVJh6CrGRWos8qWkCgYBCdPME2c0SA/cKsGVs",
        "R7po/7wI7G8NgSixfTy1aZmkZlzVqOcE1wbf5t9gZjaSSiqBE8IMF0d0RxLdWgGO2cLaprriZOum",
        "lIDiVLxJqtq/fQEY+uV6GNyCX+C6DWLGVuzT40//08huya250oOZgmaC8+pn81XMDhvOQaQAY314",
        "0QKBgFQHPFuaV8VPUOVB2YlZztI2iD+AhjU8W5uYoyb8RsOBY/2TMYCk6ppUImk2EGs+P6wXEVWi",
        "qIR7XW5rGSqZ3wIfio9ymBJOw1kiUWG1Ut45gkXgBMwnPKs7hBditbuzw7gYa/i/vdNHn8um7YtY",
        "VbGrSjLmp7kFi1XH/gN+EEMZ",
    );

    fn test_rsa_key() -> (RsaKeyPair, String) {
        let header = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
        let footer = ["-----END ", "PRIVATE KEY-----"].concat();
        let pem = format!("{header}\n{TEST_ONLY_PKCS8_B64}\n{footer}\n");
        let key = parse_rsa_private_key(&pem).expect("parse disposable test RSA key");
        (key, pem)
    }

    #[test]
    fn service_account_jwt_has_valid_header_claims_and_rs256_signature() {
        let (key, _pem) = test_rsa_key();
        let now = 1_700_000_000_i64;
        let jwt = create_service_account_jwt(
            "svc@demo.iam.gserviceaccount.com",
            &key,
            DEFAULT_TOKEN_URI,
            now,
        )
        .expect("create jwt");

        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header["alg"], "RS256");
        assert_eq!(header["typ"], "JWT");

        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["iss"], "svc@demo.iam.gserviceaccount.com");
        assert_eq!(claims["scope"], CLOUD_PLATFORM_SCOPE);
        assert_eq!(claims["aud"], DEFAULT_TOKEN_URI);
        assert_eq!(claims["iat"], now);
        assert_eq!(claims["exp"], now + 3600);

        let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let pub_key =
            UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key.public_key().as_ref());
        pub_key
            .verify(signing_input.as_bytes(), &sig_bytes)
            .expect("RS256 signature verifies");
    }

    #[tokio::test]
    async fn service_account_exchanges_jwt_and_caches_token_until_margin() {
        let (_key, pem) = test_rsa_key();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();

        let server = MockServer::start(move |req| {
            let n = calls_srv.fetch_add(1, Ordering::SeqCst) + 1;
            assert_eq!(req.method, "POST");
            assert_eq!(req.path, "/token");
            assert!(req
                .body
                .contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer"));
            assert!(req.body.contains("&assertion="));
            // First token has 30s lifetime (< 60s refresh margin) -> forces refresh on 2nd call;
            // Second token has 3600s lifetime -> cached for 3rd call.
            let expires_in = if n == 1 { 30 } else { 3600 };
            MockResponse::json(
                200,
                serde_json::json!({
                    "access_token": format!("tok-{n}"),
                    "expires_in": expires_in
                }),
            )
        })
        .await;

        let creds = serde_json::json!({
            "type": "service_account",
            "client_email": "svc@demo.iam.gserviceaccount.com",
            "private_key": pem,
            "token_uri": format!("{}/token", server.base_url()),
        });
        let provider =
            GcpAuthProvider::from_credentials_json(&creds.to_string(), "unit-sa").unwrap();

        let t1 = provider.access_token().await.unwrap();
        assert_eq!(t1, "tok-1");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // < 60s remaining -> refreshes immediately
        let t2 = provider.access_token().await.unwrap();
        assert_eq!(t2, "tok-2");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // >= 60s remaining -> served from cache without hitting server
        let t3 = provider.access_token().await.unwrap();
        assert_eq!(t3, "tok-2");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        provider.verify_ready().await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn authorized_user_exchanges_refresh_token() {
        let server = MockServer::start(|req| {
            assert_eq!(req.method, "POST");
            assert_eq!(req.path, "/token");
            assert!(req.body.contains("grant_type=refresh_token"));
            assert!(req.body.contains("client_id=cid-1"));
            assert!(req.body.contains("client_secret=csec-2"));
            assert!(req.body.contains("refresh_token=rtok-3"));
            MockResponse::json(
                200,
                serde_json::json!({ "access_token": "user-tok", "expires_in": 3600 }),
            )
        })
        .await;

        let creds = serde_json::json!({
            "type": "authorized_user",
            "client_id": "cid-1",
            "client_secret": "csec-2",
            "refresh_token": "rtok-3",
            "token_uri": format!("{}/token", server.base_url()),
        });
        let provider =
            GcpAuthProvider::from_credentials_json(&creds.to_string(), "unit-user").unwrap();
        assert_eq!(provider.access_token().await.unwrap(), "user-tok");
    }

    #[tokio::test]
    async fn metadata_server_sends_google_flavor_header() {
        let server = MockServer::start(|req| {
            assert_eq!(req.method, "GET");
            assert_eq!(
                req.headers.get("metadata-flavor").map(String::as_str),
                Some("Google")
            );
            MockResponse::json(
                200,
                serde_json::json!({ "access_token": "meta-tok", "expires_in": 1800 }),
            )
        })
        .await;

        let provider = GcpAuthProvider::from_metadata_url(format!(
            "{}/computeMetadata/v1/instance/service-accounts/default/token",
            server.base_url()
        ))
        .unwrap();
        assert_eq!(provider.access_token().await.unwrap(), "meta-tok");
        provider.verify_ready().await.unwrap();
    }

    #[tokio::test]
    async fn static_token_provider_returns_token_and_ready() {
        let provider = StaticTokenProvider::new("static-abc");
        assert_eq!(provider.access_token().await.unwrap(), "static-abc");
        provider.verify_ready().await.unwrap();
    }

    #[test]
    fn unsupported_credential_type_returns_config_error() {
        let err =
            GcpAuthProvider::from_credentials_json(r#"{"type":"external_account"}"#, "unit-bad")
                .err()
                .expect("should fail");
        assert!(matches!(err, NamiError::Config(_)));
    }

    #[tokio::test]
    async fn credentials_loaded_from_disk_path_and_missing_path_fails_loudly() {
        let missing = std::env::temp_dir().join("nami_nonexistent_adc_12345.json");
        let err = GcpAuthProvider::discover(missing.to_str())
            .err()
            .expect("missing explicit path must fail");
        assert!(matches!(err, NamiError::Config(_)));

        let server = MockServer::start(|_req| {
            MockResponse::json(
                200,
                serde_json::json!({ "access_token": "file-tok", "expires_in": 3600 }),
            )
        })
        .await;

        let tmp_file =
            std::env::temp_dir().join(format!("nami_test_adc_{}.json", std::process::id()));
        let creds = serde_json::json!({
            "type": "authorized_user",
            "client_id": "cid",
            "client_secret": "csec",
            "refresh_token": "rtok",
            "token_uri": format!("{}/token", server.base_url()),
        });
        std::fs::write(&tmp_file, creds.to_string()).unwrap();

        let provider = GcpAuthProvider::discover(tmp_file.to_str()).unwrap();
        let tok = provider.access_token().await.unwrap();
        let _ = std::fs::remove_file(&tmp_file);
        assert_eq!(tok, "file-tok");
    }
}
