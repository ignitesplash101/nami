use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use nami_core::errors::{NamiError, Result};
use nami_core::traits::{AccessTokenProvider, JsonCache};

use crate::percent_encode_component;

pub const DEFAULT_GCS_API_BASE: &str = "https://storage.googleapis.com";
pub const GCS_TIMEOUT_SECONDS: u64 = 15;
const GCS_RETRY_DELAYS_MS: &[u64] = &[150, 400];

#[derive(Debug, Deserialize)]
struct GcsObjectMetadata {
    updated: Option<String>,
}

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status.is_server_error()
}

fn is_retryable_reqwest_err(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request()
}

/// Google Cloud Storage JSON cache implementing the 2-RTT TTL read protocol:
/// 1. `GET .../o/{obj}` metadata check (`updated` timestamp vs `ttl_hours`), returning `None`
///    on 404 or expiry with zero media download.
/// 2. `GET .../o/{obj}?alt=media` to download the JSON body only when fresh.
pub struct GcsJsonCache {
    client: reqwest::Client,
    bucket: String,
    prefix: String,
    auth: Arc<dyn AccessTokenProvider>,
    api_base: String,
    retry_delays_ms: Vec<u64>,
}

impl GcsJsonCache {
    pub fn new(
        bucket: impl Into<String>,
        prefix: impl Into<String>,
        auth: Arc<dyn AccessTokenProvider>,
    ) -> Result<Self> {
        Self::with_base_url(bucket, prefix, auth, DEFAULT_GCS_API_BASE)
    }

