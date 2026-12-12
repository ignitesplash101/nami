use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Number, Value};

use nami_core::errors::{NamiError, Result};
use nami_core::schemas::{
    AuditEntry, DailyUsageDoc, OAuthAuthCodeRecord, OAuthClientRecord, PortfolioSnapshotRecord,
    PurgeResponse, SavedPortfolioRecord, SavedScenarioListItem, SavedScenarioRecord,
    SharedSnapshotRecord,
};
use nami_core::traits::{AccessTokenProvider, PersistenceStore};

use crate::{
    percent_encode_component, read_bytes_limited, read_text_limited, validate_document_id,
    MAX_HTTP_BODY_BYTES,
};

pub const DEFAULT_FIRESTORE_API_BASE: &str = "https://firestore.googleapis.com";
/// Safety margin under Firestore's 1 MB document limit.
pub const MAX_FIRESTORE_DOC_BYTES: usize = 900_000;
/// Under Firestore's 500-op commit batch ceiling.
pub const BATCH_LIMIT: usize = 450;
/// Defensive ceiling on paginated collection scans in `list_all_documents` (200 * 300 = 60k docs).
const MAX_LIST_PAGES: usize = 200;

const FIRESTORE_HTTP_TIMEOUT_SECS: u64 = 15;
const TX_MAX_ATTEMPTS: usize = 3;

const COL_SCENARIOS: &str = "saved_scenarios";
const COL_PORTFOLIOS: &str = "portfolios";
const COL_SNAPSHOTS: &str = "snapshots";
const COL_SHARES: &str = "shared_snapshots";
const COL_USAGE: &str = "usage_daily";
const COL_THROTTLE: &str = "auth_throttle";
const COL_AUDIT: &str = "audit_log";
const COL_OAUTH_CLIENTS: &str = "oauth_clients";
const COL_OAUTH_CODES: &str = "oauth_codes";

const TIMESTAMP_FIELD_NAMES: &[&str] = &[
    "created_at",
    "updated_at",
    "expires_at",
    "at",
    "window_start",
];

const MISSING_INDEX_MESSAGE: &str = "\
Firestore composite index missing for saved_scenarios (tags array_contains + created_at DESC). Create via:\n\
  gcloud firestore indexes composite create \\\n\
    --collection-group=saved_scenarios \\\n\
    --field-config=field-path=tags,array-config=contains \\\n\
    --field-config=field-path=created_at,order=descending";

// ---------------------------------------------------------------------------
// Bidirectional Firestore REST v1 typed-value <-> serde_json::Value codec
// ---------------------------------------------------------------------------

fn is_timestamp_field(key: Option<&str>) -> bool {
    matches!(key, Some(k) if TIMESTAMP_FIELD_NAMES.contains(&k))
}

/// Encode a `serde_json::Value` into a Firestore REST v1 typed `Value` object.
/// Recognizes RFC3339 strings under timestamp keys (`created_at`, `expires_at`, `at`, `window_start`)
/// and preserves them as Firestore `timestampValue`s.
pub fn json_to_firestore_value(key_hint: Option<&str>, value: &Value) -> Value {
    match value {
        Value::Null => serde_json::json!({ "nullValue": Value::Null }),
        Value::Bool(b) => serde_json::json!({ "booleanValue": b }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                serde_json::json!({ "integerValue": i.to_string() })
            } else if let Some(u) = n.as_u64() {
                if u <= i64::MAX as u64 {
                    serde_json::json!({ "integerValue": u.to_string() })
                } else {
                    serde_json::json!({ "doubleValue": u as f64 })
                }
            } else if let Some(f) = n.as_f64() {
                serde_json::json!({ "doubleValue": f })
            } else {
                serde_json::json!({ "nullValue": Value::Null })
            }
        }
        Value::String(s) => {
            if is_timestamp_field(key_hint) {
                if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
                    let formatted = dt
                        .with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Micros, true);
                    return serde_json::json!({ "timestampValue": formatted });
                }
            }
            serde_json::json!({ "stringValue": s })
        }
        Value::Array(items) => {
            if items.is_empty() {
                serde_json::json!({ "arrayValue": {} })
            } else {
                let encoded: Vec<Value> = items
                    .iter()
                    .map(|v| json_to_firestore_value(None, v))
                    .collect();
                serde_json::json!({ "arrayValue": { "values": encoded } })
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                serde_json::json!({ "mapValue": {} })
            } else {
                let fields = json_to_firestore_fields(map);
                serde_json::json!({ "mapValue": { "fields": fields } })
            }
        }
    }
}

/// Encode a JSON object map into Firestore REST v1 `fields`.
pub fn json_to_firestore_fields(obj: &Map<String, Value>) -> Map<String, Value> {
    let mut fields = Map::with_capacity(obj.len());
    for (k, v) in obj {
        fields.insert(k.clone(), json_to_firestore_value(Some(k.as_str()), v));
    }
    fields
}

/// Decode a Firestore REST v1 typed `Value` object back into a plain `serde_json::Value`.
pub fn firestore_value_to_json(fv: &Value) -> Value {
    let Some(obj) = fv.as_object() else {
        return Value::Null;
    };
    if obj.contains_key("nullValue") {
        return Value::Null;
    }
    if let Some(b) = obj.get("booleanValue").and_then(Value::as_bool) {
        return Value::Bool(b);
    }
    if let Some(iv) = obj.get("integerValue") {
        if let Some(s) = iv.as_str() {
            if let Ok(i) = s.parse::<i64>() {
                return Value::Number(Number::from(i));
            }
            if let Ok(u) = s.parse::<u64>() {
                return Value::Number(Number::from(u));
            }
        } else if let Some(i) = iv.as_i64() {
            return Value::Number(Number::from(i));
        }
        return Value::Null;
    }
    if let Some(dv) = obj.get("doubleValue") {
        if let Some(f) = dv.as_f64() {
            return Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or(Value::Null);
        }
        if let Some(s) = dv.as_str() {
            if let Ok(f) = s.parse::<f64>() {
                return Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or(Value::Null);
            }
        }
        return Value::Null;
    }
    if let Some(s) = obj.get("stringValue").and_then(Value::as_str) {
        return Value::String(s.to_string());
    }
    if let Some(ts) = obj.get("timestampValue").and_then(Value::as_str) {
        return Value::String(ts.to_string());
    }
    if let Some(arr_obj) = obj.get("arrayValue").and_then(Value::as_object) {
        let items = arr_obj
            .get("values")
            .and_then(Value::as_array)
            .map(|vals| vals.iter().map(firestore_value_to_json).collect())
            .unwrap_or_default();
        return Value::Array(items);
    }
    if let Some(map_obj) = obj.get("mapValue").and_then(Value::as_object) {
        let map = map_obj
            .get("fields")
            .and_then(Value::as_object)
            .map(firestore_fields_to_json)
            .unwrap_or_default();
        return Value::Object(map);
    }
    Value::Null
}

/// Decode Firestore REST v1 `fields` into a plain `serde_json::Map`.
pub fn firestore_fields_to_json(fields: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::with_capacity(fields.len());
    for (k, v) in fields {
        out.insert(k.clone(), firestore_value_to_json(v));
    }
    out
}

pub fn to_list_item(rec: &SavedScenarioRecord) -> SavedScenarioListItem {
    SavedScenarioListItem {
        id: rec.id.clone(),
        name: rec.name.clone(),
        tags: rec.tags.clone(),
        created_at: rec.created_at,
        owner_label: rec.owner_label.clone(),
        portfolio_name: rec.portfolio_name.clone(),
        portfolio_key: rec.portfolio_key.clone(),
        requested_as_of_date: rec.reproducibility.requested_as_of_date,
        effective_as_of_date: rec.reproducibility.effective_as_of_date,
        narrative_mode: rec.reproducibility.narrative_mode,
        total_pnl: rec.result.portfolio_pnl.total_pnl,
        portfolio_nav: rec.result.portfolio_nav,
    }
}

fn payload_size_bytes(payload: &Value) -> Result<usize> {
    serde_json::to_vec(payload)
        .map(|v| v.len())
        .map_err(|e| NamiError::Internal(format!("Failed to measure payload size: {e}")))
}

fn check_doc_size(payload: &Value, label: &str) -> Result<()> {
    let raw_size = payload_size_bytes(payload)?;
    if raw_size > MAX_FIRESTORE_DOC_BYTES {
        return Err(NamiError::TooLarge(format!(
            "{label} payload is {raw_size} bytes; exceeds document size limit of {MAX_FIRESTORE_DOC_BYTES}."
        )));
    }
    if let Some(obj) = payload.as_object() {
        let encoded = serde_json::json!({ "fields": json_to_firestore_fields(obj) });
        let encoded_size = payload_size_bytes(&encoded)?;
        if encoded_size > MAX_FIRESTORE_DOC_BYTES {
            return Err(NamiError::TooLarge(format!(
                "{label} encoded payload is {encoded_size} bytes; exceeds document size limit of {MAX_FIRESTORE_DOC_BYTES}."
            )));
        }
    }
    Ok(())
}

fn window_expired(window_start: Option<DateTime<Utc>>, window_seconds: u64) -> bool {
    let Some(start) = window_start else {
        return true;
    };
    Utc::now() - start > chrono::Duration::seconds(window_seconds as i64)
}

fn doc_id_from_name(name: &str) -> String {
    name.rsplit('/').next().unwrap_or(name).to_string()
}

fn parse_usage_doc(map: &Map<String, Value>) -> DailyUsageDoc {
    let get_f64 = |k: &str| {
        map.get(k)
            .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|i| i as f64)))
            .unwrap_or(0.0)
    };
    let get_u64 = |k: &str| {
        map.get(k)
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_i64().map(|i| i.max(0) as u64))
                    .or_else(|| v.as_f64().map(|f| f.max(0.0) as u64))
            })
            .unwrap_or(0)
    };
    DailyUsageDoc {
        spent: get_f64("spent"),
        reserved: get_f64("reserved"),
        runs: get_u64("runs"),
        calls: get_u64("calls"),
        tokens_in: get_u64("tokens_in"),
        tokens_out: get_u64("tokens_out"),
    }
}