    pub fn with_base_url(
        bucket: impl Into<String>,
        prefix: impl Into<String>,
        auth: Arc<dyn AccessTokenProvider>,
        api_base: impl Into<String>,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(GCS_TIMEOUT_SECONDS))
            .build()
            .map_err(|e| NamiError::Config(format!("Failed to build GCS HTTP client: {e}")))?;
        Ok(Self {
            client,
            bucket: bucket.into(),
            prefix: prefix.into().trim_matches('/').to_string(),
            auth,
            api_base: api_base.into().trim_end_matches('/').to_string(),
            retry_delays_ms: GCS_RETRY_DELAYS_MS.to_vec(),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_retry_delays(mut self, delays_ms: Vec<u64>) -> Self {
        self.retry_delays_ms = delays_ms;
        self
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    pub fn object_name(&self, key: &str) -> String {
        if self.prefix.is_empty() {
            format!("{key}.json")
        } else {
            format!("{}/{key}.json", self.prefix)
        }
    }

    fn encoded_bucket(&self) -> String {
        percent_encode_component(&self.bucket)
    }

    fn encoded_object(&self, key: &str) -> String {
        percent_encode_component(&self.object_name(key))
    }

    async fn send_with_retries<F>(&self, op_name: &str, mut build: F) -> Result<reqwest::Response>
    where
        F: FnMut(&reqwest::Client, &str) -> reqwest::RequestBuilder,
    {
        let token = self.auth.access_token().await?;
        let total_attempts = 1 + self.retry_delays_ms.len();
        let mut last_err: Option<String> = None;

        for attempt in 0..total_attempts {
            let req = build(&self.client, &token);
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if is_retryable_status(status) && attempt + 1 < total_attempts {
                        let body = crate::read_text_limited(resp, 64 * 1024)
                            .await
                            .unwrap_or_default();
                        tracing::warn!(op = op_name, status = %status, body = %body, "Retryable object storage status");
                        last_err = Some(format!("HTTP {status}"));
                        tokio::time::sleep(Duration::from_millis(self.retry_delays_ms[attempt]))
                            .await;
                        continue;
                    }
                    return Ok(resp);
                }
                Err(err) => {
                    let safe_err = err.without_url();
                    if is_retryable_reqwest_err(&safe_err) && attempt + 1 < total_attempts {
                        last_err = Some(safe_err.to_string());
                        tokio::time::sleep(Duration::from_millis(self.retry_delays_ms[attempt]))
                            .await;
                        continue;
                    }
                    return Err(NamiError::Unavailable(format!(
                        "Object storage {op_name} request failed: {safe_err}"
                    )));
                }
            }
        }

        Err(NamiError::Unavailable(format!(
            "GCS {op_name} failed after retries: {}",
            last_err.unwrap_or_else(|| "unknown error".to_string())
        )))
    }

    /// Lightweight object-level list check (`maxResults=1`) for `/api/ready`.
    /// Uses `storage.objects.list` (granted by `roles/storage.objectAdmin`) rather than
    /// `storage.buckets.get` (which requires bucket-admin IAM).
    pub async fn ping(&self) -> Result<()> {
        let url = format!(
            "{}/storage/v1/b/{}/o?maxResults=1",
            self.api_base,
            self.encoded_bucket()
        );
        let resp = self
            .send_with_retries("ping", |client, token| client.get(&url).bearer_auth(token))
            .await?;
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else {
            let body = crate::read_text_limited(resp, 64 * 1024)
                .await
                .unwrap_or_default();
            tracing::warn!(status = %status, body = %body, "Object list ping failed");
            Err(NamiError::Unavailable(format!(
                "Object list ping failed with HTTP {status}"
            )))
        }
    }
}

#[async_trait]
impl JsonCache for GcsJsonCache {
    async fn get_json(&self, key: &str, ttl_hours: u64) -> Result<Option<Value>> {
        crate::validate_document_id(key)?;
        let obj_url = format!(
            "{}/storage/v1/b/{}/o/{}",
            self.api_base,
            self.encoded_bucket(),
            self.encoded_object(key)
        );

        // RTT 1: object metadata only (checks existence + TTL before downloading).
        let meta_resp = self
            .send_with_retries("metadata", |client, token| {
                client.get(&obj_url).bearer_auth(token)
            })
            .await?;
        if meta_resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !meta_resp.status().is_success() {
            let status = meta_resp.status();
            let body = crate::read_text_limited(meta_resp, 64 * 1024)
                .await
                .unwrap_or_default();
            tracing::warn!(status = %status, body = %body, "Object metadata read failed");
            return Err(NamiError::Unavailable(format!(
                "Object metadata read returned HTTP {status}"
            )));
        }

        let meta_bytes = crate::read_bytes_limited(meta_resp, 1024 * 1024)
            .await
            .map_err(|e| {
                NamiError::Unavailable(format!("Object metadata body read failed: {e}"))
            })?;
        let meta: GcsObjectMetadata = serde_json::from_slice(&meta_bytes).map_err(|e| {
            NamiError::Unavailable(format!("GCS metadata response JSON parse failed: {e}"))
        })?;
        let Some(updated_raw) = meta.updated else {
            return Ok(None);
        };
        let Ok(updated_dt) = DateTime::parse_from_rfc3339(&updated_raw) else {
            return Ok(None);
        };
        let updated_utc = updated_dt.with_timezone(&Utc);
        let safe_hours = ttl_hours.min((i64::MAX / 3600) as u64) as i64;
        let ttl = chrono::Duration::hours(safe_hours);
        if Utc::now() - updated_utc > ttl {
            return Ok(None);
        }

        // RTT 2: download media payload.
        let media_url = format!("{obj_url}?alt=media");
        let media_resp = self
            .send_with_retries("download", |client, token| {
                client.get(&media_url).bearer_auth(token)
            })
            .await?;
        if media_resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !media_resp.status().is_success() {
            let status = media_resp.status();
            let body = crate::read_text_limited(media_resp, 64 * 1024)
                .await
                .unwrap_or_default();
            tracing::warn!(status = %status, body = %body, "Object download failed");
            return Err(NamiError::Unavailable(format!(
                "Object download returned HTTP {status}"
            )));
        }

        let media_bytes = crate::read_bytes_limited(media_resp, crate::MAX_HTTP_BODY_BYTES)
            .await
            .map_err(|e| NamiError::Unavailable(format!("Object read failed: {e}")))?;
        let value: Value = serde_json::from_slice(&media_bytes)
            .map_err(|e| NamiError::Unavailable(format!("GCS JSON payload decode failed: {e}")))?;
        Ok(Some(value))
    }