fn parse_throttle_doc(map: &Map<String, Value>) -> (u32, Option<DateTime<Utc>>) {
    let count = map
        .get("count")
        .and_then(|v| v.as_u64().or_else(|| v.as_i64().map(|i| i.max(0) as u64)))
        .unwrap_or(0) as u32;
    let window_start = map
        .get("window_start")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));
    (count, window_start)
}

#[derive(Debug, Deserialize)]
struct FirestoreDocument {
    name: String,
    #[serde(default)]
    fields: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
struct ListDocumentsResponse {
    #[serde(default)]
    documents: Vec<FirestoreDocument>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BeginTransactionResponse {
    transaction: String,
}

#[derive(Debug, Deserialize)]
struct RunQueryRow {
    document: Option<FirestoreDocument>,
}

#[derive(Debug, Deserialize)]
struct BatchGetRow {
    found: Option<FirestoreDocument>,
    missing: Option<String>,
}

// ---------------------------------------------------------------------------
// Production Firestore REST API v1 client
// ---------------------------------------------------------------------------

pub struct FirestoreRestStore {
    client: reqwest::Client,
    project: String,
    auth: Arc<dyn AccessTokenProvider>,
    api_base: String,
    tx_retry_delay_ms: u64,
}

impl FirestoreRestStore {
    pub fn new(project: impl Into<String>, auth: Arc<dyn AccessTokenProvider>) -> Result<Self> {
        Self::with_base_url(project, auth, DEFAULT_FIRESTORE_API_BASE)
    }

    pub fn with_base_url(
        project: impl Into<String>,
        auth: Arc<dyn AccessTokenProvider>,
        api_base: impl Into<String>,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(FIRESTORE_HTTP_TIMEOUT_SECS))
            .build()
            .map_err(|e| {
                NamiError::Config(format!("Failed to build Firestore HTTP client: {e}"))
            })?;
        Ok(Self {
            client,
            project: project.into(),
            auth,
            api_base: api_base.into().trim_end_matches('/').to_string(),
            tx_retry_delay_ms: 60,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_tx_retry_delay_ms(mut self, delay_ms: u64) -> Self {
        self.tx_retry_delay_ms = delay_ms;
        self
    }

    fn docs_resource_root(&self) -> String {
        format!("projects/{}/databases/(default)/documents", self.project)
    }

    fn docs_base_url(&self) -> String {
        format!("{}/v1/{}", self.api_base, self.docs_resource_root())
    }

    fn doc_resource_name(&self, rel_path: &str) -> String {
        format!("{}/{rel_path}", self.docs_resource_root())
    }

    fn doc_url(&self, rel_path: &str) -> String {
        format!("{}/{rel_path}", self.docs_base_url())
    }

    async fn bearer(&self) -> Result<String> {
        self.auth
            .access_token()
            .await
            .map_err(|e| NamiError::StoreUnavailable(format!("Firestore auth failed: {e}")))
    }

    async fn get_document_raw(
        &self,
        rel_path: &str,
        transaction: Option<&str>,
    ) -> Result<Option<FirestoreDocument>> {
        let token = self.bearer().await?;
        let mut url = self.doc_url(rel_path);
        if let Some(tx) = transaction {
            url.push_str("?transaction=");
            url.push_str(&percent_encode_component(tx));
        }

        let resp = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store GET request failed");
                NamiError::StoreUnavailable("Document store GET request failed.".to_string())
            })?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %body, "Document store GET returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store GET returned HTTP {status}"
            )));
        }

        let bytes = read_bytes_limited(resp, MAX_HTTP_BODY_BYTES)
            .await
            .map_err(|e| {
                NamiError::StoreUnavailable(format!("Document store GET body read failed: {e}"))
            })?;
        let doc: FirestoreDocument = serde_json::from_slice(&bytes).map_err(|e| {
            NamiError::StoreUnavailable(format!("Firestore GET JSON decode failed: {e}"))
        })?;
        Ok(Some(doc))
    }

    async fn create_document(
        &self,
        collection_path: &str,
        obj: &Map<String, Value>,
    ) -> Result<String> {
        let token = self.bearer().await?;
        let url = self.doc_url(collection_path);
        let body = serde_json::json!({ "fields": json_to_firestore_fields(obj) });

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store POST request failed");
                NamiError::StoreUnavailable("Document store POST request failed.".to_string())
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store POST returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store POST returned HTTP {status}"
            )));
        }

        let bytes = read_bytes_limited(resp, MAX_HTTP_BODY_BYTES)
            .await
            .map_err(|e| {
                NamiError::StoreUnavailable(format!("Document store POST read failed: {e}"))
            })?;
        let doc: FirestoreDocument = serde_json::from_slice(&bytes).map_err(|e| {
            NamiError::StoreUnavailable(format!("Firestore POST response decode failed: {e}"))
        })?;
        Ok(doc_id_from_name(&doc.name))
    }

    async fn upsert_document(&self, rel_path: &str, obj: &Map<String, Value>) -> Result<()> {
        let token = self.bearer().await?;
        let url = self.doc_url(rel_path);
        let body = serde_json::json!({ "fields": json_to_firestore_fields(obj) });

        let resp = self
            .client
            .patch(&url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store PATCH request failed");
                NamiError::StoreUnavailable("Document store PATCH request failed.".to_string())
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store PATCH returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store PATCH returned HTTP {status}"
            )));
        }
        Ok(())
    }

    async fn update_existing_document(
        &self,
        rel_path: &str,
        obj: &Map<String, Value>,
        not_found_label: &str,
    ) -> Result<()> {
        let token = self.bearer().await?;
        let url = format!("{}?currentDocument.exists=true", self.doc_url(rel_path));
        let body = serde_json::json!({ "fields": json_to_firestore_fields(obj) });

        let resp = self
            .client
            .patch(&url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store PATCH (exists) failed");
                NamiError::StoreUnavailable("Document store PATCH request failed.".to_string())
            })?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(NamiError::NotFound(not_found_label.to_string()));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            if status == reqwest::StatusCode::BAD_REQUEST
                && text.to_ascii_uppercase().contains("NOT_FOUND")
            {
                return Err(NamiError::NotFound(not_found_label.to_string()));
            }
            tracing::warn!(status = %status, body = %text, "Document store PATCH (exists) returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store PATCH returned HTTP {status}"
            )));
        }
        Ok(())
    }

    async fn delete_document(&self, rel_path: &str) -> Result<()> {
        let token = self.bearer().await?;
        let url = self.doc_url(rel_path);
        let resp = self
            .client
            .delete(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store DELETE request failed");
                NamiError::StoreUnavailable("Document store DELETE request failed.".to_string())
            })?;

        if resp.status().is_success() || resp.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store DELETE returned error status");
            Err(NamiError::StoreUnavailable(format!(
                "Document store DELETE returned HTTP {status}"
            )))
        }
    }

    async fn run_query(
        &self,
        parent_rel: Option<&str>,
        structured_query: Value,
        check_missing_index: bool,
    ) -> Result<Vec<FirestoreDocument>> {
        let token = self.bearer().await?;
        let url = match parent_rel {
            Some(p) => format!("{}/{p}:runQuery", self.docs_base_url()),
            None => format!("{}:runQuery", self.docs_base_url()),
        };
        let body = serde_json::json!({ "structuredQuery": structured_query });

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store runQuery request failed");
                NamiError::StoreUnavailable("Document store runQuery request failed.".to_string())
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            if check_missing_index {
                let lower = text.to_ascii_lowercase();
                if status == reqwest::StatusCode::BAD_REQUEST
                    || lower.contains("failed_precondition")
                    || lower.contains("requires an index")
                    || lower.contains("no matching index")
                {
                    tracing::error!("{MISSING_INDEX_MESSAGE}");
                    return Err(NamiError::StoreUnavailable(
                        MISSING_INDEX_MESSAGE.to_string(),
                    ));
                }
            }
            tracing::warn!(status = %status, body = %text, "Document store runQuery returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store runQuery returned HTTP {status}"
            )));
        }

        let bytes = read_bytes_limited(resp, MAX_HTTP_BODY_BYTES)
            .await
            .map_err(|e| {
                NamiError::StoreUnavailable(format!("Document store runQuery read failed: {e}"))
            })?;
        let rows: Vec<RunQueryRow> = serde_json::from_slice(&bytes).map_err(|e| {
            NamiError::StoreUnavailable(format!("Firestore runQuery JSON decode failed: {e}"))
        })?;
        Ok(rows.into_iter().filter_map(|r| r.document).collect())
    }

    async fn list_all_documents(&self, collection_path: &str) -> Result<Vec<FirestoreDocument>> {
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;

        for _page in 0..MAX_LIST_PAGES {
            let token = self.bearer().await?;
            let mut url = format!("{}?pageSize=300", self.doc_url(collection_path));
            if let Some(ref pt) = page_token {
                url.push_str("&pageToken=");
                url.push_str(&percent_encode_component(pt));
            }
            let resp = self
                .client
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| {
                    tracing::warn!(error = %e.without_url(), "Document store list request failed");
                    NamiError::StoreUnavailable("Document store list request failed.".to_string())
                })?;

            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                break;
            }
            if !resp.status().is_success() {
                let status = resp.status();
                let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
                tracing::warn!(status = %status, body = %text, "Document store list returned error status");
                return Err(NamiError::StoreUnavailable(format!(
                    "Document store list returned HTTP {status}"
                )));
            }

            let bytes = read_bytes_limited(resp, MAX_HTTP_BODY_BYTES)
                .await
                .map_err(|e| {
                    NamiError::StoreUnavailable(format!("Document store list read failed: {e}"))
                })?;
            let page: ListDocumentsResponse = serde_json::from_slice(&bytes).map_err(|e| {
                NamiError::StoreUnavailable(format!("Firestore list decode failed: {e}"))
            })?;
            all.extend(page.documents);
            match page.next_page_token {
                Some(pt) if !pt.is_empty() => page_token = Some(pt),
                _ => break,
            }
        }

        Ok(all)
    }

    async fn begin_transaction(&self) -> Result<String> {
        let token = self.bearer().await?;
        let url = format!("{}:beginTransaction", self.docs_base_url());
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&serde_json::json!({ "options": { "readWrite": {} } }))
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store beginTransaction failed");
                NamiError::StoreUnavailable("Document store beginTransaction failed.".to_string())
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store beginTransaction returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store beginTransaction returned HTTP {status}"
            )));
        }
        let bytes = read_bytes_limited(resp, 1024 * 1024).await.map_err(|e| {
            NamiError::StoreUnavailable(format!("Document store beginTransaction read failed: {e}"))
        })?;
        let parsed: BeginTransactionResponse = serde_json::from_slice(&bytes).map_err(|e| {
            NamiError::StoreUnavailable(format!("Firestore beginTransaction decode failed: {e}"))
        })?;
        Ok(parsed.transaction)
    }

    async fn rollback_transaction(&self, tx: &str) {
        if let Ok(token) = self.bearer().await {
            let url = format!("{}:rollback", self.docs_base_url());
            let _ = self
                .client
                .post(&url)
                .bearer_auth(&token)
                .json(&serde_json::json!({ "transaction": tx }))
                .send()
                .await;
        }
    }

    /// Commit writes (optionally inside a transaction). Returns `Ok(true)` on success,
    /// `Ok(false)` on HTTP 409 / `ABORTED` conflict so transactional callers can retry.
    async fn commit_writes(&self, transaction: Option<&str>, writes: Vec<Value>) -> Result<bool> {
        let token = self.bearer().await?;
        let url = format!("{}:commit", self.docs_base_url());
        let mut body = Map::new();
        body.insert("writes".to_string(), Value::Array(writes));
        if let Some(tx) = transaction {
            body.insert("transaction".to_string(), Value::String(tx.to_string()));
        }

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&Value::Object(body))
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store commit request failed");
                NamiError::StoreUnavailable("Document store commit request failed.".to_string())
            })?;

        let status = resp.status();
        if status.is_success() {
            return Ok(true);
        }
        let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
        if status == reqwest::StatusCode::CONFLICT || text.to_ascii_uppercase().contains("ABORTED")
        {
            return Ok(false);
        }
        tracing::warn!(status = %status, body = %text, "Document store commit returned error status");
        Err(NamiError::StoreUnavailable(format!(
            "Document store commit returned HTTP {status}"
        )))
    }

    fn build_merge_write(
        &self,
        rel_path: &str,
        fields: &Map<String, Value>,
        merge_mask: Option<&[&str]>,
    ) -> Value {
        let mut write = Map::new();
        write.insert(
            "update".to_string(),
            serde_json::json!({
                "name": self.doc_resource_name(rel_path),
                "fields": json_to_firestore_fields(fields),
            }),
        );
        if let Some(paths) = merge_mask {
            write.insert(
                "updateMask".to_string(),
                serde_json::json!({ "fieldPaths": paths }),
            );
        }
        Value::Object(write)
    }

    async fn tx_backoff(&self, attempt: usize) {
        if self.tx_retry_delay_ms > 0 {
            let delay = self.tx_retry_delay_ms * ((attempt as u64) + 1);
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    }
}