    async fn put_json(&self, key: &str, data: &Value) -> Result<()> {
        crate::validate_document_id(key)?;
        let upload_url = format!(
            "{}/upload/storage/v1/b/{}/o?uploadType=media&name={}",
            self.api_base,
            self.encoded_bucket(),
            self.encoded_object(key)
        );
        let payload = serde_json::to_vec(data)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize cache JSON: {e}")))?;

        let resp = self
            .send_with_retries("upload", |client, token| {
                client
                    .post(&upload_url)
                    .bearer_auth(token)
                    .header("Content-Type", "application/json")
                    .body(payload.clone())
            })
            .await?;
        if resp.status().is_success() {
            Ok(())
        } else {
            let status = resp.status();
            let body = crate::read_text_limited(resp, 64 * 1024)
                .await
                .unwrap_or_default();
            tracing::warn!(status = %status, body = %body, "Object storage upload failed");
            Err(NamiError::Unavailable(format!(
                "Object storage upload returned HTTP {status}"
            )))
        }
    }

    async fn delete(&self, key: &str) -> Result<()> {
        crate::validate_document_id(key)?;
        let obj_url = format!(
            "{}/storage/v1/b/{}/o/{}",
            self.api_base,
            self.encoded_bucket(),
            self.encoded_object(key)
        );
        let resp = self
            .send_with_retries("delete", |client, token| {
                client.delete(&obj_url).bearer_auth(token)
            })
            .await?;
        if resp.status().is_success() || resp.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            let status = resp.status();
            let body = crate::read_text_limited(resp, 64 * 1024)
                .await
                .unwrap_or_default();
            tracing::warn!(status = %status, body = %body, "Object storage delete failed");
            Err(NamiError::Unavailable(format!(
                "Object storage delete returned HTTP {status}"
            )))
        }
    }

    fn uses_hot_lru(&self) -> bool {
        true
    }
}

/// Thread-safe in-memory JSON cache double for unit and integration tests.
#[derive(Debug, Clone, Default)]
pub struct InMemoryCache {
    store: Arc<RwLock<HashMap<String, Value>>>,
}

impl InMemoryCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.store.read().expect("in-memory cache lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.store
            .read()
            .expect("in-memory cache lock")
            .contains_key(key)
    }

    pub fn get_sync(&self, key: &str) -> Option<Value> {
        self.store
            .read()
            .expect("in-memory cache lock")
            .get(key)
            .cloned()
    }

    pub fn put_sync(&self, key: impl Into<String>, value: Value) {
        self.store
            .write()
            .expect("in-memory cache lock")
            .insert(key.into(), value);
    }

    pub fn clear(&self) {
        self.store.write().expect("in-memory cache lock").clear();
    }
}

#[async_trait]
impl JsonCache for InMemoryCache {
    async fn get_json(&self, key: &str, _ttl_hours: u64) -> Result<Option<Value>> {
        Ok(self
            .store
            .read()
            .expect("in-memory cache lock")
            .get(key)
            .cloned())
    }

    async fn put_json(&self, key: &str, data: &Value) -> Result<()> {
        self.store
            .write()
            .expect("in-memory cache lock")
            .insert(key.to_string(), data.clone());
        Ok(())
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.store
            .write()
            .expect("in-memory cache lock")
            .remove(key);
        Ok(())
    }

    fn uses_hot_lru(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcp_auth::StaticTokenProvider;
    use crate::test_http::{MockResponse, MockServer};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[tokio::test]
    async fn gcs_two_rtt_fresh_read_and_url_encoding() {
        let requests = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let reqs_srv = requests.clone();
        let fresh_ts = (Utc::now() - chrono::Duration::minutes(5)).to_rfc3339();

        let server = MockServer::start(move |req| {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer tok-123")
            );
            reqs_srv
                .lock()
                .unwrap()
                .push((req.method.clone(), req.path.clone()));
            if req.path == "/storage/v1/b/test-bucket/o/scenario_cache%2Fabc.json" {
                MockResponse::json(200, serde_json::json!({ "updated": fresh_ts }))
            } else if req.path == "/storage/v1/b/test-bucket/o/scenario_cache%2Fabc.json?alt=media"
            {
                MockResponse::json(200, serde_json::json!({ "total_pnl": -0.25 }))
            } else {
                MockResponse::text(404, "not found")
            }
        })
        .await;

        let auth = Arc::new(StaticTokenProvider::new("tok-123"));
        let cache =
            GcsJsonCache::with_base_url("test-bucket", "scenario_cache", auth, server.base_url())
                .unwrap();
        assert!(cache.uses_hot_lru());

        let got = cache.get_json("abc", 24).await.unwrap();
        assert_eq!(got, Some(serde_json::json!({ "total_pnl": -0.25 })));

        let log = requests.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(
            log[0],
            (
                "GET".to_string(),
                "/storage/v1/b/test-bucket/o/scenario_cache%2Fabc.json".to_string()
            )
        );
        assert_eq!(
            log[1],
            (
                "GET".to_string(),
                "/storage/v1/b/test-bucket/o/scenario_cache%2Fabc.json?alt=media".to_string()
            )
        );
    }

    #[tokio::test]
    async fn gcs_expired_or_missing_updated_skips_media_download() {
        let downloads = Arc::new(AtomicUsize::new(0));
        let dl_srv = downloads.clone();
        let stale_ts = (Utc::now() - chrono::Duration::hours(30)).to_rfc3339();

        let server = MockServer::start(move |req| {
            if req.path.contains("alt=media") {
                dl_srv.fetch_add(1, Ordering::SeqCst);
                return MockResponse::json(200, serde_json::json!({ "bad": true }));
            }
            if req.path.contains("expired.json") {
                MockResponse::json(200, serde_json::json!({ "updated": stale_ts }))
            } else if req.path.contains("no_ts.json") {
                MockResponse::json(200, serde_json::json!({ "name": "no_ts.json" }))
            } else {
                MockResponse::text(404, "missing")
            }
        })
        .await;

        let auth = Arc::new(StaticTokenProvider::new("tok"));
        let cache =
            GcsJsonCache::with_base_url("test-bucket", "unit", auth, server.base_url()).unwrap();

        assert_eq!(cache.get_json("expired", 24).await.unwrap(), None);
        assert_eq!(cache.get_json("no_ts", 24).await.unwrap(), None);
        assert_eq!(cache.get_json("absent", 24).await.unwrap(), None);
        assert_eq!(downloads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn gcs_put_delete_ping_and_transient_retry() {
        let upload_attempts = Arc::new(AtomicUsize::new(0));
        let up_srv = upload_attempts.clone();

        let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
            (
                "POST",
                "/upload/storage/v1/b/test-bucket/o?uploadType=media&name=market_data%2Fk1.json",
            ) => {
                assert_eq!(
                    req.headers.get("content-type").map(String::as_str),
                    Some("application/json")
                );
                let n = up_srv.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    MockResponse::text(503, "transient")
                } else {
                    MockResponse::json(200, serde_json::json!({ "name": "market_data/k1.json" }))
                }
            }
            ("DELETE", "/storage/v1/b/test-bucket/o/market_data%2Fmissing.json") => {
                MockResponse::text(404, "not found")
            }
            ("DELETE", "/storage/v1/b/test-bucket/o/market_data%2Fk1.json") => {
                MockResponse::text(204, "")
            }
            ("GET", "/storage/v1/b/test-bucket/o?maxResults=1") => {
                MockResponse::json(200, serde_json::json!({ "kind": "storage#objects" }))
            }
            _ => MockResponse::text(400, "unexpected"),
        })
        .await;

        let auth = Arc::new(StaticTokenProvider::new("tok"));
        let cache =
            GcsJsonCache::with_base_url("test-bucket", "market_data", auth, server.base_url())
                .unwrap()
                .with_retry_delays(vec![0, 0]);

        cache
            .put_json("k1", &serde_json::json!({ "ok": 1 }))
            .await
            .unwrap();
        assert_eq!(upload_attempts.load(Ordering::SeqCst), 2);

        cache.delete("missing").await.unwrap();
        cache.delete("k1").await.unwrap();
        cache.ping().await.unwrap();
    }

    #[tokio::test]
    async fn in_memory_cache_round_trip() {
        let cache = InMemoryCache::new();
        assert!(!cache.uses_hot_lru());
        assert_eq!(cache.get_json("a", 24).await.unwrap(), None);
        cache
            .put_json("a", &serde_json::json!({ "x": 42 }))
            .await
            .unwrap();
        assert_eq!(
            cache.get_json("a", 24).await.unwrap(),
            Some(serde_json::json!({ "x": 42 }))
        );
        cache.delete("a").await.unwrap();
        assert_eq!(cache.get_json("a", 24).await.unwrap(), None);
    }
}