#[async_trait]
impl PersistenceStore for FirestoreRestStore {
    async fn save_scenario(&self, record: &SavedScenarioRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize scenario: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected scenario JSON object".to_string()))?;
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Saved scenario")?;
        self.create_document(COL_SCENARIOS, obj).await
    }

    async fn get_scenario(&self, id: &str) -> Result<Option<SavedScenarioRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_SCENARIOS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: SavedScenarioRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
            NamiError::StoreUnavailable(format!("Failed to decode saved scenario '{id}': {e}"))
        })?;
        Ok(Some(rec))
    }

    async fn list_scenarios(
        &self,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SavedScenarioListItem>> {
        let mut sq = serde_json::json!({
            "from": [{ "collectionId": COL_SCENARIOS }],
            "orderBy": [{ "field": { "fieldPath": "created_at" }, "direction": "DESCENDING" }],
            "limit": limit as i64,
        });
        if let Some(t) = tag {
            sq["where"] = serde_json::json!({
                "fieldFilter": {
                    "field": { "fieldPath": "tags" },
                    "op": "ARRAY_CONTAINS",
                    "value": { "stringValue": t },
                }
            });
        }
        let docs = self.run_query(None, sq, true).await?;
        let mut items = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            if let Ok(rec) = serde_json::from_value::<SavedScenarioRecord>(Value::Object(map)) {
                items.push(to_list_item(&rec));
            }
        }
        Ok(items)
    }

    async fn delete_scenario(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_SCENARIOS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    async fn save_shared_snapshot(&self, record: &SharedSnapshotRecord) -> Result<String> {
        validate_document_id(&record.share_id)?;
        let val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize shared snapshot: {e}"))
        })?;
        check_doc_size(&val, "Shared snapshot")?;
        let obj = val.as_object().ok_or_else(|| {
            NamiError::Internal("Expected shared snapshot JSON object".to_string())
        })?;
        let rel = format!(
            "{COL_SHARES}/{}",
            percent_encode_component(&record.share_id)
        );
        self.upsert_document(&rel, obj).await?;
        Ok(record.share_id.clone())
    }

    async fn get_shared_snapshot(&self, share_id: &str) -> Result<Option<SharedSnapshotRecord>> {
        if validate_document_id(share_id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_SHARES}/{}", percent_encode_component(share_id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let map = firestore_fields_to_json(&doc.fields);
        let rec: SharedSnapshotRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode shared snapshot '{share_id}': {e}"
                ))
            })?;
        if Utc::now() > rec.expires_at {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn create_portfolio(&self, record: &SavedPortfolioRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize portfolio: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected portfolio JSON object".to_string()))?;
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Saved portfolio")?;
        self.create_document(COL_PORTFOLIOS, obj).await
    }

    async fn get_portfolio(&self, id: &str) -> Result<Option<SavedPortfolioRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_PORTFOLIOS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: SavedPortfolioRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode portfolio '{id}': {e}"))
            })?;
        Ok(Some(rec))
    }

    async fn list_portfolios(&self) -> Result<Vec<SavedPortfolioRecord>> {
        let sq = serde_json::json!({
            "from": [{ "collectionId": COL_PORTFOLIOS }],
            "orderBy": [{ "field": { "fieldPath": "created_at" }, "direction": "DESCENDING" }],
            "limit": 200,
        });
        let docs = self.run_query(None, sq, false).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: SavedPortfolioRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode portfolio: {e}"))
                })?;
            out.push(rec);
        }
        Ok(out)
    }

    async fn update_portfolio(&self, id: &str, record: &SavedPortfolioRecord) -> Result<()> {
        validate_document_id(id)?;
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize portfolio: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected portfolio JSON object".to_string()))?;
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Saved portfolio")?;
        let rel = format!("{COL_PORTFOLIOS}/{}", percent_encode_component(id));
        self.update_existing_document(&rel, obj, &format!("Unknown portfolio '{id}'"))
            .await
    }

    async fn delete_portfolio(&self, id: &str) -> Result<usize> {
        validate_document_id(id)?;
        let snap_col = format!(
            "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}",
            percent_encode_component(id)
        );
        let snap_docs = self.list_all_documents(&snap_col).await?;
        let mut deleted_snaps = 0_usize;
        let mut batch: Vec<Value> = Vec::new();
        for sdoc in snap_docs {
            batch.push(serde_json::json!({ "delete": sdoc.name }));
            deleted_snaps += 1;
            if batch.len() >= BATCH_LIMIT {
                let ops = std::mem::take(&mut batch);
                let ok = self.commit_writes(None, ops).await?;
                if !ok {
                    return Err(NamiError::StoreUnavailable(
                        "Document store delete_portfolio batch commit conflicted".to_string(),
                    ));
                }
            }
        }
        let rel_raw = format!("{COL_PORTFOLIOS}/{id}");
        batch.push(serde_json::json!({ "delete": self.doc_resource_name(&rel_raw) }));
        let ok = self.commit_writes(None, batch).await?;
        if !ok {
            return Err(NamiError::StoreUnavailable(
                "Document store delete_portfolio commit conflicted".to_string(),
            ));
        }
        Ok(deleted_snaps)
    }

    async fn save_snapshot(
        &self,
        portfolio_id: &str,
        record: &PortfolioSnapshotRecord,
    ) -> Result<String> {
        validate_document_id(portfolio_id)?;
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize snapshot: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected snapshot JSON object".to_string()))?;
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Portfolio snapshot")?;
        let col = format!(
            "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}",
            percent_encode_component(portfolio_id)
        );
        self.create_document(&col, obj).await
    }

    async fn get_snapshot(
        &self,
        portfolio_id: &str,
        snapshot_id: &str,
    ) -> Result<Option<PortfolioSnapshotRecord>> {
        if validate_document_id(portfolio_id).is_err() || validate_document_id(snapshot_id).is_err()
        {
            return Ok(None);
        }
        let rel = format!(
            "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}/{}",
            percent_encode_component(portfolio_id),
            percent_encode_component(snapshot_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        map.insert(
            "portfolio_id".to_string(),
            Value::String(portfolio_id.to_string()),
        );
        let rec: PortfolioSnapshotRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode snapshot '{snapshot_id}': {e}"
                ))
            })?;
        Ok(Some(rec))
    }

    async fn list_snapshots(&self, portfolio_id: &str) -> Result<Vec<PortfolioSnapshotRecord>> {
        if validate_document_id(portfolio_id).is_err() {
            return Ok(Vec::new());
        }
        let parent = format!(
            "{COL_PORTFOLIOS}/{}",
            percent_encode_component(portfolio_id)
        );
        let sq = serde_json::json!({
            "from": [{ "collectionId": COL_SNAPSHOTS }],
            "orderBy": [{ "field": { "fieldPath": "as_of_date" }, "direction": "DESCENDING" }],
            "limit": 500,
        });
        let docs = self.run_query(Some(&parent), sq, false).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            map.insert(
                "portfolio_id".to_string(),
                Value::String(portfolio_id.to_string()),
            );
            let rec: PortfolioSnapshotRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode snapshot: {e}"))
                })?;
            out.push(rec);
        }
        Ok(out)
    }

    async fn delete_snapshot(&self, portfolio_id: &str, snapshot_id: &str) -> Result<()> {
        validate_document_id(portfolio_id)?;
        validate_document_id(snapshot_id)?;
        let rel = format!(
            "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}/{}",
            percent_encode_component(portfolio_id),
            percent_encode_component(snapshot_id)
        );
        self.delete_document(&rel).await
    }

    async fn save_oauth_client(&self, record: &OAuthClientRecord) -> Result<()> {
        validate_document_id(&record.client_id)?;
        let val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize OAuth client: {e}")))?;
        let obj = val
            .as_object()
            .ok_or_else(|| NamiError::Internal("Expected OAuth client JSON object".to_string()))?;
        let rel = format!(
            "{COL_OAUTH_CLIENTS}/{}",
            percent_encode_component(&record.client_id)
        );
        self.upsert_document(&rel, obj).await
    }

    async fn get_oauth_client(&self, client_id: &str) -> Result<Option<OAuthClientRecord>> {
        if validate_document_id(client_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_OAUTH_CLIENTS}/{}",
            percent_encode_component(client_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let map = firestore_fields_to_json(&doc.fields);
        let rec: OAuthClientRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
            NamiError::StoreUnavailable(format!("Failed to decode OAuth client '{client_id}': {e}"))
        })?;
        Ok(Some(rec))
    }

    async fn delete_oauth_client(&self, client_id: &str) -> Result<bool> {
        if validate_document_id(client_id).is_err() {
            return Ok(false);
        }
        let rel = format!(
            "{COL_OAUTH_CLIENTS}/{}",
            percent_encode_component(client_id)
        );
        let existed = self.get_document_raw(&rel, None).await?.is_some();
        if existed {
            self.delete_document(&rel).await?;
        }
        Ok(existed)
    }

    async fn save_oauth_code(&self, record: &OAuthAuthCodeRecord) -> Result<()> {
        validate_document_id(&record.code_hash)?;
        let val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize OAuth code: {e}")))?;
        let obj = val
            .as_object()
            .ok_or_else(|| NamiError::Internal("Expected OAuth code JSON object".to_string()))?;
        let rel = format!(
            "{COL_OAUTH_CODES}/{}",
            percent_encode_component(&record.code_hash)
        );
        self.upsert_document(&rel, obj).await
    }

    async fn consume_oauth_code(&self, code_hash: &str) -> Result<Option<OAuthAuthCodeRecord>> {
        if validate_document_id(code_hash).is_err() {
            return Ok(None);
        }
        let rel_url = format!("{COL_OAUTH_CODES}/{}", percent_encode_component(code_hash));
        let rel_raw = format!("{COL_OAUTH_CODES}/{code_hash}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let doc = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(Some(doc)) => doc,
                Ok(None) => {
                    self.rollback_transaction(&tx).await;
                    return Ok(None);
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let map = firestore_fields_to_json(&doc.fields);
            let rec: OAuthAuthCodeRecord = match serde_json::from_value(Value::Object(map)) {
                Ok(r) => r,
                Err(e) => {
                    self.rollback_transaction(&tx).await;
                    return Err(NamiError::StoreUnavailable(format!(
                        "Failed to decode OAuth code: {e}"
                    )));
                }
            };
            let delete_write = serde_json::json!({ "delete": self.doc_resource_name(&rel_raw) });
            match self.commit_writes(Some(&tx), vec![delete_write]).await {
                Ok(true) => {
                    if Utc::now() > rec.expires_at {
                        return Ok(None);
                    }
                    return Ok(Some(rec));
                }
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Document store consume_oauth_code transaction aborted after retries".to_string(),
        ))
    }

    async fn reserve_budget(
        &self,
        day: &str,
        amount: f64,
        cap: f64,
        count_run: bool,
    ) -> Result<bool> {
        validate_document_id(day)?;
        let rel_url = format!("{COL_USAGE}/{}", percent_encode_component(day));
        let rel_raw = format!("{COL_USAGE}/{day}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let usage = existing
                .map(|d| parse_usage_doc(&firestore_fields_to_json(&d.fields)))
                .unwrap_or_default();

            if usage.spent + usage.reserved + amount > cap {
                self.rollback_transaction(&tx).await;
                return Ok(false);
            }

            let mut update = Map::new();
            update.insert(
                "reserved".to_string(),
                serde_json::json!(usage.reserved + amount),
            );
            let mask: Vec<&str> = if count_run {
                update.insert("runs".to_string(), serde_json::json!(usage.runs + 1));
                vec!["reserved", "runs"]
            } else {
                vec!["reserved"]
            };

            let write = self.build_merge_write(&rel_raw, &update, Some(&mask));
            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(true),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore reserve_budget transaction aborted after retries".to_string(),
        ))
    }

    async fn settle_budget(
        &self,
        day: &str,
        reserved: f64,
        actual: f64,
        tokens_in: u64,
        tokens_out: u64,
    ) -> Result<()> {
        validate_document_id(day)?;
        let rel_url = format!("{COL_USAGE}/{}", percent_encode_component(day));
        let rel_raw = format!("{COL_USAGE}/{day}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let usage = existing
                .map(|d| parse_usage_doc(&firestore_fields_to_json(&d.fields)))
                .unwrap_or_default();

            let mut update = Map::new();
            update.insert(
                "reserved".to_string(),
                serde_json::json!((usage.reserved - reserved).max(0.0)),
            );
            update.insert("spent".to_string(), serde_json::json!(usage.spent + actual));
            update.insert(
                "tokens_in".to_string(),
                serde_json::json!(usage.tokens_in + tokens_in),
            );
            update.insert(
                "tokens_out".to_string(),
                serde_json::json!(usage.tokens_out + tokens_out),
            );
            update.insert("calls".to_string(), serde_json::json!(usage.calls + 1));

            let write = self.build_merge_write(
                &rel_raw,
                &update,
                Some(&["reserved", "spent", "tokens_in", "tokens_out", "calls"]),
            );
            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(()),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore settle_budget transaction aborted after retries".to_string(),
        ))
    }

    async fn increment_daily_run(&self, day: &str) -> Result<u64> {
        validate_document_id(day)?;
        let rel_url = format!("{COL_USAGE}/{}", percent_encode_component(day));
        let rel_raw = format!("{COL_USAGE}/{day}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let usage = existing
                .map(|d| parse_usage_doc(&firestore_fields_to_json(&d.fields)))
                .unwrap_or_default();
            let next_runs = usage.runs + 1;

            let mut update = Map::new();
            update.insert("runs".to_string(), serde_json::json!(next_runs));
            let write = self.build_merge_write(&rel_raw, &update, Some(&["runs"]));
            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(next_runs),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore increment_daily_run transaction aborted after retries".to_string(),
        ))
    }

    async fn usage_daily(&self, day: &str) -> Result<DailyUsageDoc> {
        validate_document_id(day)?;
        let rel = format!("{COL_USAGE}/{}", percent_encode_component(day));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(DailyUsageDoc::default());
        };
        Ok(parse_usage_doc(&firestore_fields_to_json(&doc.fields)))
    }

    async fn usage_daily_batch(&self, days: &[String]) -> Result<HashMap<String, DailyUsageDoc>> {
        if days.is_empty() {
            return Ok(HashMap::new());
        }
        for d in days {
            validate_document_id(d)?;
        }
        let token = self.bearer().await?;
        let url = format!("{}:batchGet", self.docs_base_url());
        let doc_names: Vec<String> = days
            .iter()
            .map(|d| self.doc_resource_name(&format!("{COL_USAGE}/{d}")))
            .collect();
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&serde_json::json!({ "documents": doc_names }))
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store batchGet request failed");
                NamiError::StoreUnavailable("Document store batchGet request failed.".to_string())
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store batchGet returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store batchGet returned HTTP {status}"
            )));
        }

        let bytes = read_bytes_limited(resp, MAX_HTTP_BODY_BYTES)
            .await
            .map_err(|e| {
                NamiError::StoreUnavailable(format!("Document store batchGet read failed: {e}"))
            })?;
        let rows: Vec<BatchGetRow> = serde_json::from_slice(&bytes).map_err(|e| {
            NamiError::StoreUnavailable(format!("Firestore batchGet decode failed: {e}"))
        })?;
        let mut out = HashMap::with_capacity(days.len());
        for row in rows {
            if let Some(doc) = row.found {
                let id = doc_id_from_name(&doc.name);
                out.insert(id, parse_usage_doc(&firestore_fields_to_json(&doc.fields)));
            } else if let Some(missing) = row.missing {
                let id = doc_id_from_name(&missing);
                out.insert(id, DailyUsageDoc::default());
            }
        }
        Ok(out)
    }

    async fn unlock_failure_count(&self, key: &str, window_seconds: u64) -> Result<u32> {
        validate_document_id(key)?;
        let rel = format!("{COL_THROTTLE}/{}", percent_encode_component(key));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(0);
        };
        let (count, window_start) = parse_throttle_doc(&firestore_fields_to_json(&doc.fields));
        if window_expired(window_start, window_seconds) {
            return Ok(0);
        }
        Ok(count)
    }

    async fn record_failed_unlock(&self, key: &str, window_seconds: u64) -> Result<u32> {
        validate_document_id(key)?;
        let rel_url = format!("{COL_THROTTLE}/{}", percent_encode_component(key));
        let rel_raw = format!("{COL_THROTTLE}/{key}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let (cur_count, window_start) = existing
                .map(|d| parse_throttle_doc(&firestore_fields_to_json(&d.fields)))
                .unwrap_or((0, None));

            let (new_count, write) =
                if cur_count == 0 || window_expired(window_start, window_seconds) {
                    let mut fields = Map::new();
                    fields.insert("count".to_string(), serde_json::json!(1));
                    fields.insert(
                        "window_start".to_string(),
                        Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)),
                    );
                    (1_u32, self.build_merge_write(&rel_raw, &fields, None))
                } else {
                    let next = cur_count + 1;
                    let mut fields = Map::new();
                    fields.insert("count".to_string(), serde_json::json!(next));
                    (
                        next,
                        self.build_merge_write(&rel_raw, &fields, Some(&["count"])),
                    )
                };

            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(new_count),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore record_failed_unlock transaction aborted after retries".to_string(),
        ))
    }

    async fn clear_unlock_failures(&self, key: &str) -> Result<()> {
        validate_document_id(key)?;
        let rel = format!("{COL_THROTTLE}/{}", percent_encode_component(key));
        self.delete_document(&rel).await
    }

    async fn write_audit(&self, entry: &AuditEntry) -> Result<()> {
        let val = serde_json::to_value(entry)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize audit entry: {e}")))?;
        let obj = val
            .as_object()
            .ok_or_else(|| NamiError::Internal("Expected audit JSON object".to_string()))?;
        let _ = self.create_document(COL_AUDIT, obj).await?;
        Ok(())
    }

    async fn list_audit(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        let sq = serde_json::json!({
            "from": [{ "collectionId": COL_AUDIT }],
            "orderBy": [{ "field": { "fieldPath": "at" }, "direction": "DESCENDING" }],
            "limit": limit as i64,
        });
        let docs = self.run_query(None, sq, false).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let map = firestore_fields_to_json(&doc.fields);
            let entry: AuditEntry = serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode audit entry: {e}"))
            })?;
            out.push(entry);
        }
        Ok(out)
    }

    async fn export_all(&self) -> Result<Value> {
        let scenario_docs = self.list_all_documents(COL_SCENARIOS).await?;
        let mut scenarios = Vec::with_capacity(scenario_docs.len());
        for doc in scenario_docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            scenarios.push(Value::Object(map));
        }

        let portfolio_docs = self.list_all_documents(COL_PORTFOLIOS).await?;
        let mut portfolios = Vec::with_capacity(portfolio_docs.len());
        for pdoc in portfolio_docs {
            let pid = doc_id_from_name(&pdoc.name);
            let mut pmap = firestore_fields_to_json(&pdoc.fields);
            pmap.insert("id".to_string(), Value::String(pid.clone()));
            let snap_col = format!(
                "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}",
                percent_encode_component(&pid)
            );
            let snap_docs = self.list_all_documents(&snap_col).await?;
            let mut snaps = Vec::with_capacity(snap_docs.len());
            for sdoc in snap_docs {
                let mut smap = firestore_fields_to_json(&sdoc.fields);
                smap.insert(
                    "id".to_string(),
                    Value::String(doc_id_from_name(&sdoc.name)),
                );
                snaps.push(Value::Object(smap));
            }
            pmap.insert("snapshots".to_string(), Value::Array(snaps));
            portfolios.push(Value::Object(pmap));
        }

        Ok(serde_json::json!({
            "scenarios": scenarios,
            "portfolios": portfolios,
        }))
    }

    async fn purge_all(&self) -> Result<PurgeResponse> {
        let mut scenarios = 0_usize;
        let mut portfolios = 0_usize;
        let mut snapshots = 0_usize;
        let mut batch: Vec<Value> = Vec::new();

        async fn flush(store: &FirestoreRestStore, batch: &mut Vec<Value>) -> Result<()> {
            if !batch.is_empty() {
                let ops = std::mem::take(batch);
                let ok = store.commit_writes(None, ops).await?;
                if !ok {
                    return Err(NamiError::StoreUnavailable(
                        "Firestore purge batch commit conflicted".to_string(),
                    ));
                }
            }
            Ok(())
        }

        for doc in self.list_all_documents(COL_SCENARIOS).await? {
            batch.push(serde_json::json!({ "delete": doc.name }));
            scenarios += 1;
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for pdoc in self.list_all_documents(COL_PORTFOLIOS).await? {
            let pid = doc_id_from_name(&pdoc.name);
            let snap_col = format!(
                "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}",
                percent_encode_component(&pid)
            );
            for sdoc in self.list_all_documents(&snap_col).await? {
                batch.push(serde_json::json!({ "delete": sdoc.name }));
                snapshots += 1;
                if batch.len() >= BATCH_LIMIT {
                    flush(self, &mut batch).await?;
                }
            }
            batch.push(serde_json::json!({ "delete": pdoc.name }));
            portfolios += 1;
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for sdoc in self.list_all_documents(COL_SHARES).await? {
            batch.push(serde_json::json!({ "delete": sdoc.name }));
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for odoc in self.list_all_documents(COL_OAUTH_CLIENTS).await? {
            batch.push(serde_json::json!({ "delete": odoc.name }));
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for cdoc in self.list_all_documents(COL_OAUTH_CODES).await? {
            batch.push(serde_json::json!({ "delete": cdoc.name }));
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        flush(self, &mut batch).await?;

        Ok(PurgeResponse {
            scenarios,
            portfolios,
            snapshots,
        })
    }

    async fn ping(&self) -> Result<()> {
        let token = self.bearer().await?;
        let url = format!("{}?pageSize=1", self.doc_url(COL_PORTFOLIOS));
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store ping failed");
                NamiError::StoreUnavailable("Document store ping failed.".to_string())
            })?;

        if resp.status().is_success() {
            Ok(())
        } else {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store ping returned error status");
            Err(NamiError::StoreUnavailable(format!(
                "Document store ping returned HTTP {status}"
            )))
        }
    }
}

// ---------------------------------------------------------------------------
// In-memory PersistenceStore test double
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct ThrottleEntry {
    count: u32,
    window_start: DateTime<Utc>,
}

#[derive(Debug, Default)]
struct InMemoryState {
    next_id: u64,
    scenarios: IndexMap<String, SavedScenarioRecord>,
    portfolios: IndexMap<String, SavedPortfolioRecord>,
    snapshots: HashMap<String, IndexMap<String, PortfolioSnapshotRecord>>,
    shared_snapshots: HashMap<String, SharedSnapshotRecord>,
    oauth_clients: HashMap<String, OAuthClientRecord>,
    oauth_codes: HashMap<String, OAuthAuthCodeRecord>,
    usage: HashMap<String, DailyUsageDoc>,
    throttle: HashMap<String, ThrottleEntry>,
    audit: Vec<AuditEntry>,
}

impl InMemoryState {
    fn new_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}_{}", self.next_id)
    }
}

/// Thread-safe in-memory persistence double mirroring every `FirestoreRestStore` invariant:
/// monotonic `sc_`/`pf_`/`sn_` IDs, 900KB doc size guard, shared snapshot expiry, atomic
/// budget/throttle counters, and `purge_all` preserving `audit_log`.
#[derive(Debug, Clone, Default)]
pub struct InMemoryFirestoreStore {
    state: Arc<Mutex<InMemoryState>>,
}

impl InMemoryFirestoreStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl PersistenceStore for InMemoryFirestoreStore {
    async fn save_scenario(&self, record: &SavedScenarioRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize scenario: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Saved scenario")?;

        let mut st = self.state.lock().expect("in-memory store lock");
        let sid = st.new_id("sc");
        let mut copy = record.clone();
        copy.id = sid.clone();
        st.scenarios.insert(sid.clone(), copy);
        Ok(sid)
    }

    async fn get_scenario(&self, id: &str) -> Result<Option<SavedScenarioRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st.scenarios.get(id).cloned())
    }

    async fn list_scenarios(
        &self,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SavedScenarioListItem>> {
        let st = self.state.lock().expect("in-memory store lock");
        let mut items: Vec<&SavedScenarioRecord> = st
            .scenarios
            .values()
            .filter(|rec| tag.is_none_or(|t| rec.tags.iter().any(|x| x == t)))
            .collect();
        items.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(items.into_iter().take(limit).map(to_list_item).collect())
    }

    async fn delete_scenario(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        st.scenarios.shift_remove(id);
        Ok(())
    }

    async fn save_shared_snapshot(&self, record: &SharedSnapshotRecord) -> Result<String> {
        let val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize shared snapshot: {e}"))
        })?;
        check_doc_size(&val, "Shared snapshot")?;

        let mut st = self.state.lock().expect("in-memory store lock");
        st.shared_snapshots
            .insert(record.share_id.clone(), record.clone());
        Ok(record.share_id.clone())
    }

    async fn get_shared_snapshot(&self, share_id: &str) -> Result<Option<SharedSnapshotRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let Some(rec) = st.shared_snapshots.get(share_id) else {
            return Ok(None);
        };
        if Utc::now() > rec.expires_at {
            return Ok(None);
        }
        Ok(Some(rec.clone()))
    }

    async fn create_portfolio(&self, record: &SavedPortfolioRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize portfolio: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Saved portfolio")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let pid = st.new_id("pf");
        let mut copy = record.clone();
        copy.id = pid.clone();
        st.portfolios.insert(pid.clone(), copy);
        st.snapshots.entry(pid.clone()).or_default();
        Ok(pid)
    }

    async fn get_portfolio(&self, id: &str) -> Result<Option<SavedPortfolioRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st.portfolios.get(id).cloned())
    }

    async fn list_portfolios(&self) -> Result<Vec<SavedPortfolioRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let mut items: Vec<SavedPortfolioRecord> = st.portfolios.values().cloned().collect();
        items.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(items)
    }

    async fn update_portfolio(&self, id: &str, record: &SavedPortfolioRecord) -> Result<()> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize portfolio: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Saved portfolio")?;
        let mut st = self.state.lock().expect("in-memory store lock");
        if !st.portfolios.contains_key(id) {
            return Err(NamiError::NotFound(format!("Unknown portfolio '{id}'")));
        }
        let mut copy = record.clone();
        copy.id = id.to_string();
        st.portfolios.insert(id.to_string(), copy);
        Ok(())
    }

    async fn delete_portfolio(&self, id: &str) -> Result<usize> {
        let mut st = self.state.lock().expect("in-memory store lock");
        st.portfolios.shift_remove(id);
        let removed_snaps = st.snapshots.remove(id).map(|m| m.len()).unwrap_or(0);
        Ok(removed_snaps)
    }

    async fn save_snapshot(
        &self,
        portfolio_id: &str,
        record: &PortfolioSnapshotRecord,
    ) -> Result<String> {
        validate_document_id(portfolio_id)?;
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize snapshot: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Portfolio snapshot")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.portfolios.contains_key(portfolio_id) {
            return Err(NamiError::NotFound(format!(
                "Unknown portfolio '{portfolio_id}'"
            )));
        }
        let sid = st.new_id("sn");
        let mut copy = record.clone();
        copy.id = sid.clone();
        copy.portfolio_id = portfolio_id.to_string();
        st.snapshots
            .entry(portfolio_id.to_string())
            .or_default()
            .insert(sid.clone(), copy);
        Ok(sid)
    }

    async fn get_snapshot(
        &self,
        portfolio_id: &str,
        snapshot_id: &str,
    ) -> Result<Option<PortfolioSnapshotRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st
            .snapshots
            .get(portfolio_id)
            .and_then(|m| m.get(snapshot_id))
            .cloned())
    }

    async fn list_snapshots(&self, portfolio_id: &str) -> Result<Vec<PortfolioSnapshotRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let mut items: Vec<PortfolioSnapshotRecord> = st
            .snapshots
            .get(portfolio_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        items.sort_by_key(|a| std::cmp::Reverse(a.as_of_date));
        Ok(items)
    }

    async fn delete_snapshot(&self, portfolio_id: &str, snapshot_id: &str) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        if let Some(snaps) = st.snapshots.get_mut(portfolio_id) {
            snaps.shift_remove(snapshot_id);
        }
        Ok(())
    }

    async fn save_oauth_client(&self, record: &OAuthClientRecord) -> Result<()> {
        validate_document_id(&record.client_id)?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.oauth_clients
            .insert(record.client_id.clone(), record.clone());
        Ok(())
    }

    async fn get_oauth_client(&self, client_id: &str) -> Result<Option<OAuthClientRecord>> {
        if validate_document_id(client_id).is_err() {
            return Ok(None);
        }
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.oauth_clients.get(client_id).cloned())
    }

    async fn delete_oauth_client(&self, client_id: &str) -> Result<bool> {
        if validate_document_id(client_id).is_err() {
            return Ok(false);
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.oauth_clients.remove(client_id).is_some())
    }

    async fn save_oauth_code(&self, record: &OAuthAuthCodeRecord) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        st.oauth_codes
            .insert(record.code_hash.clone(), record.clone());
        Ok(())
    }

    async fn consume_oauth_code(&self, code_hash: &str) -> Result<Option<OAuthAuthCodeRecord>> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let Some(rec) = st.oauth_codes.remove(code_hash) else {
            return Ok(None);
        };
        if Utc::now() > rec.expires_at {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn reserve_budget(
        &self,
        day: &str,
        amount: f64,
        cap: f64,
        count_run: bool,
    ) -> Result<bool> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let doc = st.usage.entry(day.to_string()).or_default();
        if doc.spent + doc.reserved + amount > cap {
            return Ok(false);
        }
        doc.reserved += amount;
        if count_run {
            doc.runs += 1;
        }
        Ok(true)
    }

    async fn settle_budget(
        &self,
        day: &str,
        reserved: f64,
        actual: f64,
        tokens_in: u64,
        tokens_out: u64,
    ) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let doc = st.usage.entry(day.to_string()).or_default();
        doc.reserved = (doc.reserved - reserved).max(0.0);
        doc.spent += actual;
        doc.tokens_in += tokens_in;
        doc.tokens_out += tokens_out;
        doc.calls += 1;
        Ok(())
    }

    async fn increment_daily_run(&self, day: &str) -> Result<u64> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let doc = st.usage.entry(day.to_string()).or_default();
        doc.runs += 1;
        Ok(doc.runs)
    }

    async fn usage_daily(&self, day: &str) -> Result<DailyUsageDoc> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st.usage.get(day).cloned().unwrap_or_default())
    }

    async fn usage_daily_batch(&self, days: &[String]) -> Result<HashMap<String, DailyUsageDoc>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(days
            .iter()
            .map(|d| (d.clone(), st.usage.get(d).cloned().unwrap_or_default()))
            .collect())
    }

    async fn unlock_failure_count(&self, key: &str, window_seconds: u64) -> Result<u32> {
        let st = self.state.lock().expect("in-memory store lock");
        let Some(entry) = st.throttle.get(key) else {
            return Ok(0);
        };
        if window_expired(Some(entry.window_start), window_seconds) {
            return Ok(0);
        }
        Ok(entry.count)
    }

    async fn record_failed_unlock(&self, key: &str, window_seconds: u64) -> Result<u32> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let now = Utc::now();
        let entry = st.throttle.get_mut(key);
        match entry {
            Some(e) if !window_expired(Some(e.window_start), window_seconds) => {
                e.count += 1;
                Ok(e.count)
            }
            _ => {
                st.throttle.insert(
                    key.to_string(),
                    ThrottleEntry {
                        count: 1,
                        window_start: now,
                    },
                );
                Ok(1)
            }
        }
    }

    async fn clear_unlock_failures(&self, key: &str) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        st.throttle.remove(key);
        Ok(())
    }

    async fn write_audit(&self, entry: &AuditEntry) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        st.audit.push(entry.clone());
        Ok(())
    }

    async fn list_audit(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st.audit.iter().rev().take(limit).cloned().collect())
    }

    async fn export_all(&self) -> Result<Value> {
        let st = self.state.lock().expect("in-memory store lock");
        let scenarios: Vec<Value> = st
            .scenarios
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize scenario"))
            .collect();
        let mut portfolios = Vec::with_capacity(st.portfolios.len());
        for (pid, rec) in &st.portfolios {
            let mut val = serde_json::to_value(rec).expect("serialize portfolio");
            let snaps: Vec<Value> = st
                .snapshots
                .get(pid)
                .map(|m| {
                    m.values()
                        .map(|s| serde_json::to_value(s).expect("serialize snapshot"))
                        .collect()
                })
                .unwrap_or_default();
            if let Some(obj) = val.as_object_mut() {
                obj.insert("snapshots".to_string(), Value::Array(snaps));
            }
            portfolios.push(val);
        }
        Ok(serde_json::json!({
            "scenarios": scenarios,
            "portfolios": portfolios,
        }))
    }

    async fn purge_all(&self) -> Result<PurgeResponse> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let resp = PurgeResponse {
            scenarios: st.scenarios.len(),
            portfolios: st.portfolios.len(),
            snapshots: st.snapshots.values().map(IndexMap::len).sum(),
        };
        st.scenarios.clear();
        st.portfolios.clear();
        st.snapshots.clear();
        st.shared_snapshots.clear();
        st.oauth_clients.clear();
        st.oauth_codes.clear();
        // Deliberately preserve `audit` log across purges!
        Ok(resp)
    }

    async fn ping(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcp_auth::StaticTokenProvider;
    use crate::test_http::{MockResponse, MockServer};
    use chrono::NaiveDate;
    use nami_core::schemas::{
        AnalogEventResponse, AnalogSelection, Citation, FactorShock, NarrativeMode, PortfolioPnL,
        ScenarioReproducibility, ScenarioResult, SupportedLanguage,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn sample_scenario_record(
        name: &str,
        created_at: DateTime<Utc>,
        tags: Vec<&str>,
    ) -> SavedScenarioRecord {
        let mut holdings = IndexMap::new();
        holdings.insert("AAPL".to_string(), 0.6);
        holdings.insert("MSFT".to_string(), 0.4);

        let mut by_factor = IndexMap::new();
        by_factor.insert("SPY".to_string(), -0.05);
        let mut by_ticker_factor = IndexMap::new();
        by_ticker_factor.insert("AAPL".to_string(), -0.03);
        by_ticker_factor.insert("MSFT".to_string(), -0.02);
        let mut by_ticker_peri = IndexMap::new();
        by_ticker_peri.insert("AAPL".to_string(), 0.0);
        by_ticker_peri.insert("MSFT".to_string(), 0.0);

        let mut analogs_snap = IndexMap::new();
        analogs_snap.insert(
            "evt".to_string(),
            AnalogEventResponse {
                event_id: "evt".to_string(),
                name: "Test Event".to_string(),
                start_date: "2020-02-19".to_string(),
                end_date: "2020-03-23".to_string(),
                tags: vec!["pandemic".to_string()],
                description: "desc".to_string(),
            },
        );

        let result = ScenarioResult {
            scenario_text: "Oil shock".to_string(),
            market_date: d(2026, 5, 29),
            portfolio_key: "us_tech_growth".to_string(),
            portfolio_name: "US Tech Growth".to_string(),
            portfolio_holdings: holdings.clone(),
            analogs_selected: vec![AnalogSelection {
                event_id: "evt".to_string(),
                why_relevant: "r".to_string(),
            }],
            factor_shocks: vec![FactorShock {
                factor: "SPY".to_string(),
                shock: -0.05,
                reasoning: "z".to_string(),
            }],
            periphery_shocks: Vec::new(),
            narrative: "Narrative".to_string(),
            citations: vec![Citation {
                url: "https://example.com".to_string(),
                title: Some("Example".to_string()),
                snippet: None,
                grounding_metadata: None,
            }],
            factor_envelope: IndexMap::new(),
            portfolio_pnl: PortfolioPnL {
                total_pnl: -0.05,
                by_factor_naive: by_factor,
                by_factor_conditional_shapley: None,
                by_factor_conditional_shapley_explicit: None,
                by_factor_conditional_shapley_grouped: None,
                by_ticker_factor: by_ticker_factor.clone(),
                by_ticker_periphery: by_ticker_peri,
                by_ticker_total: by_ticker_factor,
            },
            narrative_shapley: None,
            adjustment_history: Vec::new(),
            risk_diagnostics: Vec::new(),
            regression_quality: None,
            analog_event_returns: None,
            analog_replay: None,
            pnl_uncertainty: None,
            severity_ladder: None,
            shock_completion: None,
            requested_as_of_date: Some(d(2026, 5, 29)),
            narrative_mode: NarrativeMode::AnalogOnly,
            selected_event_ids: vec!["evt".to_string()],
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("USD".to_string()),
            position_quantities: None,
            position_values: None,
            mark_prices: None,
            price_date_by_ticker: None,
            fx_rates: None,
            fx_date_by_currency: None,
            benchmark_ticker: None,
            benchmark_pnl: None,
            active_return: None,
            language: SupportedLanguage::En,
        };

        let repro = ScenarioReproducibility {
            model_id: "gemini-4-hydrogen".to_string(),
            prompt_version: "v13".to_string(),
            factor_universe_version: "3d07434f1346".to_string(),
            events_version: "b5690fd2e9ab".to_string(),
            requested_as_of_date: d(2026, 5, 29),
            effective_as_of_date: d(2026, 5, 29),
            narrative_mode: NarrativeMode::AnalogOnly,
            beta_lookback_weeks: 156,
            ridge_alpha: 0.1,
            regression_spec: None,
            selected_event_ids: vec!["evt".to_string()],
            portfolio_holdings: holdings.clone(),
            portfolio_key: "us_tech_growth".to_string(),
            market_data_source: "yfinance".to_string(),
            nami_engine_version: "0.2.0".to_string(),
            portfolio_nav: Some(100_000.0),
            reporting_currency: Some("USD".to_string()),
            position_quantities: None,
            position_values: None,
            mark_prices: None,
            price_date_by_ticker: None,
            fx_rates: None,
            fx_date_by_currency: None,
        };

        SavedScenarioRecord {
            id: "pending".to_string(),
            name: name.to_string(),
            tags: tags.into_iter().map(String::from).collect(),
            notes: "note".to_string(),
            created_at,
            created_by: "admin".to_string(),
            owner_label: Some("rs".to_string()),
            scenario_text: "Oil shock".to_string(),
            portfolio_snapshot_ref: None,
            portfolio_holdings: holdings,
            portfolio_key: "us_tech_growth".to_string(),
            portfolio_name: "US Tech Growth".to_string(),
            analog_events_snapshot: analogs_snap,
            result,
            reproducibility: repro,
        }
    }

    #[test]
    fn firestore_codec_roundtrips_all_types_and_preserves_timestamps() {
        let input = serde_json::json!({
            "str_field": "hello",
            "int_field": 42,
            "float_field": -0.125,
            "bool_field": true,
            "null_field": null,
            "created_at": "2026-06-01T12:34:56.789000Z",
            "expires_at": "2026-07-01T00:00:00Z",
            "at": "2026-06-01T12:00:00Z",
            "window_start": "2026-06-01T11:55:00Z",
            "as_of_date": "2026-06-01",
            "empty_arr": [],
            "tags": ["a", "b"],
            "nested": { "empty_map": {}, "k": [1, 2.5, null] }
        });
        let map = input.as_object().unwrap();
        let encoded = json_to_firestore_fields(map);

        assert!(encoded["created_at"].get("timestampValue").is_some());
        assert!(encoded["expires_at"].get("timestampValue").is_some());
        assert!(encoded["at"].get("timestampValue").is_some());
        assert!(encoded["window_start"].get("timestampValue").is_some());
        assert_eq!(encoded["as_of_date"]["stringValue"], "2026-06-01");
        assert_eq!(encoded["int_field"]["integerValue"], "42");
        assert_eq!(encoded["float_field"]["doubleValue"], -0.125);
        assert_eq!(encoded["bool_field"]["booleanValue"], true);
        assert!(encoded["null_field"].get("nullValue").is_some());
        assert_eq!(
            encoded["empty_arr"],
            serde_json::json!({ "arrayValue": {} })
        );

        let decoded = Value::Object(firestore_fields_to_json(&encoded));
        assert_eq!(decoded["str_field"], "hello");
        assert_eq!(decoded["int_field"], 42);
        assert_eq!(decoded["float_field"], -0.125);
        assert_eq!(decoded["bool_field"], true);
        assert_eq!(decoded["null_field"], Value::Null);
        assert_eq!(decoded["empty_arr"], serde_json::json!([]));
        assert_eq!(decoded["tags"], serde_json::json!(["a", "b"]));
        assert_eq!(decoded["nested"]["empty_map"], serde_json::json!({}));
        assert_eq!(decoded["nested"]["k"], serde_json::json!([1, 2.5, null]));
        // Timestamps parse cleanly back to DateTime<Utc>
        assert!(DateTime::parse_from_rfc3339(decoded["created_at"].as_str().unwrap()).is_ok());
    }

    #[tokio::test]
    async fn in_memory_store_enforces_all_invariants() {
        let store = InMemoryFirestoreStore::new();
        let t1 = Utc::now() - chrono::Duration::hours(2);
        let t2 = Utc::now() - chrono::Duration::hours(1);

        let sc1 = store
            .save_scenario(&sample_scenario_record("old", t1, vec!["a"]))
            .await
            .unwrap();
        let sc2 = store
            .save_scenario(&sample_scenario_record("new", t2, vec!["b"]))
            .await
            .unwrap();
        assert_eq!(sc1, "sc_1");
        assert_eq!(sc2, "sc_2");

        let all = store.list_scenarios(None, 50).await.unwrap();
        assert_eq!(
            all.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["new", "old"]
        );
        let only_a = store.list_scenarios(Some("a"), 50).await.unwrap();
        assert_eq!(only_a.len(), 1);
        assert_eq!(only_a[0].id, sc1);

        // Portfolio + snapshot monotonic IDs
        let pid = store
            .create_portfolio(&SavedPortfolioRecord {
                id: "ignored".to_string(),
                name: "Book".to_string(),
                description: "desc".to_string(),
                created_at: Utc::now(),
                updated_at: None,
                created_by: "admin".to_string(),
                owner_label: None,
                holdings_mode: nami_core::schemas::PortfolioHoldingsMode::Weights,
                holdings: IndexMap::new(),
                position_quantities: None,
                benchmark: None,
                default_nav: None,
                reporting_currency: None,
                tags: Vec::new(),
                is_default: false,
            })
            .await
            .unwrap();
        assert_eq!(pid, "pf_3");

        let mut h = IndexMap::new();
        h.insert("AAPL".to_string(), 1.0);
        let sn_id = store
            .save_snapshot(
                &pid,
                &PortfolioSnapshotRecord {
                    id: "ignored".to_string(),
                    portfolio_id: pid.clone(),
                    as_of_date: d(2026, 5, 29),
                    holdings: h,
                    notes: String::new(),
                    created_at: Utc::now(),
                    created_by: "admin".to_string(),
                    owner_label: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(sn_id, "sn_4");
        assert!(store.get_snapshot(&pid, &sn_id).await.unwrap().is_some());

        // Shared snapshot size guard (> 900KB -> TooLarge) and expiry check
        let rec = sample_scenario_record("s", Utc::now(), vec![]);
        let mut oversized = SharedSnapshotRecord {
            share_id: "too-big".to_string(),
            name: "x".repeat(MAX_FIRESTORE_DOC_BYTES + 100),
            created_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::days(30),
            disclaimer: "d".to_string(),
            result: rec.result.clone(),
            analog_events_snapshot: rec.analog_events_snapshot.clone(),
            reproducibility: rec.reproducibility.clone(),
        };
        assert!(matches!(
            store.save_shared_snapshot(&oversized).await,
            Err(NamiError::TooLarge(_))
        ));

        oversized.share_id = "expired-1".to_string();
        oversized.name = "short".to_string();
        oversized.expires_at = Utc::now() - chrono::Duration::seconds(5);
        store.save_shared_snapshot(&oversized).await.unwrap();
        assert!(store
            .get_shared_snapshot("expired-1")
            .await
            .unwrap()
            .is_none());

        oversized.share_id = "live-1".to_string();
        oversized.expires_at = Utc::now() + chrono::Duration::days(30);
        store.save_shared_snapshot(&oversized).await.unwrap();
        assert!(store.get_shared_snapshot("live-1").await.unwrap().is_some());

        // Budget reserve/settle/cap
        assert!(store
            .reserve_budget("2026-06-01", 10.0, 25.0, true)
            .await
            .unwrap());
        assert!(store
            .reserve_budget("2026-06-01", 15.0, 25.0, false)
            .await
            .unwrap());
        assert!(!store
            .reserve_budget("2026-06-01", 0.01, 25.0, false)
            .await
            .unwrap());
        store
            .settle_budget("2026-06-01", 10.0, 4.5, 1000, 500)
            .await
            .unwrap();
        let u = store.usage_daily("2026-06-01").await.unwrap();
        assert!((u.spent - 4.5).abs() < 1e-9);
        assert!((u.reserved - 15.0).abs() < 1e-9);
        assert_eq!(u.runs, 1);
        assert_eq!(u.calls, 1);
        assert_eq!(u.tokens_in, 1000);
        assert_eq!(u.tokens_out, 500);

        // Auth throttle
        assert_eq!(store.unlock_failure_count("ip1", 900).await.unwrap(), 0);
        assert_eq!(store.record_failed_unlock("ip1", 900).await.unwrap(), 1);
        assert_eq!(store.record_failed_unlock("ip1", 900).await.unwrap(), 2);
        assert_eq!(store.unlock_failure_count("ip1", 900).await.unwrap(), 2);
        store.clear_unlock_failures("ip1").await.unwrap();
        assert_eq!(store.unlock_failure_count("ip1", 900).await.unwrap(), 0);

        // Audit survives purge_all
        store
            .write_audit(&AuditEntry {
                action: "save".to_string(),
                target_type: "scenario".to_string(),
                target_id: Some(sc1),
                request_id: None,
                ip_hash: None,
                at: Utc::now(),
            })
            .await
            .unwrap();

        let purged = store.purge_all().await.unwrap();
        assert_eq!(
            purged,
            PurgeResponse {
                scenarios: 2,
                portfolios: 1,
                snapshots: 1,
            }
        );
        assert!(store.get_shared_snapshot("live-1").await.unwrap().is_none());
        assert_eq!(store.list_audit(10).await.unwrap().len(), 1);
        store.ping().await.unwrap();
    }

    #[tokio::test]
    async fn rest_store_handles_missing_index_batch_get_tx_conflict_retry_and_purge() {
        let commit_attempts = Arc::new(AtomicUsize::new(0));
        let ca = commit_attempts.clone();
        let purged_docs = Arc::new(Mutex::new(Vec::<String>::new()));
        let pd = purged_docs.clone();

        let server = MockServer::start(move |req| {
            let p = req.path.as_str();
            if p == "/v1/projects/proj/databases/(default)/documents:runQuery" {
                return MockResponse::json(
                    400,
                    serde_json::json!({
                        "error": {
                            "status": "FAILED_PRECONDITION",
                            "message": "The query requires an index."
                        }
                    }),
                );
            }
            if p == "/v1/projects/proj/databases/(default)/documents:batchGet" {
                return MockResponse::json(
                    200,
                    serde_json::json!([
                        {
                            "found": {
                                "name": "projects/proj/databases/(default)/documents/usage_daily/2026-06-01",
                                "fields": {
                                    "spent": { "doubleValue": 3.25 },
                                    "runs": { "integerValue": "7" }
                                }
                            }
                        },
                        {
                            "missing": "projects/proj/databases/(default)/documents/usage_daily/2026-06-02"
                        }
                    ]),
                );
            }
            if p == "/v1/projects/proj/databases/(default)/documents:beginTransaction" {
                return MockResponse::json(200, serde_json::json!({ "transaction": "tx+abc==" }));
            }
            if p.starts_with("/v1/projects/proj/databases/(default)/documents/usage_daily/2026-06-01?transaction=") {
                return MockResponse::json(
                    200,
                    serde_json::json!({
                        "name": "projects/proj/databases/(default)/documents/usage_daily/2026-06-01",
                        "fields": {
                            "spent": { "doubleValue": 5.0 },
                            "reserved": { "doubleValue": 2.0 },
                            "runs": { "integerValue": "3" }
                        }
                    }),
                );
            }
            if p == "/v1/projects/proj/databases/(default)/documents:commit" {
                let body: Value = serde_json::from_str(&req.body).unwrap();
                if body.get("transaction").is_some() {
                    let n = ca.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        // First attempt aborts with 409 -> client MUST retry!
                        return MockResponse::json(
                            409,
                            serde_json::json!({ "error": { "status": "ABORTED" } }),
                        );
                    }
                    return MockResponse::json(200, serde_json::json!({ "writeResults": [{}] }));
                }
                // Purge commit (no transaction)
                let writes = body["writes"].as_array().unwrap();
                assert!(writes.len() <= BATCH_LIMIT);
                for w in writes {
                    pd.lock()
                        .unwrap()
                        .push(w["delete"].as_str().unwrap().to_string());
                }
                return MockResponse::json(200, serde_json::json!({ "writeResults": [] }));
            }
            if p == "/v1/projects/proj/databases/(default)/documents/portfolios?pageSize=1" {
                return MockResponse::json(200, serde_json::json!({ "documents": [] }));
            }
            if p == "/v1/projects/proj/databases/(default)/documents/saved_scenarios?pageSize=300" {
                return MockResponse::json(
                    200,
                    serde_json::json!({
                        "documents": [{ "name": "projects/proj/databases/(default)/documents/saved_scenarios/s1", "fields": {} }]
                    }),
                );
            }
            if p == "/v1/projects/proj/databases/(default)/documents/portfolios?pageSize=300" {
                return MockResponse::json(
                    200,
                    serde_json::json!({
                        "documents": [{ "name": "projects/proj/databases/(default)/documents/portfolios/p1", "fields": {} }]
                    }),
                );
            }
            if p == "/v1/projects/proj/databases/(default)/documents/portfolios/p1/snapshots?pageSize=300" {
                return MockResponse::json(
                    200,
                    serde_json::json!({
                        "documents": [{ "name": "projects/proj/databases/(default)/documents/portfolios/p1/snapshots/sn1", "fields": {} }]
                    }),
                );
            }
            if p == "/v1/projects/proj/databases/(default)/documents/shared_snapshots?pageSize=300" {
                return MockResponse::json(
                    200,
                    serde_json::json!({
                        "documents": [{ "name": "projects/proj/databases/(default)/documents/shared_snapshots/sh1", "fields": {} }]
                    }),
                );
            }
            MockResponse::text(404, "not found")
        })
        .await;

        let auth = Arc::new(StaticTokenProvider::new("tok"));
        let store = FirestoreRestStore::with_base_url("proj", auth, server.base_url())
            .unwrap()
            .with_tx_retry_delay_ms(0);

        // Missing composite index error surfaces exact gcloud command
        let err = store.list_scenarios(Some("macro"), 20).await.unwrap_err();
        assert!(matches!(err, NamiError::StoreUnavailable(_)));
        assert!(err
            .to_string()
            .contains("gcloud firestore indexes composite create"));

        // batchGet decodes found + missing
        let batch = store
            .usage_daily_batch(&["2026-06-01".to_string(), "2026-06-02".to_string()])
            .await
            .unwrap();
        assert!((batch["2026-06-01"].spent - 3.25).abs() < 1e-9);
        assert_eq!(batch["2026-06-01"].runs, 7);
        assert_eq!(batch["2026-06-02"], DailyUsageDoc::default());

        // Transactional reserve retries on HTTP 409 ABORTED and succeeds on attempt 2
        assert!(store
            .reserve_budget("2026-06-01", 3.0, 25.0, true)
            .await
            .unwrap());
        assert_eq!(commit_attempts.load(Ordering::SeqCst), 2);

        // Ping succeeds
        store.ping().await.unwrap();

        // Purge deletes scenarios, snapshots, portfolios, shared_snapshots, NEVER audit_log
        let purged = store.purge_all().await.unwrap();
        assert_eq!(
            purged,
            PurgeResponse {
                scenarios: 1,
                portfolios: 1,
                snapshots: 1,
            }
        );
        let deleted = purged_docs.lock().unwrap();
        assert_eq!(deleted.len(), 4);
        assert!(!deleted.iter().any(|d| d.contains("audit_log")));
    }

    #[tokio::test]
    async fn rest_store_crud_subcollection_query_audit_and_purge_chunking() {
        let batch_sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
        let bs = batch_sizes.clone();
        let docs_mem: Arc<Mutex<HashMap<String, Map<String, Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let dm = docs_mem.clone();

        let server = MockServer::start(move |req| {
            let p = req.path.as_str();
            let root = "/v1/projects/proj/databases/(default)/documents";

            // POST create portfolio / scenario / snapshot / audit
            if req.method == "POST" && p == format!("{root}/saved_scenarios") {
                let body: Value = serde_json::from_str(&req.body).unwrap();
                let fields = body["fields"].as_object().unwrap().clone();
                dm.lock().unwrap().insert("saved_scenarios/sc99".to_string(), fields.clone());
                return MockResponse::json(
                    200,
                    serde_json::json!({
                        "name": "projects/proj/databases/(default)/documents/saved_scenarios/sc99",
                        "fields": fields
                    }),
                );
            }
            if req.method == "GET" && p == format!("{root}/saved_scenarios/sc99") {
                if let Some(fields) = dm.lock().unwrap().get("saved_scenarios/sc99").cloned() {
                    return MockResponse::json(
                        200,
                        serde_json::json!({
                            "name": "projects/proj/databases/(default)/documents/saved_scenarios/sc99",
                            "fields": fields
                        }),
                    );
                }
                return MockResponse::text(404, "not found");
            }
            if req.method == "POST" && p == format!("{root}/portfolios/p1:runQuery") {
                let body: Value = serde_json::from_str(&req.body).unwrap();
                assert_eq!(body["structuredQuery"]["from"][0]["collectionId"], "snapshots");
                return MockResponse::json(
                    200,
                    serde_json::json!([
                        {
                            "document": {
                                "name": "projects/proj/databases/(default)/documents/portfolios/p1/snapshots/sn1",
                                "fields": {
                                    "portfolio_id": { "stringValue": "p1" },
                                    "as_of_date": { "stringValue": "2026-05-29" },
                                    "holdings": { "mapValue": { "fields": { "AAPL": { "doubleValue": 1.0 } } } },
                                    "notes": { "stringValue": "n" },
                                    "created_at": { "timestampValue": "2026-05-29T12:00:00Z" },
                                    "created_by": { "stringValue": "admin" }
                                }
                            }
                        }
                    ]),
                );
            }
            if req.method == "GET" && p == format!("{root}/saved_scenarios?pageSize=300") {
                // Return 500 scenario docs across 2 pages (300 + 200) to test 450-op batch chunking!
                let docs: Vec<Value> = (0..300)
                    .map(|i| {
                        serde_json::json!({
                            "name": format!("projects/proj/databases/(default)/documents/saved_scenarios/d{i}"),
                            "fields": {}
                        })
                    })
                    .collect();
                return MockResponse::json(
                    200,
                    serde_json::json!({ "documents": docs, "nextPageToken": "page2" }),
                );
            }
            if req.method == "GET" && p == format!("{root}/saved_scenarios?pageSize=300&pageToken=page2") {
                let docs: Vec<Value> = (300..500)
                    .map(|i| {
                        serde_json::json!({
                            "name": format!("projects/proj/databases/(default)/documents/saved_scenarios/d{i}"),
                            "fields": {}
                        })
                    })
                    .collect();
                return MockResponse::json(200, serde_json::json!({ "documents": docs }));
            }
            if req.method == "GET"
                && (p == format!("{root}/portfolios?pageSize=300")
                    || p == format!("{root}/shared_snapshots?pageSize=300"))
            {
                return MockResponse::json(200, serde_json::json!({ "documents": [] }));
            }
            if req.method == "POST" && p == format!("{root}:commit") {
                let body: Value = serde_json::from_str(&req.body).unwrap();
                let n = body["writes"].as_array().unwrap().len();
                bs.lock().unwrap().push(n);
                return MockResponse::json(200, serde_json::json!({ "writeResults": [] }));
            }
            MockResponse::text(404, "not found")
        })
        .await;

        let auth = Arc::new(StaticTokenProvider::new("tok"));
        let store = FirestoreRestStore::with_base_url("proj", auth, server.base_url())
            .unwrap()
            .with_tx_retry_delay_ms(0);

        // Save + Get full SavedScenarioRecord round-trip through typed-value codec
        let rec = sample_scenario_record("Roundtrip", Utc::now(), vec!["macro"]);
        let saved_id = store.save_scenario(&rec).await.unwrap();
        assert_eq!(saved_id, "sc99");
        let loaded = store.get_scenario("sc99").await.unwrap().unwrap();
        assert_eq!(loaded.id, "sc99");
        assert_eq!(loaded.name, "Roundtrip");
        assert_eq!(loaded.tags, vec!["macro"]);

        // Subcollection runQuery on portfolios/p1/snapshots
        let snaps = store.list_snapshots("p1").await.unwrap();
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].id, "sn1");
        assert_eq!(snaps[0].portfolio_id, "p1");

        // Purge 500 docs -> split into [450, 50] commit batches!
        let purged = store.purge_all().await.unwrap();
        assert_eq!(purged.scenarios, 500);
        assert_eq!(*batch_sizes.lock().unwrap(), vec![450, 50]);
    }
}
