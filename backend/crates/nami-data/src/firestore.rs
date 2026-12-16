use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Number, Value};

use nami_core::analysis::{AnalysisRunRecord, AnalysisThreadRecord, SizingPreviewRecord};
use nami_core::errors::{NamiError, Result};
use nami_core::personal_wealth::{
    PersonalWealthCollection, PersonalWealthRestoreSummary, PersonalWealthStoredDoc,
    PERSONAL_WEALTH_SCHEMA_VERSION,
};
use nami_core::predictive_stress::{
    decode_predictive_run_json, populate_v2_seed_metadata, DamagedPredictiveRunRecord,
    PredictiveForecastRecord, PredictiveMonthlyUsageDoc, PredictiveRunHistoryReport,
    PredictiveRunRepairBackup, PredictiveScenarioSetRecord, PredictiveStressRunRecord,
};
use nami_core::schemas::{
    AuditEntry, DailyUsageDoc, OAuthAuthCodeRecord, OAuthClientRecord, PortfolioSnapshotRecord,
    PurgeResponse, SavedPortfolioRecord, SavedScenarioListItem, SavedScenarioRecord,
    SharedSnapshotRecord,
};
use nami_core::traits::{AccessTokenProvider, PersistenceStore};
use nami_core::wealth::{
    GroupSnapshotRecord, HouseholdMigrationBackup, InstrumentRecord, PortfolioGroupRecord,
    SavedOptimizationRecord, TagDefinition, TagRuleRecord, TransactionRecord, WhatIfScenarioRecord,
};

use crate::crypto::{is_encrypted_envelope, FieldCipher};
use crate::personal_wealth_store::{
    build_export_bundle, decode_pw_payload, encode_pw_payload, parse_and_validate_restore_bundle,
    validate_pw_identifiers,
};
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
const COL_GROUPS: &str = "portfolio_groups";
const COL_TAGS: &str = "tags";
const COL_TAG_RULES: &str = "tag_rules";
const COL_INSTRUMENTS: &str = "instruments";
const COL_TRANSACTIONS: &str = "transactions";
const COL_OPTIMIZATIONS: &str = "saved_optimizations";
const COL_WHAT_IFS: &str = "what_if_scenarios";
const COL_PS_SCENARIO_SETS: &str = "predictive_scenario_sets";
const COL_PS_RUNS: &str = "predictive_stress_runs";
const COL_PS_RUN_BACKUPS: &str = "predictive_stress_run_backups";
const COL_HOUSEHOLD_MIGRATION_BACKUPS: &str = "household_migration_backups";
const COL_PS_FORECASTS: &str = "predictive_stress_forecasts";
const COL_PS_USAGE: &str = "predictive_stress_usage";
const COL_ANALYSIS_RUNS: &str = "analysis_runs";
const COL_ANALYSIS_THREADS: &str = "analysis_threads";
const COL_ANALYSIS_PREVIEWS: &str = "analysis_previews";
/// Tagged single-key Firestore map sentinel preserving unsigned 64-bit integers strictly
/// greater than `i64::MAX` (`9,223,372,036,854,775,807`) losslessly across Firestore REST v1
/// without lossy IEEE-754 `doubleValue` conversion.
const FIRESTORE_LOSSLESS_U64_TAG: &str = "__nami_u64";

const PORTFOLIO_SENSITIVE_FIELDS: &[&str] = &[
    "holdings",
    "position_quantities",
    "positions",
    "description",
];
const SNAPSHOT_SENSITIVE_FIELDS: &[&str] = &[
    "holdings",
    "position_quantities",
    "positions",
    "mark_prices",
    "fx_rates",
    "nav",
    "gross_assets",
    "total_liabilities",
    "cash_flows",
    "notes",
];
const TX_SENSITIVE_FIELDS: &[&str] = &["quantity", "price", "amount", "fees", "taxes", "notes"];
const OPT_SENSITIVE_FIELDS: &[&str] = &["notes", "executable_plan"];
const WHAT_IF_SENSITIVE_FIELDS: &[&str] = &["actions", "notes"];
const ANALYSIS_RUN_SENSITIVE_FIELDS: &[&str] = &[
    "resolved_positions",
    "holdings_weights",
    "nav_reporting",
    "payload",
    "charts",
    "reviews",
];
const ANALYSIS_THREAD_SENSITIVE_FIELDS: &[&str] = &["turns"];
const ANALYSIS_PREVIEW_SENSITIVE_FIELDS: &[&str] =
    &["proposed_weights", "account_legs", "fee_summary"];

const TIMESTAMP_FIELD_NAMES: &[&str] = &[
    "created_at",
    "updated_at",
    "expires_at",
    "at",
    "window_start",
    "last_updated",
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
                    serde_json::json!({
                        "mapValue": {
                            "fields": {
                                FIRESTORE_LOSSLESS_U64_TAG: { "stringValue": u.to_string() }
                            }
                        }
                    })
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
        if let Some(fields) = map_obj.get("fields").and_then(Value::as_object) {
            if fields.len() == 1 {
                if let Some(u_str) = fields
                    .get(FIRESTORE_LOSSLESS_U64_TAG)
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("stringValue"))
                    .and_then(Value::as_str)
                {
                    if let Ok(u) = u_str.trim().parse::<u64>() {
                        return Value::Number(Number::from(u));
                    }
                }
            }
        }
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
    cipher: Option<FieldCipher>,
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
            cipher: None,
        })
    }

    /// Attach an optional AES-256-GCM field cipher for sensitive financial fields at rest.
    pub fn with_field_cipher(mut self, cipher: Option<FieldCipher>) -> Self {
        self.cipher = cipher;
        self
    }

    fn encrypt_sensitive_fields(
        &self,
        collection: &str,
        obj: &mut Map<String, Value>,
        fields: &[&str],
    ) -> Result<()> {
        let Some(ref cipher) = self.cipher else {
            return Ok(());
        };
        for &field in fields {
            if let Some(val) = obj.get(field) {
                if !val.is_null() {
                    let aad = format!("{collection}/{field}");
                    let enc = cipher.encrypt_json(&aad, val)?;
                    obj.insert(field.to_string(), Value::String(enc));
                }
            }
        }
        Ok(())
    }

    fn decrypt_sensitive_fields(
        &self,
        collection: &str,
        obj: &mut Map<String, Value>,
        fields: &[&str],
    ) -> Result<()> {
        for &field in fields {
            let Some(Value::String(raw)) = obj.get(field) else {
                continue;
            };
            if !is_encrypted_envelope(raw) {
                continue;
            }
            let Some(ref cipher) = self.cipher else {
                return Err(NamiError::Config(format!(
                    "PORTFOLIO_ENCRYPTION_KEY is required to read encrypted field '{collection}/{field}'."
                )));
            };
            let aad = format!("{collection}/{field}");
            let plain: Value = cipher.decrypt_json(&aad, raw)?;
            obj.insert(field.to_string(), plain);
        }
        Ok(())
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
        self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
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
            self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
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
        self.encrypt_sensitive_fields(COL_PORTFOLIOS, obj, PORTFOLIO_SENSITIVE_FIELDS)?;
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
        self.decrypt_sensitive_fields(COL_PORTFOLIOS, &mut map, PORTFOLIO_SENSITIVE_FIELDS)?;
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
            self.decrypt_sensitive_fields(COL_PORTFOLIOS, &mut map, PORTFOLIO_SENSITIVE_FIELDS)?;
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
        self.encrypt_sensitive_fields(COL_PORTFOLIOS, obj, PORTFOLIO_SENSITIVE_FIELDS)?;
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
        self.encrypt_sensitive_fields(COL_SNAPSHOTS, obj, SNAPSHOT_SENSITIVE_FIELDS)?;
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
        self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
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
            self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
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
            self.decrypt_sensitive_fields(COL_PORTFOLIOS, &mut pmap, PORTFOLIO_SENSITIVE_FIELDS)?;
            pmap.insert("id".to_string(), Value::String(pid.clone()));
            let snap_col = format!(
                "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}",
                percent_encode_component(&pid)
            );
            let snap_docs = self.list_all_documents(&snap_col).await?;
            let mut snaps = Vec::with_capacity(snap_docs.len());
            for sdoc in snap_docs {
                let mut smap = firestore_fields_to_json(&sdoc.fields);
                self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut smap, SNAPSHOT_SENSITIVE_FIELDS)?;
                smap.insert(
                    "id".to_string(),
                    Value::String(doc_id_from_name(&sdoc.name)),
                );
                snaps.push(Value::Object(smap));
            }
            pmap.insert("snapshots".to_string(), Value::Array(snaps));
            portfolios.push(Value::Object(pmap));
        }

        let groups = self.list_groups().await.unwrap_or_default();
        let tags = self.list_tags().await.unwrap_or_default();
        let tag_rules = self.list_tag_rules().await.unwrap_or_default();
        let instruments = self.list_instruments().await.unwrap_or_default();
        let transactions = self.list_transactions(None).await.unwrap_or_default();
        let optimizations = self.list_optimizations().await.unwrap_or_default();
        let what_ifs = self.list_what_ifs().await.unwrap_or_default();

        Ok(serde_json::json!({
            "scenarios": scenarios,
            "portfolios": portfolios,
            "portfolio_groups": groups,
            "tags": tags,
            "tag_rules": tag_rules,
            "instruments": instruments,
            "transactions": transactions,
            "saved_optimizations": optimizations,
            "what_if_scenarios": what_ifs,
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

        for gdoc in self.list_all_documents(COL_GROUPS).await? {
            let gid = doc_id_from_name(&gdoc.name);
            let snap_col = format!(
                "{COL_GROUPS}/{}/{COL_SNAPSHOTS}",
                percent_encode_component(&gid)
            );
            for sdoc in self.list_all_documents(&snap_col).await? {
                batch.push(serde_json::json!({ "delete": sdoc.name }));
                if batch.len() >= BATCH_LIMIT {
                    flush(self, &mut batch).await?;
                }
            }
            batch.push(serde_json::json!({ "delete": gdoc.name }));
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for col in [
            COL_TAGS,
            COL_TAG_RULES,
            COL_INSTRUMENTS,
            COL_TRANSACTIONS,
            COL_OPTIMIZATIONS,
            COL_WHAT_IFS,
            COL_PS_SCENARIO_SETS,
            COL_PS_RUNS,
            COL_PS_FORECASTS,
            COL_ANALYSIS_RUNS,
            COL_ANALYSIS_THREADS,
            COL_ANALYSIS_PREVIEWS,
            "pw_households",
            "pw_accounts",
            "pw_snapshots",
            "pw_cashflows",
            "pw_goals",
            "pw_plans",
            "pw_runs",
            "pw_imports",
        ] {
            for doc in self.list_all_documents(col).await? {
                batch.push(serde_json::json!({ "delete": doc.name }));
                if batch.len() >= BATCH_LIMIT {
                    flush(self, &mut batch).await?;
                }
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

    // -----------------------------------------------------------------------
    // Portfolio groups & group snapshots (Phase 3)
    // -----------------------------------------------------------------------

    async fn create_group(&self, record: &PortfolioGroupRecord) -> Result<String> {
        let mut val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize portfolio group: {e}"))
        })?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected group JSON object".to_string()))?;
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Portfolio group")?;
        self.create_document(COL_GROUPS, obj).await
    }

    async fn get_group(&self, id: &str) -> Result<Option<PortfolioGroupRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_GROUPS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: PortfolioGroupRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode group '{id}': {e}"))
            })?;
        Ok(Some(rec))
    }

    async fn list_groups(&self) -> Result<Vec<PortfolioGroupRecord>> {
        let docs = self.list_all_documents(COL_GROUPS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: PortfolioGroupRecord = serde_json::from_value(Value::Object(map))
                .map_err(|e| NamiError::StoreUnavailable(format!("Failed to decode group: {e}")))?;
            out.push(rec);
        }
        out.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(out)
    }

    async fn update_group(&self, id: &str, record: &PortfolioGroupRecord) -> Result<()> {
        validate_document_id(id)?;
        let mut val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize portfolio group: {e}"))
        })?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected group JSON object".to_string()))?;
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Portfolio group")?;
        let rel = format!("{COL_GROUPS}/{}", percent_encode_component(id));
        self.update_existing_document(&rel, obj, &format!("Unknown portfolio group '{id}'"))
            .await
    }

    async fn delete_group(&self, id: &str) -> Result<usize> {
        validate_document_id(id)?;
        let snap_col = format!(
            "{COL_GROUPS}/{}/{COL_SNAPSHOTS}",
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
                        "Document store delete_group batch commit conflicted".to_string(),
                    ));
                }
            }
        }
        let rel_raw = format!("{COL_GROUPS}/{id}");
        batch.push(serde_json::json!({ "delete": self.doc_resource_name(&rel_raw) }));
        let ok = self.commit_writes(None, batch).await?;
        if !ok {
            return Err(NamiError::StoreUnavailable(
                "Document store delete_group commit conflicted".to_string(),
            ));
        }
        Ok(deleted_snaps)
    }

    async fn save_group_snapshot(
        &self,
        group_id: &str,
        record: &GroupSnapshotRecord,
    ) -> Result<String> {
        validate_document_id(group_id)?;
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize group snapshot: {e}")))?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected group snapshot JSON object".to_string())
        })?;
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Group snapshot")?;
        let col = format!(
            "{COL_GROUPS}/{}/{COL_SNAPSHOTS}",
            percent_encode_component(group_id)
        );
        self.create_document(&col, obj).await
    }

    async fn list_group_snapshots(&self, group_id: &str) -> Result<Vec<GroupSnapshotRecord>> {
        if validate_document_id(group_id).is_err() {
            return Ok(Vec::new());
        }
        let col = format!(
            "{COL_GROUPS}/{}/{COL_SNAPSHOTS}",
            percent_encode_component(group_id)
        );
        let docs = self.list_all_documents(&col).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            map.insert("group_id".to_string(), Value::String(group_id.to_string()));
            let rec: GroupSnapshotRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode group snapshot: {e}"))
                })?;
            out.push(rec);
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.as_of_date));
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Tags & auto-classification rules (Phase 4)
    // -----------------------------------------------------------------------

    async fn save_tag(&self, record: &TagDefinition) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize tag: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected tag JSON object".to_string()))?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Tag definition")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!("{COL_TAGS}/{}", percent_encode_component(&explicit_id));
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_TAGS, obj).await
        }
    }

    async fn list_tags(&self) -> Result<Vec<TagDefinition>> {
        let docs = self.list_all_documents(COL_TAGS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: TagDefinition = serde_json::from_value(Value::Object(map))
                .map_err(|e| NamiError::StoreUnavailable(format!("Failed to decode tag: {e}")))?;
            out.push(rec);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn delete_tag(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_TAGS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    async fn save_tag_rule(&self, record: &TagRuleRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize tag rule: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected tag rule JSON object".to_string()))?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Tag rule")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!("{COL_TAG_RULES}/{}", percent_encode_component(&explicit_id));
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_TAG_RULES, obj).await
        }
    }

    async fn list_tag_rules(&self) -> Result<Vec<TagRuleRecord>> {
        let docs = self.list_all_documents(COL_TAG_RULES).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: TagRuleRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode tag rule: {e}"))
            })?;
            out.push(rec);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn delete_tag_rule(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_TAG_RULES}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    // -----------------------------------------------------------------------
    // Custom instrument registry & risk proxies (Phase 6)
    // -----------------------------------------------------------------------

    async fn save_instrument(&self, record: &InstrumentRecord) -> Result<String> {
        validate_document_id(&record.instrument_id)?;
        let val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize instrument: {e}")))?;
        check_doc_size(&val, "Instrument record")?;
        let obj = val
            .as_object()
            .ok_or_else(|| NamiError::Internal("Expected instrument JSON object".to_string()))?;
        let rel = format!(
            "{COL_INSTRUMENTS}/{}",
            percent_encode_component(&record.instrument_id)
        );
        self.upsert_document(&rel, obj).await?;
        Ok(record.instrument_id.clone())
    }

    async fn get_instrument(&self, instrument_id: &str) -> Result<Option<InstrumentRecord>> {
        if validate_document_id(instrument_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_INSTRUMENTS}/{}",
            percent_encode_component(instrument_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        map.insert(
            "instrument_id".to_string(),
            Value::String(doc_id_from_name(&doc.name)),
        );
        let rec: InstrumentRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
            NamiError::StoreUnavailable(format!(
                "Failed to decode instrument '{instrument_id}': {e}"
            ))
        })?;
        Ok(Some(rec))
    }

    async fn list_instruments(&self) -> Result<Vec<InstrumentRecord>> {
        let docs = self.list_all_documents(COL_INSTRUMENTS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert(
                "instrument_id".to_string(),
                Value::String(doc_id_from_name(&doc.name)),
            );
            let rec: InstrumentRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode instrument: {e}"))
                })?;
            out.push(rec);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn delete_instrument(&self, instrument_id: &str) -> Result<()> {
        validate_document_id(instrument_id)?;
        let rel = format!(
            "{COL_INSTRUMENTS}/{}",
            percent_encode_component(instrument_id)
        );
        self.delete_document(&rel).await
    }

    // -----------------------------------------------------------------------
    // Transactions ledger (Phase 8)
    // -----------------------------------------------------------------------

    async fn save_transaction(&self, record: &TransactionRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize transaction: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected transaction JSON object".to_string()))?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_TRANSACTIONS, obj, TX_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Transaction record")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!(
                "{COL_TRANSACTIONS}/{}",
                percent_encode_component(&explicit_id)
            );
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_TRANSACTIONS, obj).await
        }
    }

    async fn list_transactions(
        &self,
        portfolio_id: Option<&str>,
    ) -> Result<Vec<TransactionRecord>> {
        let docs = self.list_all_documents(COL_TRANSACTIONS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_TRANSACTIONS, &mut map, TX_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: TransactionRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode transaction: {e}"))
                })?;
            if portfolio_id.is_none_or(|pid| rec.portfolio_id == pid) {
                out.push(rec);
            }
        }
        out.sort_by_key(|t| std::cmp::Reverse((t.trade_date, t.created_at)));
        Ok(out)
    }

    async fn delete_transaction(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_TRANSACTIONS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    // -----------------------------------------------------------------------
    // Saved optimizations & What-If scenarios (Phases 11 & 12)
    // -----------------------------------------------------------------------

    async fn save_optimization(&self, record: &SavedOptimizationRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize optimization: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected optimization JSON object".to_string()))?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_OPTIMIZATIONS, obj, OPT_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Saved optimization")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!(
                "{COL_OPTIMIZATIONS}/{}",
                percent_encode_component(&explicit_id)
            );
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_OPTIMIZATIONS, obj).await
        }
    }

    async fn get_optimization(&self, id: &str) -> Result<Option<SavedOptimizationRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_OPTIMIZATIONS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_OPTIMIZATIONS, &mut map, OPT_SENSITIVE_FIELDS)?;
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: SavedOptimizationRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode optimization '{id}': {e}"))
            })?;
        Ok(Some(rec))
    }

    async fn list_optimizations(&self) -> Result<Vec<SavedOptimizationRecord>> {
        let docs = self.list_all_documents(COL_OPTIMIZATIONS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_OPTIMIZATIONS, &mut map, OPT_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: SavedOptimizationRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode optimization: {e}"))
                })?;
            out.push(rec);
        }
        out.sort_by_key(|o| std::cmp::Reverse(o.created_at));
        Ok(out)
    }

    async fn delete_optimization(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_OPTIMIZATIONS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    async fn save_what_if(&self, record: &WhatIfScenarioRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize what-if: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected what-if JSON object".to_string()))?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_WHAT_IFS, obj, WHAT_IF_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "What-if scenario")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!("{COL_WHAT_IFS}/{}", percent_encode_component(&explicit_id));
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_WHAT_IFS, obj).await
        }
    }

    async fn get_what_if(&self, id: &str) -> Result<Option<WhatIfScenarioRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_WHAT_IFS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_WHAT_IFS, &mut map, WHAT_IF_SENSITIVE_FIELDS)?;
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: WhatIfScenarioRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode what-if '{id}': {e}"))
            })?;
        Ok(Some(rec))
    }

    async fn list_what_ifs(&self) -> Result<Vec<WhatIfScenarioRecord>> {
        let docs = self.list_all_documents(COL_WHAT_IFS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_WHAT_IFS, &mut map, WHAT_IF_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: WhatIfScenarioRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode what-if: {e}"))
                })?;
            out.push(rec);
        }
        out.sort_by_key(|w| std::cmp::Reverse(w.created_at));
        Ok(out)
    }

    async fn delete_what_if(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_WHAT_IFS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    // -----------------------------------------------------------------------
    // Experimental Admin-Only Predictive Stress Testing (Phase 71)
    // -----------------------------------------------------------------------

    async fn save_predictive_scenario_set(
        &self,
        record: &PredictiveScenarioSetRecord,
    ) -> Result<String> {
        let mut val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive scenario set: {e}"))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected predictive scenario set JSON object".to_string())
        })?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Predictive scenario set")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!(
                "{COL_PS_SCENARIO_SETS}/{}",
                percent_encode_component(&explicit_id)
            );
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_PS_SCENARIO_SETS, obj).await
        }
    }

    async fn get_predictive_scenario_set(
        &self,
        id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveScenarioSetRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_PS_SCENARIO_SETS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: PredictiveScenarioSetRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode predictive scenario set '{id}': {e}"
                ))
            })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn list_predictive_scenario_sets(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveScenarioSetRecord>> {
        let docs = self.list_all_documents(COL_PS_SCENARIO_SETS).await?;
        let mut out = Vec::new();
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: PredictiveScenarioSetRecord = serde_json::from_value(Value::Object(map))
                .map_err(|e| {
                    NamiError::StoreUnavailable(format!(
                        "Failed to decode predictive scenario set: {e}"
                    ))
                })?;
            if rec.owner_id == owner_id {
                out.push(rec);
            }
        }
        out.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        out.truncate(limit);
        Ok(out)
    }

    async fn delete_predictive_scenario_set(&self, id: &str, owner_id: &str) -> Result<bool> {
        if self
            .get_predictive_scenario_set(id, owner_id)
            .await?
            .is_none()
        {
            return Ok(false);
        }
        let rel = format!("{COL_PS_SCENARIO_SETS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await?;
        Ok(true)
    }

    async fn save_predictive_stress_run(
        &self,
        record: &PredictiveStressRunRecord,
    ) -> Result<String> {
        let mut v2 = record.clone();
        populate_v2_seed_metadata(&mut v2);
        let mut val = serde_json::to_value(&v2).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive stress run: {e}"))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected predictive stress run JSON object".to_string())
        })?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Predictive stress run")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!("{COL_PS_RUNS}/{}", percent_encode_component(&explicit_id));
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_PS_RUNS, obj).await
        }
    }

    async fn get_predictive_stress_run(
        &self,
        id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveStressRunRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_PS_RUNS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        match decode_predictive_run_json(Value::Object(map)) {
            Ok(rec) => {
                if rec.owner_id != owner_id {
                    return Ok(None);
                }
                Ok(Some(rec))
            }
            Err(damaged) => {
                if damaged.owner_id.as_deref() != Some(owner_id) {
                    return Ok(None);
                }
                Err(NamiError::Validation(format!(
                    "Predictive stress run '{id}' is damaged and unreadable: {}",
                    damaged.reason
                )))
            }
        }
    }

    async fn list_predictive_stress_runs(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveStressRunRecord>> {
        let report = self
            .list_predictive_stress_runs_with_diagnostics(owner_id, limit)
            .await?;
        Ok(report.runs)
    }

    async fn list_predictive_stress_runs_with_diagnostics(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<PredictiveRunHistoryReport> {
        let docs = self.list_all_documents(COL_PS_RUNS).await?;
        let mut runs = Vec::new();
        let mut damaged_runs: Vec<DamagedPredictiveRunRecord> = Vec::new();
        let mut total_scanned = 0usize;
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            let doc_id = doc_id_from_name(&doc.name);
            let raw_owner = map.get("owner_id").and_then(Value::as_str);
            if raw_owner.is_some() && raw_owner != Some(owner_id) {
                continue;
            }
            total_scanned += 1;
            map.insert("id".to_string(), Value::String(doc_id));
            match decode_predictive_run_json(Value::Object(map)) {
                Ok(rec) => {
                    if rec.owner_id == owner_id {
                        runs.push(rec);
                    }
                }
                Err(dmg) => {
                    if dmg.owner_id.is_none() || dmg.owner_id.as_deref() == Some(owner_id) {
                        damaged_runs.push(*dmg);
                    }
                }
            }
        }
        runs.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        let valid_count = runs.len();
        let degraded_seed_count = runs
            .iter()
            .filter(|r| r.exact_replay_available == Some(false))
            .count();
        let damaged_count = damaged_runs.len();
        runs.truncate(limit);
        Ok(PredictiveRunHistoryReport {
            runs,
            damaged_runs,
            total_scanned,
            valid_count,
            degraded_seed_count,
            damaged_count,
        })
    }

    async fn list_raw_predictive_stress_run_docs(
        &self,
        owner_id: &str,
    ) -> Result<Vec<(String, Value)>> {
        let docs = self.list_all_documents(COL_PS_RUNS).await?;
        let mut out = Vec::new();
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            let raw_owner = map.get("owner_id").and_then(Value::as_str);
            if raw_owner.is_some() && raw_owner != Some(owner_id) {
                continue;
            }
            let id = doc_id_from_name(&doc.name);
            map.insert("id".to_string(), Value::String(id.clone()));
            out.push((id, Value::Object(map)));
        }
        Ok(out)
    }

    async fn put_raw_predictive_stress_run_doc(&self, id: &str, doc: &Value) -> Result<()> {
        validate_document_id(id)?;
        let mut obj = doc
            .as_object()
            .ok_or_else(|| {
                NamiError::Validation("Raw predictive run document must be a JSON object.".into())
            })?
            .clone();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Predictive stress run")?;
        let rel = format!("{COL_PS_RUNS}/{}", percent_encode_component(id));
        self.upsert_document(&rel, &obj).await
    }

    async fn save_predictive_run_repair_backup(
        &self,
        backup: &PredictiveRunRepairBackup,
    ) -> Result<String> {
        validate_document_id(&backup.backup_id)?;
        let mut val = serde_json::to_value(backup)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize repair backup: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected repair backup JSON object".to_string()))?;
        check_doc_size(&Value::Object(obj.clone()), "Predictive repair backup")?;
        let rel = format!(
            "{COL_PS_RUN_BACKUPS}/{}",
            percent_encode_component(&backup.backup_id)
        );
        self.upsert_document(&rel, obj).await?;
        Ok(backup.backup_id.clone())
    }

    async fn get_predictive_run_repair_backup(
        &self,
        backup_id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveRunRepairBackup>> {
        if validate_document_id(backup_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_PS_RUN_BACKUPS}/{}",
            percent_encode_component(backup_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let map = firestore_fields_to_json(&doc.fields);
        let rec: PredictiveRunRepairBackup =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode repair backup '{backup_id}': {e}"
                ))
            })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn save_household_migration_backup(
        &self,
        backup: &HouseholdMigrationBackup,
    ) -> Result<String> {
        validate_document_id(&backup.backup_id)?;
        let mut val = serde_json::to_value(backup).map_err(|e| {
            NamiError::Internal(format!(
                "Failed to serialize household migration backup: {e}"
            ))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected migration backup JSON object".to_string())
        })?;
        self.encrypt_sensitive_fields(
            COL_HOUSEHOLD_MIGRATION_BACKUPS,
            obj,
            &["original_portfolios"],
        )?;
        check_doc_size(&Value::Object(obj.clone()), "Household migration backup")?;
        let rel = format!(
            "{COL_HOUSEHOLD_MIGRATION_BACKUPS}/{}",
            percent_encode_component(&backup.backup_id)
        );
        self.upsert_document(&rel, obj).await?;
        Ok(backup.backup_id.clone())
    }

    async fn get_household_migration_backup(
        &self,
        backup_id: &str,
    ) -> Result<Option<HouseholdMigrationBackup>> {
        if validate_document_id(backup_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_HOUSEHOLD_MIGRATION_BACKUPS}/{}",
            percent_encode_component(backup_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(
            COL_HOUSEHOLD_MIGRATION_BACKUPS,
            &mut map,
            &["original_portfolios"],
        )?;
        let rec: HouseholdMigrationBackup =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode household migration backup '{backup_id}': {e}"
                ))
            })?;
        Ok(Some(rec))
    }

    async fn save_predictive_forecast(&self, record: &PredictiveForecastRecord) -> Result<String> {
        let mut val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive forecast: {e}"))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected predictive forecast JSON object".to_string())
        })?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Predictive forecast")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!(
                "{COL_PS_FORECASTS}/{}",
                percent_encode_component(&explicit_id)
            );
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_PS_FORECASTS, obj).await
        }
    }

    async fn list_predictive_forecasts(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveForecastRecord>> {
        let docs = self.list_all_documents(COL_PS_FORECASTS).await?;
        let mut out = Vec::new();
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: PredictiveForecastRecord = serde_json::from_value(Value::Object(map))
                .map_err(|e| {
                    NamiError::StoreUnavailable(format!(
                        "Failed to decode predictive forecast: {e}"
                    ))
                })?;
            if rec.owner_id == owner_id {
                out.push(rec);
            }
        }
        out.sort_by(|a, b| {
            a.forecast_date
                .cmp(&b.forecast_date)
                .then_with(|| a.created_at.cmp(&b.created_at))
        });
        if out.len() > limit {
            let start = out.len() - limit;
            out = out.split_off(start);
        }
        Ok(out)
    }

    async fn update_predictive_forecast_outcome(
        &self,
        id: &str,
        owner_id: &str,
        realized_loss_pct: f64,
    ) -> Result<Option<PredictiveForecastRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_PS_FORECASTS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let mut rec: PredictiveForecastRecord = serde_json::from_value(Value::Object(map))
            .map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode predictive forecast '{id}': {e}"
                ))
            })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        rec.realized_loss_pct = Some(realized_loss_pct);
        rec.realized_recorded_at = Some(Utc::now());
        rec.breach_95 = Some(realized_loss_pct > rec.baseline_var_95_pct);
        rec.breach_99 = Some(realized_loss_pct > rec.baseline_var_99_pct);
        let mut val = serde_json::to_value(&rec).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize updated forecast: {e}"))
        })?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected forecast JSON object".to_string()))?;
        obj.remove("id");
        self.upsert_document(&rel, obj).await?;
        Ok(Some(rec))
    }

    async fn reserve_predictive_stress_budget(
        &self,
        month_key: &str,
        owner_id: &str,
        amount_usd: f64,
        monthly_cap_usd: f64,
    ) -> Result<bool> {
        let doc_id = format!("{month_key}__{owner_id}");
        validate_document_id(&doc_id)?;
        let rel_url = format!("{COL_PS_USAGE}/{}", percent_encode_component(&doc_id));
        let rel_raw = format!("{COL_PS_USAGE}/{doc_id}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let usage = match existing {
                Some(d) => match serde_json::from_value::<PredictiveMonthlyUsageDoc>(Value::Object(
                    firestore_fields_to_json(&d.fields),
                )) {
                    Ok(u) => u,
                    Err(err) => {
                        self.rollback_transaction(&tx).await;
                        return Err(NamiError::StoreUnavailable(format!(
                            "Corrupt predictive monthly usage doc '{doc_id}' (fail-closed): {err}"
                        )));
                    }
                },
                None => PredictiveMonthlyUsageDoc {
                    month_key: month_key.to_string(),
                    owner_id: owner_id.to_string(),
                    ..Default::default()
                },
            };

            if usage.spent_usd + usage.reserved_usd + amount_usd > monthly_cap_usd + 1e-12 {
                self.rollback_transaction(&tx).await;
                return Ok(false);
            }

            let mut update = Map::new();
            update.insert(
                "month_key".to_string(),
                Value::String(month_key.to_string()),
            );
            update.insert("owner_id".to_string(), Value::String(owner_id.to_string()));
            update.insert(
                "reserved_usd".to_string(),
                serde_json::json!(usage.reserved_usd + amount_usd),
            );
            update.insert(
                "updated_at".to_string(),
                Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)),
            );
            let write = self.build_merge_write(
                &rel_raw,
                &update,
                Some(&["month_key", "owner_id", "reserved_usd", "updated_at"]),
            );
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
            "Firestore reserve_predictive_stress_budget transaction aborted after retries"
                .to_string(),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn settle_predictive_stress_budget(
        &self,
        month_key: &str,
        owner_id: &str,
        reserved_usd: f64,
        actual_usd: f64,
        tokens_in: u64,
        tokens_out: u64,
        calls: u64,
    ) -> Result<()> {
        let doc_id = format!("{month_key}__{owner_id}");
        validate_document_id(&doc_id)?;
        let rel_url = format!("{COL_PS_USAGE}/{}", percent_encode_component(&doc_id));
        let rel_raw = format!("{COL_PS_USAGE}/{doc_id}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let usage = match existing {
                Some(d) => match serde_json::from_value::<PredictiveMonthlyUsageDoc>(Value::Object(
                    firestore_fields_to_json(&d.fields),
                )) {
                    Ok(u) => u,
                    Err(err) => {
                        self.rollback_transaction(&tx).await;
                        return Err(NamiError::StoreUnavailable(format!(
                            "Corrupt predictive monthly usage doc '{doc_id}' (fail-closed): {err}"
                        )));
                    }
                },
                None => PredictiveMonthlyUsageDoc {
                    month_key: month_key.to_string(),
                    owner_id: owner_id.to_string(),
                    ..Default::default()
                },
            };

            let mut update = Map::new();
            update.insert(
                "month_key".to_string(),
                Value::String(month_key.to_string()),
            );
            update.insert("owner_id".to_string(), Value::String(owner_id.to_string()));
            update.insert(
                "reserved_usd".to_string(),
                serde_json::json!((usage.reserved_usd - reserved_usd).max(0.0)),
            );
            update.insert(
                "spent_usd".to_string(),
                serde_json::json!(usage.spent_usd + actual_usd),
            );
            update.insert(
                "tokens_in".to_string(),
                serde_json::json!(usage.tokens_in + tokens_in),
            );
            update.insert(
                "tokens_out".to_string(),
                serde_json::json!(usage.tokens_out + tokens_out),
            );
            update.insert("calls".to_string(), serde_json::json!(usage.calls + calls));
            update.insert(
                "refreshes".to_string(),
                serde_json::json!(usage.refreshes + u64::from(calls > 0)),
            );
            update.insert(
                "updated_at".to_string(),
                Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)),
            );
            let write = self.build_merge_write(
                &rel_raw,
                &update,
                Some(&[
                    "month_key",
                    "owner_id",
                    "reserved_usd",
                    "spent_usd",
                    "tokens_in",
                    "tokens_out",
                    "calls",
                    "refreshes",
                    "updated_at",
                ]),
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
            "Firestore settle_predictive_stress_budget transaction aborted after retries"
                .to_string(),
        ))
    }

    async fn get_predictive_stress_usage(
        &self,
        month_key: &str,
        owner_id: &str,
    ) -> Result<PredictiveMonthlyUsageDoc> {
        let doc_id = format!("{month_key}__{owner_id}");
        validate_document_id(&doc_id)?;
        let rel = format!("{COL_PS_USAGE}/{}", percent_encode_component(&doc_id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(PredictiveMonthlyUsageDoc {
                month_key: month_key.to_string(),
                owner_id: owner_id.to_string(),
                ..Default::default()
            });
        };
        serde_json::from_value(Value::Object(firestore_fields_to_json(&doc.fields))).map_err(|e| {
            NamiError::StoreUnavailable(format!(
                "Failed to decode predictive stress usage '{doc_id}': {e}"
            ))
        })
    }

    async fn pw_upsert_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
        expected_revision: Option<u64>,
        payload: &Value,
    ) -> Result<u64> {
        validate_pw_identifiers(doc_id, owner_id, household_id)?;
        let col = collection.as_collection_name();
        let composite_id = format!("{owner_id}__{household_id}__{doc_id}");
        validate_document_id(&composite_id)?;
        let rel = format!("{col}/{}", percent_encode_component(&composite_id));
        let encoded_payload = encode_pw_payload(
            self.cipher.as_ref(),
            collection,
            owner_id,
            household_id,
            doc_id,
            payload,
        )?;
        let existing = self.get_document_raw(&rel, None).await?;
        let now = Utc::now();
        let (created_at, next_rev) = if let Some(raw) = existing {
            let map = firestore_fields_to_json(&raw.fields);
            let existing_owner = map.get("owner_id").and_then(Value::as_str).unwrap_or("");
            let existing_hh = map
                .get("household_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            if existing_owner != owner_id || existing_hh != household_id {
                return Err(NamiError::Forbidden(
                    "Personal wealth document belongs to another principal or household."
                        .to_string(),
                ));
            }
            let cur_rev = map.get("revision").and_then(Value::as_u64).unwrap_or(1);
            if let Some(exp) = expected_revision {
                if exp != cur_rev {
                    return Err(NamiError::Conflict(format!(
                        "Revision conflict on '{doc_id}': expected {exp}, current {cur_rev}."
                    )));
                }
            }
            let created = map
                .get("created_at")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or(now);
            (created, cur_rev.saturating_add(1))
        } else {
            if let Some(exp) = expected_revision {
                if exp != 0 {
                    return Err(NamiError::Conflict(format!(
                        "Revision conflict on new document '{doc_id}': expected {exp}, current 0."
                    )));
                }
            }
            (now, 1)
        };

        let mut fields = Map::new();
        fields.insert("doc_id".to_string(), Value::String(doc_id.to_string()));
        fields.insert("owner_id".to_string(), Value::String(owner_id.to_string()));
        fields.insert(
            "household_id".to_string(),
            Value::String(household_id.to_string()),
        );
        fields.insert("revision".to_string(), Value::Number(next_rev.into()));
        fields.insert(
            "schema_version".to_string(),
            Value::Number(PERSONAL_WEALTH_SCHEMA_VERSION.into()),
        );
        fields.insert("payload".to_string(), encoded_payload);
        fields.insert(
            "created_at".to_string(),
            Value::String(created_at.to_rfc3339_opts(SecondsFormat::Micros, true)),
        );
        fields.insert(
            "updated_at".to_string(),
            Value::String(now.to_rfc3339_opts(SecondsFormat::Micros, true)),
        );
        check_doc_size(&Value::Object(fields.clone()), "Personal wealth document")?;
        self.upsert_document(&rel, &fields).await?;
        Ok(next_rev)
    }

    async fn pw_get_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
    ) -> Result<Option<PersonalWealthStoredDoc>> {
        validate_pw_identifiers(doc_id, owner_id, household_id)?;
        let col = collection.as_collection_name();
        let composite_id = format!("{owner_id}__{household_id}__{doc_id}");
        validate_document_id(&composite_id)?;
        let rel = format!("{col}/{}", percent_encode_component(&composite_id));
        let Some(raw) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let map = firestore_fields_to_json(&raw.fields);
        if map.get("owner_id").and_then(Value::as_str) != Some(owner_id)
            || map.get("household_id").and_then(Value::as_str) != Some(household_id)
        {
            return Ok(None);
        }
        let schema_version =
            map.get("schema_version")
                .and_then(Value::as_u64)
                .unwrap_or(u64::from(PERSONAL_WEALTH_SCHEMA_VERSION)) as u32;
        let stored_payload = map.get("payload").cloned().unwrap_or(Value::Null);
        let (ver, plain, _) = decode_pw_payload(
            self.cipher.as_ref(),
            collection,
            owner_id,
            household_id,
            doc_id,
            schema_version,
            &stored_payload,
        )?;
        let now = Utc::now();
        let created_at = map
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(now);
        let updated_at = map
            .get("updated_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(created_at);
        Ok(Some(PersonalWealthStoredDoc {
            doc_id: doc_id.to_string(),
            collection,
            owner_id: owner_id.to_string(),
            household_id: household_id.to_string(),
            revision: map.get("revision").and_then(Value::as_u64).unwrap_or(1),
            schema_version: ver,
            payload: plain,
            created_at,
            updated_at,
        }))
    }

    async fn pw_list_docs(
        &self,
        collection: PersonalWealthCollection,
        owner_id: &str,
        household_id: &str,
        limit: usize,
    ) -> Result<Vec<PersonalWealthStoredDoc>> {
        validate_document_id(owner_id)?;
        validate_document_id(household_id)?;
        let col = collection.as_collection_name();
        let raw_docs = self.list_all_documents(col).await?;
        let mut out = Vec::new();
        for raw in raw_docs {
            let map = firestore_fields_to_json(&raw.fields);
            if map.get("owner_id").and_then(Value::as_str) != Some(owner_id)
                || map.get("household_id").and_then(Value::as_str) != Some(household_id)
            {
                continue;
            }
            let Some(doc_id) = map.get("doc_id").and_then(Value::as_str) else {
                continue;
            };
            let schema_version =
                map.get("schema_version")
                    .and_then(Value::as_u64)
                    .unwrap_or(u64::from(PERSONAL_WEALTH_SCHEMA_VERSION)) as u32;
            let stored_payload = map.get("payload").cloned().unwrap_or(Value::Null);
            let (ver, plain, _) = decode_pw_payload(
                self.cipher.as_ref(),
                collection,
                owner_id,
                household_id,
                doc_id,
                schema_version,
                &stored_payload,
            )?;
            let now = Utc::now();
            let created_at = map
                .get("created_at")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or(now);
            let updated_at = map
                .get("updated_at")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or(created_at);
            out.push(PersonalWealthStoredDoc {
                doc_id: doc_id.to_string(),
                collection,
                owner_id: owner_id.to_string(),
                household_id: household_id.to_string(),
                revision: map.get("revision").and_then(Value::as_u64).unwrap_or(1),
                schema_version: ver,
                payload: plain,
                created_at,
                updated_at,
            });
        }
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        out.truncate(limit.clamp(1, 2_000));
        Ok(out)
    }

    async fn pw_delete_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
        expected_revision: Option<u64>,
    ) -> Result<bool> {
        let Some(existing) = self
            .pw_get_doc(collection, doc_id, owner_id, household_id)
            .await?
        else {
            return Ok(false);
        };
        if let Some(exp) = expected_revision {
            if exp != existing.revision {
                return Err(NamiError::Conflict(format!(
                    "Revision conflict deleting '{doc_id}': expected {exp}, current {}.",
                    existing.revision
                )));
            }
        }
        let col = collection.as_collection_name();
        let composite_id = format!("{owner_id}__{household_id}__{doc_id}");
        let rel = format!("{col}/{}", percent_encode_component(&composite_id));
        self.delete_document(&rel).await?;
        Ok(true)
    }

    async fn pw_export_household(&self, owner_id: &str, household_id: &str) -> Result<Value> {
        let mut by_col = IndexMap::new();
        for col in PersonalWealthCollection::ALL {
            let docs = self
                .pw_list_docs(col, owner_id, household_id, 2_000)
                .await?;
            by_col.insert(col, docs);
        }
        Ok(build_export_bundle(owner_id, household_id, by_col))
    }

    async fn pw_restore_household(
        &self,
        owner_id: &str,
        household_id: &str,
        bundle: &Value,
    ) -> Result<PersonalWealthRestoreSummary> {
        let validated = parse_and_validate_restore_bundle(owner_id, household_id, bundle)?;
        let mut summary = PersonalWealthRestoreSummary::default();
        for (col, doc_id, _ver, payload, migrated) in validated {
            self.pw_upsert_doc(col, &doc_id, owner_id, household_id, None, &payload)
                .await?;
            *summary
                .restored_counts
                .entry(col.as_collection_name().to_string())
                .or_insert(0) += 1;
            summary.total_restored += 1;
            if migrated {
                summary.migrated_docs += 1;
            }
        }
        Ok(summary)
    }

    async fn save_analysis_run(&self, record: &AnalysisRunRecord) -> Result<String> {
        validate_document_id(&record.run_id)?;
        let rel = format!(
            "{COL_ANALYSIS_RUNS}/{}",
            percent_encode_component(&record.run_id)
        );
        // Analysis runs are immutable once stored; reject silent mutation of an existing run_id.
        if self.get_document_raw(&rel, None).await?.is_some() {
            return Err(NamiError::Validation(format!(
                "Analysis run '{}' already exists and is immutable; create a child branch instead.",
                record.run_id
            )));
        }
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize analysis run: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected analysis run JSON object".to_string()))?;
        self.encrypt_sensitive_fields(COL_ANALYSIS_RUNS, obj, ANALYSIS_RUN_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Analysis run")?;
        self.upsert_document(&rel, obj).await?;
        Ok(record.run_id.clone())
    }

    async fn get_analysis_run(
        &self,
        owner_id: &str,
        run_id: &str,
    ) -> Result<Option<AnalysisRunRecord>> {
        if validate_document_id(run_id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_ANALYSIS_RUNS}/{}", percent_encode_component(run_id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_ANALYSIS_RUNS, &mut map, ANALYSIS_RUN_SENSITIVE_FIELDS)?;
        let rec: AnalysisRunRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
            NamiError::StoreUnavailable(format!("Failed to decode analysis run '{run_id}': {e}"))
        })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        if rec.expires_at.is_some_and(|exp| exp <= Utc::now()) {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn list_analysis_runs(
        &self,
        owner_id: &str,
        analysis_id: Option<&str>,
    ) -> Result<Vec<AnalysisRunRecord>> {
        let docs = self.list_all_documents(COL_ANALYSIS_RUNS).await?;
        let now = Utc::now();
        let mut out = Vec::new();
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(
                COL_ANALYSIS_RUNS,
                &mut map,
                ANALYSIS_RUN_SENSITIVE_FIELDS,
            )?;
            let Ok(rec) = serde_json::from_value::<AnalysisRunRecord>(Value::Object(map)) else {
                continue;
            };
            if rec.owner_id != owner_id {
                continue;
            }
            if rec.expires_at.is_some_and(|exp| exp <= now) {
                continue;
            }
            if let Some(aid) = analysis_id {
                if rec.analysis_id != aid {
                    continue;
                }
            }
            out.push(rec);
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(out)
    }

    async fn delete_analysis_run(&self, owner_id: &str, run_id: &str) -> Result<()> {
        if self.get_analysis_run(owner_id, run_id).await?.is_none() {
            return Ok(());
        }
        let rel = format!("{COL_ANALYSIS_RUNS}/{}", percent_encode_component(run_id));
        self.delete_document(&rel).await
    }

    async fn save_analysis_thread(
        &self,
        record: &AnalysisThreadRecord,
        expected_version: Option<u64>,
    ) -> Result<AnalysisThreadRecord> {
        validate_document_id(&record.analysis_id)?;
        let existing = self
            .get_analysis_thread(&record.owner_id, &record.analysis_id)
            .await?;
        if let Some(exp) = expected_version {
            let current_ver = existing.as_ref().map(|e| e.version).unwrap_or(0);
            if current_ver != exp {
                return Err(NamiError::Validation(format!(
                    "Analysis thread '{}' was updated in another tab or client (expected version {}, current {}). Reload or specify the latest parent run.",
                    record.analysis_id, exp, current_ver
                )));
            }
        }
        let mut next = record.clone();
        next.version = existing
            .map(|e| e.version + 1)
            .unwrap_or(record.version.max(1));
        next.updated_at = Utc::now();
        let rel = format!(
            "{COL_ANALYSIS_THREADS}/{}",
            percent_encode_component(&next.analysis_id)
        );
        let mut val = serde_json::to_value(&next).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize analysis thread: {e}"))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected analysis thread JSON object".to_string())
        })?;
        self.encrypt_sensitive_fields(COL_ANALYSIS_THREADS, obj, ANALYSIS_THREAD_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Analysis thread")?;
        self.upsert_document(&rel, obj).await?;
        Ok(next)
    }

    async fn get_analysis_thread(
        &self,
        owner_id: &str,
        analysis_id: &str,
    ) -> Result<Option<AnalysisThreadRecord>> {
        if validate_document_id(analysis_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_ANALYSIS_THREADS}/{}",
            percent_encode_component(analysis_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(
            COL_ANALYSIS_THREADS,
            &mut map,
            ANALYSIS_THREAD_SENSITIVE_FIELDS,
        )?;
        let rec: AnalysisThreadRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode analysis thread '{analysis_id}': {e}"
                ))
            })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn list_analysis_threads(&self, owner_id: &str) -> Result<Vec<AnalysisThreadRecord>> {
        let docs = self.list_all_documents(COL_ANALYSIS_THREADS).await?;
        let mut out = Vec::new();
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(
                COL_ANALYSIS_THREADS,
                &mut map,
                ANALYSIS_THREAD_SENSITIVE_FIELDS,
            )?;
            let Ok(rec) = serde_json::from_value::<AnalysisThreadRecord>(Value::Object(map)) else {
                continue;
            };
            if rec.owner_id != owner_id {
                continue;
            }
            out.push(rec);
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        Ok(out)
    }

    async fn delete_analysis_thread(&self, owner_id: &str, analysis_id: &str) -> Result<()> {
        if self
            .get_analysis_thread(owner_id, analysis_id)
            .await?
            .is_none()
        {
            return Ok(());
        }
        let rel = format!(
            "{COL_ANALYSIS_THREADS}/{}",
            percent_encode_component(analysis_id)
        );
        self.delete_document(&rel).await
    }

    async fn save_sizing_preview(&self, record: &SizingPreviewRecord) -> Result<()> {
        validate_document_id(&record.preview_id)?;
        let rel = format!(
            "{COL_ANALYSIS_PREVIEWS}/{}",
            percent_encode_component(&record.preview_id)
        );
        let mut val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize sizing preview record: {e}"))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected sizing preview JSON object".to_string())
        })?;
        self.encrypt_sensitive_fields(
            COL_ANALYSIS_PREVIEWS,
            obj,
            ANALYSIS_PREVIEW_SENSITIVE_FIELDS,
        )?;
        check_doc_size(&Value::Object(obj.clone()), "Sizing preview")?;
        self.upsert_document(&rel, obj).await?;
        Ok(())
    }

    async fn get_sizing_preview(
        &self,
        owner_id: &str,
        preview_id: &str,
    ) -> Result<Option<SizingPreviewRecord>> {
        if validate_document_id(preview_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_ANALYSIS_PREVIEWS}/{}",
            percent_encode_component(preview_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(
            COL_ANALYSIS_PREVIEWS,
            &mut map,
            ANALYSIS_PREVIEW_SENSITIVE_FIELDS,
        )?;
        let rec: SizingPreviewRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
            NamiError::StoreUnavailable(format!(
                "Failed to decode sizing preview '{preview_id}': {e}"
            ))
        })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        Ok(Some(rec))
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
    groups: IndexMap<String, PortfolioGroupRecord>,
    group_snapshots: HashMap<String, IndexMap<String, GroupSnapshotRecord>>,
    tags: IndexMap<String, TagDefinition>,
    tag_rules: IndexMap<String, TagRuleRecord>,
    instruments: IndexMap<String, InstrumentRecord>,
    transactions: IndexMap<String, TransactionRecord>,
    optimizations: IndexMap<String, SavedOptimizationRecord>,
    what_ifs: IndexMap<String, WhatIfScenarioRecord>,
    ps_scenario_sets: IndexMap<String, PredictiveScenarioSetRecord>,
    /// Stored as exact Firestore REST v1 typed `fields` maps so in-memory tests exercise the
    /// identical Firestore codec and tolerant decoder used in production.
    ps_runs_raw: IndexMap<String, Map<String, Value>>,
    ps_run_backups: IndexMap<String, PredictiveRunRepairBackup>,
    household_migration_backups: IndexMap<String, HouseholdMigrationBackup>,
    ps_forecasts: IndexMap<String, PredictiveForecastRecord>,
    ps_usage: HashMap<String, PredictiveMonthlyUsageDoc>,
    pw_docs: IndexMap<(PersonalWealthCollection, String, String, String), PersonalWealthStoredDoc>,
    analysis_runs: IndexMap<String, AnalysisRunRecord>,
    analysis_threads: IndexMap<String, AnalysisThreadRecord>,
    analysis_previews: IndexMap<String, SizingPreviewRecord>,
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
    cipher: Option<FieldCipher>,
}

impl InMemoryFirestoreStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_field_cipher(mut self, cipher: Option<FieldCipher>) -> Self {
        self.cipher = cipher;
        self
    }

    /// Inject a raw Firestore REST v1 `fields` map into `predictive_stress_runs` for testing
    /// legacy lossy `doubleValue` seeds (`1.6953916012712e+19`), mixed v1/v2 docs, and
    /// malformed records against the exact production decode path.
    pub fn insert_raw_predictive_stress_run_fields(
        &self,
        id: impl Into<String>,
        fields: Map<String, Value>,
    ) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ps_runs_raw.insert(id.into(), fields);
    }

    pub(crate) fn hydrate_local_snapshot(
        &self,
        portfolios: Vec<SavedPortfolioRecord>,
        groups: Vec<PortfolioGroupRecord>,
        pw_docs: Vec<PersonalWealthStoredDoc>,
    ) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for p in portfolios {
            st.portfolios.insert(p.id.clone(), p);
        }
        for g in groups {
            st.groups.insert(g.id.clone(), g);
        }
        for doc in pw_docs {
            let stored_payload = encode_pw_payload(
                self.cipher.as_ref(),
                doc.collection,
                &doc.owner_id,
                &doc.household_id,
                &doc.doc_id,
                &doc.payload,
            )?;
            let mut copy = doc.clone();
            copy.payload = stored_payload;
            st.pw_docs.insert(
                (doc.collection, doc.owner_id, doc.household_id, doc.doc_id),
                copy,
            );
        }
        Ok(())
    }

    pub(crate) fn extract_local_snapshot(
        &self,
    ) -> (
        Vec<SavedPortfolioRecord>,
        Vec<PortfolioGroupRecord>,
        Vec<PersonalWealthStoredDoc>,
    ) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let portfolios = st.portfolios.values().cloned().collect();
        let groups = st.groups.values().cloned().collect();
        let pw_docs = st
            .pw_docs
            .values()
            .filter_map(|doc| {
                let (ver, plain, _) = decode_pw_payload(
                    self.cipher.as_ref(),
                    doc.collection,
                    &doc.owner_id,
                    &doc.household_id,
                    &doc.doc_id,
                    doc.schema_version,
                    &doc.payload,
                )
                .ok()?;
                let mut copy = doc.clone();
                copy.schema_version = ver;
                copy.payload = plain;
                Some(copy)
            })
            .collect();
        (portfolios, groups, pw_docs)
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
        let groups: Vec<Value> = st
            .groups
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize group"))
            .collect();
        let tags: Vec<Value> = st
            .tags
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize tag"))
            .collect();
        let tag_rules: Vec<Value> = st
            .tag_rules
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize tag rule"))
            .collect();
        let instruments: Vec<Value> = st
            .instruments
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize instrument"))
            .collect();
        let transactions: Vec<Value> = st
            .transactions
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize transaction"))
            .collect();
        let optimizations: Vec<Value> = st
            .optimizations
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize optimization"))
            .collect();
        let what_ifs: Vec<Value> = st
            .what_ifs
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize what-if"))
            .collect();
        Ok(serde_json::json!({
            "scenarios": scenarios,
            "portfolios": portfolios,
            "portfolio_groups": groups,
            "tags": tags,
            "tag_rules": tag_rules,
            "instruments": instruments,
            "transactions": transactions,
            "saved_optimizations": optimizations,
            "what_if_scenarios": what_ifs,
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
        st.groups.clear();
        st.group_snapshots.clear();
        st.tags.clear();
        st.tag_rules.clear();
        st.instruments.clear();
        st.transactions.clear();
        st.optimizations.clear();
        st.what_ifs.clear();
        st.ps_scenario_sets.clear();
        st.ps_runs_raw.clear();
        st.ps_run_backups.clear();
        st.household_migration_backups.clear();
        st.ps_forecasts.clear();
        st.pw_docs.clear();
        st.analysis_runs.clear();
        st.analysis_threads.clear();
        // Deliberately preserve `audit` log and spend ledgers across purges!
        Ok(resp)
    }

    async fn ping(&self) -> Result<()> {
        Ok(())
    }

    async fn create_group(&self, record: &PortfolioGroupRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize group: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Portfolio group")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let gid = st.new_id("grp");
        let mut copy = record.clone();
        copy.id = gid.clone();
        st.groups.insert(gid.clone(), copy);
        st.group_snapshots.entry(gid.clone()).or_default();
        Ok(gid)
    }

    async fn get_group(&self, id: &str) -> Result<Option<PortfolioGroupRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.groups.get(id).cloned())
    }

    async fn list_groups(&self) -> Result<Vec<PortfolioGroupRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<PortfolioGroupRecord> = st.groups.values().cloned().collect();
        items.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(items)
    }

    async fn update_group(&self, id: &str, record: &PortfolioGroupRecord) -> Result<()> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize group: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Portfolio group")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.groups.contains_key(id) {
            return Err(NamiError::NotFound(format!(
                "Unknown portfolio group '{id}'"
            )));
        }
        let mut copy = record.clone();
        copy.id = id.to_string();
        st.groups.insert(id.to_string(), copy);
        Ok(())
    }

    async fn delete_group(&self, id: &str) -> Result<usize> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.groups.shift_remove(id);
        let removed_snaps = st.group_snapshots.remove(id).map(|m| m.len()).unwrap_or(0);
        Ok(removed_snaps)
    }

    async fn save_group_snapshot(
        &self,
        group_id: &str,
        record: &GroupSnapshotRecord,
    ) -> Result<String> {
        validate_document_id(group_id)?;
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize group snapshot: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Group snapshot")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.groups.contains_key(group_id) {
            return Err(NamiError::NotFound(format!(
                "Unknown portfolio group '{group_id}'"
            )));
        }
        let sid = st.new_id("gsn");
        let mut copy = record.clone();
        copy.id = sid.clone();
        copy.group_id = group_id.to_string();
        st.group_snapshots
            .entry(group_id.to_string())
            .or_default()
            .insert(sid.clone(), copy);
        Ok(sid)
    }

    async fn list_group_snapshots(&self, group_id: &str) -> Result<Vec<GroupSnapshotRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<GroupSnapshotRecord> = st
            .group_snapshots
            .get(group_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        items.sort_by_key(|a| std::cmp::Reverse(a.as_of_date));
        Ok(items)
    }

    async fn save_tag(&self, record: &TagDefinition) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("tag")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.tags.insert(id.clone(), copy);
        Ok(id)
    }

    async fn list_tags(&self) -> Result<Vec<TagDefinition>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<TagDefinition> = st.tags.values().cloned().collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(items)
    }

    async fn delete_tag(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.tags.shift_remove(id);
        Ok(())
    }

    async fn save_tag_rule(&self, record: &TagRuleRecord) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("tr")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.tag_rules.insert(id.clone(), copy);
        Ok(id)
    }

    async fn list_tag_rules(&self) -> Result<Vec<TagRuleRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<TagRuleRecord> = st.tag_rules.values().cloned().collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(items)
    }

    async fn delete_tag_rule(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.tag_rules.shift_remove(id);
        Ok(())
    }

    async fn save_instrument(&self, record: &InstrumentRecord) -> Result<String> {
        validate_document_id(&record.instrument_id)?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.instruments
            .insert(record.instrument_id.clone(), record.clone());
        Ok(record.instrument_id.clone())
    }

    async fn get_instrument(&self, instrument_id: &str) -> Result<Option<InstrumentRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.instruments.get(instrument_id).cloned())
    }

    async fn list_instruments(&self) -> Result<Vec<InstrumentRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<InstrumentRecord> = st.instruments.values().cloned().collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(items)
    }

    async fn delete_instrument(&self, instrument_id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.instruments.shift_remove(instrument_id);
        Ok(())
    }

    async fn save_transaction(&self, record: &TransactionRecord) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("tx")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.transactions.insert(id.clone(), copy);
        Ok(id)
    }

    async fn list_transactions(
        &self,
        portfolio_id: Option<&str>,
    ) -> Result<Vec<TransactionRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<TransactionRecord> = st
            .transactions
            .values()
            .filter(|t| portfolio_id.is_none_or(|pid| t.portfolio_id == pid))
            .cloned()
            .collect();
        items.sort_by_key(|t| std::cmp::Reverse((t.trade_date, t.created_at)));
        Ok(items)
    }

    async fn delete_transaction(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.transactions.shift_remove(id);
        Ok(())
    }

    async fn save_optimization(&self, record: &SavedOptimizationRecord) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("opt")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.optimizations.insert(id.clone(), copy);
        Ok(id)
    }

    async fn get_optimization(&self, id: &str) -> Result<Option<SavedOptimizationRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.optimizations.get(id).cloned())
    }

    async fn list_optimizations(&self) -> Result<Vec<SavedOptimizationRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<SavedOptimizationRecord> = st.optimizations.values().cloned().collect();
        items.sort_by_key(|o| std::cmp::Reverse(o.created_at));
        Ok(items)
    }

    async fn delete_optimization(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.optimizations.shift_remove(id);
        Ok(())
    }

    async fn save_what_if(&self, record: &WhatIfScenarioRecord) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("wif")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.what_ifs.insert(id.clone(), copy);
        Ok(id)
    }

    async fn get_what_if(&self, id: &str) -> Result<Option<WhatIfScenarioRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.what_ifs.get(id).cloned())
    }

    async fn list_what_ifs(&self) -> Result<Vec<WhatIfScenarioRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<WhatIfScenarioRecord> = st.what_ifs.values().cloned().collect();
        items.sort_by_key(|w| std::cmp::Reverse(w.created_at));
        Ok(items)
    }

    async fn delete_what_if(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.what_ifs.shift_remove(id);
        Ok(())
    }

    async fn save_predictive_scenario_set(
        &self,
        record: &PredictiveScenarioSetRecord,
    ) -> Result<String> {
        let val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive scenario set: {e}"))
        })?;
        check_doc_size(&val, "Predictive scenario set")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("pset")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.ps_scenario_sets.insert(id.clone(), copy);
        Ok(id)
    }

    async fn get_predictive_scenario_set(
        &self,
        id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveScenarioSetRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st
            .ps_scenario_sets
            .get(id)
            .filter(|r| r.owner_id == owner_id)
            .cloned())
    }

    async fn list_predictive_scenario_sets(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveScenarioSetRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<PredictiveScenarioSetRecord> = st
            .ps_scenario_sets
            .values()
            .filter(|r| r.owner_id == owner_id)
            .cloned()
            .collect();
        items.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        items.truncate(limit);
        Ok(items)
    }

    async fn delete_predictive_scenario_set(&self, id: &str, owner_id: &str) -> Result<bool> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let matches_owner = st
            .ps_scenario_sets
            .get(id)
            .is_some_and(|r| r.owner_id == owner_id);
        if !matches_owner {
            return Ok(false);
        }
        st.ps_scenario_sets.shift_remove(id);
        Ok(true)
    }

    async fn save_predictive_stress_run(
        &self,
        record: &PredictiveStressRunRecord,
    ) -> Result<String> {
        let mut v2 = record.clone();
        populate_v2_seed_metadata(&mut v2);
        let mut val = serde_json::to_value(&v2).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive stress run: {e}"))
        })?;
        check_doc_size(&val, "Predictive stress run")?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected predictive stress run JSON object".to_string())
        })?;
        obj.remove("id");
        let fields = json_to_firestore_fields(obj);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("psrun")
        } else {
            record.id.trim().to_string()
        };
        st.ps_runs_raw.insert(id.clone(), fields);
        Ok(id)
    }

    async fn get_predictive_stress_run(
        &self,
        id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveStressRunRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(fields) = st.ps_runs_raw.get(id) else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(fields);
        map.insert("id".to_string(), Value::String(id.to_string()));
        match decode_predictive_run_json(Value::Object(map)) {
            Ok(rec) => Ok((rec.owner_id == owner_id).then_some(rec)),
            Err(damaged) => {
                if damaged.owner_id.as_deref() != Some(owner_id) {
                    return Ok(None);
                }
                Err(NamiError::Validation(format!(
                    "Predictive stress run '{id}' is damaged and unreadable: {}",
                    damaged.reason
                )))
            }
        }
    }

    async fn list_predictive_stress_runs(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveStressRunRecord>> {
        let report = self
            .list_predictive_stress_runs_with_diagnostics(owner_id, limit)
            .await?;
        Ok(report.runs)
    }

    async fn list_predictive_stress_runs_with_diagnostics(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<PredictiveRunHistoryReport> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut runs = Vec::new();
        let mut damaged_runs = Vec::new();
        let mut total_scanned = 0usize;
        for (id, fields) in &st.ps_runs_raw {
            let mut map = firestore_fields_to_json(fields);
            let raw_owner = map.get("owner_id").and_then(Value::as_str);
            if raw_owner.is_some() && raw_owner != Some(owner_id) {
                continue;
            }
            total_scanned += 1;
            map.insert("id".to_string(), Value::String(id.clone()));
            match decode_predictive_run_json(Value::Object(map)) {
                Ok(rec) => {
                    if rec.owner_id == owner_id {
                        runs.push(rec);
                    }
                }
                Err(dmg) => {
                    if dmg.owner_id.is_none() || dmg.owner_id.as_deref() == Some(owner_id) {
                        damaged_runs.push(*dmg);
                    }
                }
            }
        }
        runs.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        let valid_count = runs.len();
        let degraded_seed_count = runs
            .iter()
            .filter(|r| r.exact_replay_available == Some(false))
            .count();
        let damaged_count = damaged_runs.len();
        runs.truncate(limit);
        Ok(PredictiveRunHistoryReport {
            runs,
            damaged_runs,
            total_scanned,
            valid_count,
            degraded_seed_count,
            damaged_count,
        })
    }

    async fn list_raw_predictive_stress_run_docs(
        &self,
        owner_id: &str,
    ) -> Result<Vec<(String, Value)>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for (id, fields) in &st.ps_runs_raw {
            let mut map = firestore_fields_to_json(fields);
            let raw_owner = map.get("owner_id").and_then(Value::as_str);
            if raw_owner.is_some() && raw_owner != Some(owner_id) {
                continue;
            }
            map.insert("id".to_string(), Value::String(id.clone()));
            out.push((id.clone(), Value::Object(map)));
        }
        Ok(out)
    }

    async fn put_raw_predictive_stress_run_doc(&self, id: &str, doc: &Value) -> Result<()> {
        let mut obj = doc
            .as_object()
            .ok_or_else(|| {
                NamiError::Validation("Raw predictive run document must be a JSON object.".into())
            })?
            .clone();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Predictive stress run")?;
        let fields = json_to_firestore_fields(&obj);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ps_runs_raw.insert(id.to_string(), fields);
        Ok(())
    }

    async fn save_predictive_run_repair_backup(
        &self,
        backup: &PredictiveRunRepairBackup,
    ) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ps_run_backups
            .insert(backup.backup_id.clone(), backup.clone());
        Ok(backup.backup_id.clone())
    }

    async fn get_predictive_run_repair_backup(
        &self,
        backup_id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveRunRepairBackup>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st
            .ps_run_backups
            .get(backup_id)
            .filter(|b| b.owner_id == owner_id)
            .cloned())
    }

    async fn save_household_migration_backup(
        &self,
        backup: &HouseholdMigrationBackup,
    ) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.household_migration_backups
            .insert(backup.backup_id.clone(), backup.clone());
        Ok(backup.backup_id.clone())
    }

    async fn get_household_migration_backup(
        &self,
        backup_id: &str,
    ) -> Result<Option<HouseholdMigrationBackup>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.household_migration_backups.get(backup_id).cloned())
    }

    async fn save_predictive_forecast(&self, record: &PredictiveForecastRecord) -> Result<String> {
        let val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive forecast: {e}"))
        })?;
        check_doc_size(&val, "Predictive forecast")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("psfc")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.ps_forecasts.insert(id.clone(), copy);
        Ok(id)
    }

    async fn list_predictive_forecasts(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveForecastRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<PredictiveForecastRecord> = st
            .ps_forecasts
            .values()
            .filter(|r| r.owner_id == owner_id)
            .cloned()
            .collect();
        items.sort_by(|a, b| {
            a.forecast_date
                .cmp(&b.forecast_date)
                .then_with(|| a.created_at.cmp(&b.created_at))
        });
        if items.len() > limit {
            let start = items.len() - limit;
            items = items.split_off(start);
        }
        Ok(items)
    }

    async fn update_predictive_forecast_outcome(
        &self,
        id: &str,
        owner_id: &str,
        realized_loss_pct: f64,
    ) -> Result<Option<PredictiveForecastRecord>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = st.ps_forecasts.get_mut(id) else {
            return Ok(None);
        };
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        rec.realized_loss_pct = Some(realized_loss_pct);
        rec.realized_recorded_at = Some(Utc::now());
        rec.breach_95 = Some(realized_loss_pct > rec.baseline_var_95_pct);
        rec.breach_99 = Some(realized_loss_pct > rec.baseline_var_99_pct);
        Ok(Some(rec.clone()))
    }

    async fn reserve_predictive_stress_budget(
        &self,
        month_key: &str,
        owner_id: &str,
        amount_usd: f64,
        monthly_cap_usd: f64,
    ) -> Result<bool> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = format!("{month_key}__{owner_id}");
        let doc = st
            .ps_usage
            .entry(key)
            .or_insert_with(|| PredictiveMonthlyUsageDoc {
                month_key: month_key.to_string(),
                owner_id: owner_id.to_string(),
                ..Default::default()
            });
        if doc.spent_usd + doc.reserved_usd + amount_usd > monthly_cap_usd + 1e-12 {
            return Ok(false);
        }
        doc.reserved_usd += amount_usd;
        doc.updated_at = Some(Utc::now());
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    async fn settle_predictive_stress_budget(
        &self,
        month_key: &str,
        owner_id: &str,
        reserved_usd: f64,
        actual_usd: f64,
        tokens_in: u64,
        tokens_out: u64,
        calls: u64,
    ) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = format!("{month_key}__{owner_id}");
        let doc = st
            .ps_usage
            .entry(key)
            .or_insert_with(|| PredictiveMonthlyUsageDoc {
                month_key: month_key.to_string(),
                owner_id: owner_id.to_string(),
                ..Default::default()
            });
        doc.reserved_usd = (doc.reserved_usd - reserved_usd).max(0.0);
        doc.spent_usd += actual_usd;
        doc.tokens_in += tokens_in;
        doc.tokens_out += tokens_out;
        doc.calls += calls;
        if calls > 0 {
            doc.refreshes += 1;
        }
        doc.updated_at = Some(Utc::now());
        Ok(())
    }

    async fn get_predictive_stress_usage(
        &self,
        month_key: &str,
        owner_id: &str,
    ) -> Result<PredictiveMonthlyUsageDoc> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = format!("{month_key}__{owner_id}");
        Ok(st
            .ps_usage
            .get(&key)
            .cloned()
            .unwrap_or_else(|| PredictiveMonthlyUsageDoc {
                month_key: month_key.to_string(),
                owner_id: owner_id.to_string(),
                ..Default::default()
            }))
    }

    async fn pw_upsert_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
        expected_revision: Option<u64>,
        payload: &Value,
    ) -> Result<u64> {
        validate_pw_identifiers(doc_id, owner_id, household_id)?;
        let encoded_payload = encode_pw_payload(
            self.cipher.as_ref(),
            collection,
            owner_id,
            household_id,
            doc_id,
            payload,
        )?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = (
            collection,
            owner_id.to_string(),
            household_id.to_string(),
            doc_id.to_string(),
        );
        let now = Utc::now();
        let (created_at, next_rev) = if let Some(existing) = st.pw_docs.get(&key) {
            if let Some(exp) = expected_revision {
                if exp != existing.revision {
                    return Err(NamiError::Conflict(format!(
                        "Revision conflict on '{doc_id}': expected {exp}, current {}.",
                        existing.revision
                    )));
                }
            }
            (existing.created_at, existing.revision.saturating_add(1))
        } else {
            if let Some(exp) = expected_revision {
                if exp != 0 {
                    return Err(NamiError::Conflict(format!(
                        "Revision conflict on new document '{doc_id}': expected {exp}, current 0."
                    )));
                }
            }
            (now, 1)
        };
        st.pw_docs.insert(
            key,
            PersonalWealthStoredDoc {
                doc_id: doc_id.to_string(),
                collection,
                owner_id: owner_id.to_string(),
                household_id: household_id.to_string(),
                revision: next_rev,
                schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
                payload: encoded_payload,
                created_at,
                updated_at: now,
            },
        );
        Ok(next_rev)
    }

    async fn pw_get_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
    ) -> Result<Option<PersonalWealthStoredDoc>> {
        validate_pw_identifiers(doc_id, owner_id, household_id)?;
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = (
            collection,
            owner_id.to_string(),
            household_id.to_string(),
            doc_id.to_string(),
        );
        let Some(doc) = st.pw_docs.get(&key) else {
            return Ok(None);
        };
        let (ver, plain, _) = decode_pw_payload(
            self.cipher.as_ref(),
            collection,
            owner_id,
            household_id,
            doc_id,
            doc.schema_version,
            &doc.payload,
        )?;
        let mut copy = doc.clone();
        copy.schema_version = ver;
        copy.payload = plain;
        Ok(Some(copy))
    }

    async fn pw_list_docs(
        &self,
        collection: PersonalWealthCollection,
        owner_id: &str,
        household_id: &str,
        limit: usize,
    ) -> Result<Vec<PersonalWealthStoredDoc>> {
        validate_document_id(owner_id)?;
        validate_document_id(household_id)?;
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for ((col, ow, hh, _), doc) in &st.pw_docs {
            if *col != collection || ow != owner_id || hh != household_id {
                continue;
            }
            let (ver, plain, _) = decode_pw_payload(
                self.cipher.as_ref(),
                collection,
                owner_id,
                household_id,
                &doc.doc_id,
                doc.schema_version,
                &doc.payload,
            )?;
            let mut copy = doc.clone();
            copy.schema_version = ver;
            copy.payload = plain;
            out.push(copy);
        }
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        out.truncate(limit.clamp(1, 2_000));
        Ok(out)
    }

    async fn pw_delete_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
        expected_revision: Option<u64>,
    ) -> Result<bool> {
        validate_pw_identifiers(doc_id, owner_id, household_id)?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = (
            collection,
            owner_id.to_string(),
            household_id.to_string(),
            doc_id.to_string(),
        );
        let Some(existing) = st.pw_docs.get(&key) else {
            return Ok(false);
        };
        if let Some(exp) = expected_revision {
            if exp != existing.revision {
                return Err(NamiError::Conflict(format!(
                    "Revision conflict deleting '{doc_id}': expected {exp}, current {}.",
                    existing.revision
                )));
            }
        }
        st.pw_docs.shift_remove(&key);
        Ok(true)
    }

    async fn pw_export_household(&self, owner_id: &str, household_id: &str) -> Result<Value> {
        let mut by_col = IndexMap::new();
        for col in PersonalWealthCollection::ALL {
            let docs = self
                .pw_list_docs(col, owner_id, household_id, 2_000)
                .await?;
            by_col.insert(col, docs);
        }
        Ok(build_export_bundle(owner_id, household_id, by_col))
    }

    async fn pw_restore_household(
        &self,
        owner_id: &str,
        household_id: &str,
        bundle: &Value,
    ) -> Result<PersonalWealthRestoreSummary> {
        let validated = parse_and_validate_restore_bundle(owner_id, household_id, bundle)?;
        let mut summary = PersonalWealthRestoreSummary::default();
        for (col, doc_id, _ver, payload, migrated) in validated {
            self.pw_upsert_doc(col, &doc_id, owner_id, household_id, None, &payload)
                .await?;
            *summary
                .restored_counts
                .entry(col.as_collection_name().to_string())
                .or_insert(0) += 1;
            summary.total_restored += 1;
            if migrated {
                summary.migrated_docs += 1;
            }
        }
        Ok(summary)
    }

    async fn save_analysis_run(&self, record: &AnalysisRunRecord) -> Result<String> {
        validate_document_id(&record.run_id)?;
        let val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize analysis run: {e}")))?;
        check_doc_size(&val, "Analysis run")?;
        let mut st = self.state.lock().expect("in-memory store lock");
        if st.analysis_runs.contains_key(&record.run_id) {
            return Err(NamiError::Validation(format!(
                "Analysis run '{}' already exists and is immutable; create a child branch instead.",
                record.run_id
            )));
        }
        st.analysis_runs
            .insert(record.run_id.clone(), record.clone());
        Ok(record.run_id.clone())
    }

    async fn get_analysis_run(
        &self,
        owner_id: &str,
        run_id: &str,
    ) -> Result<Option<AnalysisRunRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let now = Utc::now();
        Ok(st
            .analysis_runs
            .get(run_id)
            .filter(|r| r.owner_id == owner_id && r.expires_at.is_none_or(|e| e > now))
            .cloned())
    }

    async fn list_analysis_runs(
        &self,
        owner_id: &str,
        analysis_id: Option<&str>,
    ) -> Result<Vec<AnalysisRunRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let now = Utc::now();
        let mut out: Vec<AnalysisRunRecord> = st
            .analysis_runs
            .values()
            .filter(|r| {
                r.owner_id == owner_id
                    && r.expires_at.is_none_or(|e| e > now)
                    && analysis_id.is_none_or(|aid| r.analysis_id == aid)
            })
            .cloned()
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(out)
    }

    async fn delete_analysis_run(&self, owner_id: &str, run_id: &str) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        if st
            .analysis_runs
            .get(run_id)
            .is_some_and(|r| r.owner_id == owner_id)
        {
            st.analysis_runs.shift_remove(run_id);
        }
        Ok(())
    }

    async fn save_analysis_thread(
        &self,
        record: &AnalysisThreadRecord,
        expected_version: Option<u64>,
    ) -> Result<AnalysisThreadRecord> {
        validate_document_id(&record.analysis_id)?;
        let mut st = self.state.lock().expect("in-memory store lock");
        let existing = st
            .analysis_threads
            .get(&record.analysis_id)
            .filter(|t| t.owner_id == record.owner_id)
            .cloned();
        if let Some(exp) = expected_version {
            let current_ver = existing.as_ref().map(|e| e.version).unwrap_or(0);
            if current_ver != exp {
                return Err(NamiError::Validation(format!(
                    "Analysis thread '{}' was updated in another tab or client (expected version {}, current {}). Reload or specify the latest parent run.",
                    record.analysis_id, exp, current_ver
                )));
            }
        }
        let mut next = record.clone();
        next.version = existing
            .map(|e| e.version + 1)
            .unwrap_or(record.version.max(1));
        next.updated_at = Utc::now();
        st.analysis_threads
            .insert(next.analysis_id.clone(), next.clone());
        Ok(next)
    }

    async fn get_analysis_thread(
        &self,
        owner_id: &str,
        analysis_id: &str,
    ) -> Result<Option<AnalysisThreadRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st
            .analysis_threads
            .get(analysis_id)
            .filter(|t| t.owner_id == owner_id)
            .cloned())
    }

    async fn list_analysis_threads(&self, owner_id: &str) -> Result<Vec<AnalysisThreadRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let mut out: Vec<AnalysisThreadRecord> = st
            .analysis_threads
            .values()
            .filter(|t| t.owner_id == owner_id)
            .cloned()
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        Ok(out)
    }

    async fn delete_analysis_thread(&self, owner_id: &str, analysis_id: &str) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        if st
            .analysis_threads
            .get(analysis_id)
            .is_some_and(|t| t.owner_id == owner_id)
        {
            st.analysis_threads.shift_remove(analysis_id);
        }
        Ok(())
    }

    async fn save_sizing_preview(&self, record: &SizingPreviewRecord) -> Result<()> {
        validate_document_id(&record.preview_id)?;
        let mut st = self.state.lock().expect("in-memory store lock");
        st.analysis_previews
            .insert(record.preview_id.clone(), record.clone());
        Ok(())
    }

    async fn get_sizing_preview(
        &self,
        owner_id: &str,
        preview_id: &str,
    ) -> Result<Option<SizingPreviewRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st
            .analysis_previews
            .get(preview_id)
            .filter(|p| p.owner_id == owner_id)
            .cloned())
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
            privacy_mode: false,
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
                positions: Vec::new(),
                benchmark: None,
                default_nav: None,
                reporting_currency: None,
                tags: Vec::new(),
                is_default: false,
                archived: false,
                account: None,
                brokerage: None,
                tax_wrapper: None,
                sort_order: 0,
                portfolio_role: Default::default(),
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
                    holdings_mode: nami_core::schemas::PortfolioHoldingsMode::Weights,
                    position_quantities: None,
                    positions: Vec::new(),
                    reporting_currency: None,
                    nav: None,
                    gross_assets: None,
                    total_liabilities: None,
                    mark_prices: None,
                    fx_rates: None,
                    cash_flows: Vec::new(),
                    valuation_manifest: None,
                    notes: String::new(),
                    created_at: Utc::now(),
                    created_by: "admin".to_string(),
                    owner_label: None,
                    corporate_action_basis: None,
                    snapshot_provenance: None,
                    effective_pricing_date: None,
                    effective_fx_date: None,
                    pricing_complete: None,
                    missing_price_tickers: Vec::new(),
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

    #[tokio::test]
    async fn rest_store_encrypts_sensitive_portfolio_fields_and_reads_legacy_unencrypted() {
        let stored_fields: Arc<Mutex<HashMap<String, Map<String, Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let sf = stored_fields.clone();

        let server = MockServer::start(move |req| {
            let p = req.path.as_str();
            let root = "/v1/projects/proj/databases/(default)/documents";
            if req.method == "POST" && p == format!("{root}/portfolios") {
                let body: Value = serde_json::from_str(&req.body).unwrap();
                let fields = body["fields"].as_object().unwrap().clone();
                sf.lock().unwrap().insert("p_enc".to_string(), fields.clone());
                return MockResponse::json(
                    200,
                    serde_json::json!({
                        "name": "projects/proj/databases/(default)/documents/portfolios/p_enc",
                        "fields": fields
                    }),
                );
            }
            if req.method == "GET" && p == format!("{root}/portfolios/p_enc") {
                if let Some(fields) = sf.lock().unwrap().get("p_enc").cloned() {
                    return MockResponse::json(
                        200,
                        serde_json::json!({
                            "name": "projects/proj/databases/(default)/documents/portfolios/p_enc",
                            "fields": fields
                        }),
                    );
                }
            }
            if req.method == "GET" && p == format!("{root}/portfolios/p_legacy") {
                return MockResponse::json(
                    200,
                    serde_json::json!({
                        "name": "projects/proj/databases/(default)/documents/portfolios/p_legacy",
                        "fields": {
                            "name": { "stringValue": "Legacy Plain" },
                            "description": { "stringValue": "plain text" },
                            "created_at": { "timestampValue": "2026-06-01T00:00:00Z" },
                            "created_by": { "stringValue": "admin" },
                            "holdings_mode": { "stringValue": "weights" },
                            "holdings": { "mapValue": { "fields": { "AAPL": { "doubleValue": 1.0 } } } },
                            "tags": { "arrayValue": {} },
                            "is_default": { "booleanValue": false }
                        }
                    }),
                );
            }
            MockResponse::text(404, "not found")
        })
        .await;

        let cipher = FieldCipher::from_encoded_key(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        let auth = Arc::new(StaticTokenProvider::new("tok"));
        let store_enc = FirestoreRestStore::with_base_url("proj", auth.clone(), server.base_url())
            .unwrap()
            .with_field_cipher(Some(cipher));

        let mut holdings = IndexMap::new();
        holdings.insert("NVDA".to_string(), 1.0);
        let rec = SavedPortfolioRecord {
            id: String::new(),
            name: "Encrypted Book".to_string(),
            description: "sensitive note".to_string(),
            created_at: Utc::now(),
            updated_at: None,
            created_by: "admin".to_string(),
            owner_label: None,
            holdings_mode: nami_core::schemas::PortfolioHoldingsMode::Weights,
            holdings,
            position_quantities: None,
            positions: Vec::new(),
            benchmark: None,
            default_nav: None,
            reporting_currency: Some("JPY".to_string()),
            tags: vec![],
            is_default: false,
            archived: false,
            account: None,
            brokerage: None,
            tax_wrapper: None,
            sort_order: 0,
            portfolio_role: Default::default(),
        };

        let pid = store_enc.create_portfolio(&rec).await.unwrap();
        assert_eq!(pid, "p_enc");

        // Verify stored Firestore fields are encrypted envelopes (no plaintext ticker/note!)
        {
            let raw = stored_fields.lock().unwrap().get("p_enc").unwrap().clone();
            let holdings_wire = raw["holdings"]["stringValue"].as_str().unwrap();
            assert!(is_encrypted_envelope(holdings_wire));
            assert!(!holdings_wire.contains("NVDA"));
            let desc_wire = raw["description"]["stringValue"].as_str().unwrap();
            assert!(is_encrypted_envelope(desc_wire));
        }

        // Reading with the key decrypts seamlessly
        let loaded = store_enc.get_portfolio("p_enc").await.unwrap().unwrap();
        assert_eq!(loaded.description, "sensitive note");
        assert!((loaded.holdings["NVDA"] - 1.0).abs() < 1e-12);

        // Reading legacy unencrypted doc with key enabled still works transparently
        let legacy = store_enc.get_portfolio("p_legacy").await.unwrap().unwrap();
        assert_eq!(legacy.name, "Legacy Plain");
        assert!((legacy.holdings["AAPL"] - 1.0).abs() < 1e-12);

        // Reading encrypted doc WITHOUT key fails closed!
        let store_no_key =
            FirestoreRestStore::with_base_url("proj", auth, server.base_url()).unwrap();
        assert!(matches!(
            store_no_key.get_portfolio("p_enc").await,
            Err(NamiError::Config(_))
        ));
    }

    #[tokio::test]
    async fn firestore_codec_roundtrips_u64_boundaries_and_isolates_damaged_predictive_runs() {
        // 1. Exact Firestore codec round-trip for 2^53-1, 2^53+1, i64::MAX, i64::MAX+1, u64::MAX
        let boundary_vals: [u64; 6] = [
            0,
            9_007_199_254_740_991, // 2^53 - 1
            9_007_199_254_740_993, // 2^53 + 1
            i64::MAX as u64,       // 2^63 - 1
            (i64::MAX as u64) + 1, // 2^63
            u64::MAX,              // 2^64 - 1
        ];
        for v in boundary_vals {
            let fv = json_to_firestore_value(Some("seed"), &Value::Number(v.into()));
            if v > i64::MAX as u64 {
                assert!(
                    fv.get("doubleValue").is_none(),
                    "u64 > i64::MAX must never encode to lossy doubleValue"
                );
            }
            let decoded = firestore_value_to_json(&fv);
            assert_eq!(decoded.as_u64(), Some(v), "lossless codec mismatch for {v}");
        }

        // 2. Mixed valid v2, legacy lossy doubleValue (1.6953916012712e+19), and malformed doc
        let store = InMemoryFirestoreStore::new();
        let make_run_obj = |id: &str,
                            seed_val: Value,
                            tail_seed_val: Value|
         -> Map<String, Value> {
            let rep_path = serde_json::json!({
                "path_index": 50,
                "percentile_rank": 0.995,
                "seed": tail_seed_val,
                "sampler_version": "fhs-mc-v1",
                "portfolio_loss_reporting": 720000.0,
                "portfolio_loss_pct": 0.109
            });
            let baseline = serde_json::json!({
                "label": "FHS Baseline",
                "metric_kind": "fhs_baseline",
                "is_predictive_var": true,
                "num_paths": 10000,
                "var_95_pct": 0.05,
                "var_95_reporting": 330000.0,
                "var_95_se_pct": 0.001,
                "es_95_pct": 0.07,
                "es_95_reporting": 462000.0,
                "es_95_se_pct": 0.002,
                "var_99_pct": 0.09,
                "var_99_reporting": 594000.0,
                "var_99_se_pct": 0.002,
                "es_99_pct": 0.11,
                "es_99_reporting": 726000.0,
                "es_99_se_pct": 0.003,
                "mean_loss_pct": 0.001,
                "mean_loss_reporting": 6600.0,
                "median_loss_pct": 0.0,
                "median_loss_reporting": 0.0,
                "max_loss_pct": 0.18,
                "max_loss_reporting": 1188000.0,
                "tail_drivers": serde_json::to_value(nami_core::predictive_stress::TailDriversBreakdown::default()).unwrap(),
                "representative_tail_path": rep_path,
                "conditioning": serde_json::to_value(nami_core::predictive_stress::ConditioningDiagnostics::default()).unwrap()
            });
            let book = serde_json::json!({
                "book_id": "pf_1",
                "book_name": "Synthetic",
                "scope_kind": "portfolio",
                "is_consolidated": false,
                "nav_reporting": 6600000.0,
                "reporting_currency": "JPY",
                "holdings_snapshot_id": "hold_1",
                "data_quality": {
                    "as_of_date": "2026-12-11",
                    "latest_factor_date": "2026-12-07",
                    "factor_history_weeks": 156,
                    "stale_days": 0,
                    "is_stale": false,
                    "modeled_exposure_pct": 1.0,
                    "excluded_exposure_pct": 0.0,
                    "excluded_exposure_reporting": 0.0
                },
                "baseline": baseline
            });
            serde_json::json!({
                "job_id": "psjob_1",
                "owner_id": "admin",
                "created_at": "2026-12-12T10:00:00Z",
                "mode": "baseline",
                "market_snapshot_id": "mkt_1",
                "holdings_snapshot_id": "hold_1",
                "result_cache_key": format!("ck_{id}"),
                "market_as_of_date": "2026-12-11",
                "horizon_weeks": 1.0,
                "sampler_version": "fhs-mc-v1",
                "seed": seed_val,
                "settings": {
                    "horizon_weeks": 1.0,
                    "num_paths": 10000,
                    "batch_size": 2500,
                    "seed": seed_val,
                    "reporting_currency": "JPY"
                },
                "books": [book],
                "runtime_ms": 25,
                "peak_batch_memory_bytes": 1024,
                "excluded_from_automated_optimization": true,
                "disclaimer": "Experimental"
            })
            .as_object()
            .unwrap()
            .clone()
        };

        // Valid v2 run with u64::MAX stream seed
        let v2_obj = make_run_obj(
            "psrun_valid",
            Value::Number(42u64.into()),
            Value::Number(u64::MAX.into()),
        );
        let v2_rec = decode_predictive_run_json({
            let mut m = v2_obj;
            m.insert("id".to_string(), Value::String("psrun_valid".to_string()));
            Value::Object(m)
        })
        .unwrap();
        store.save_predictive_stress_run(&v2_rec).await.unwrap();

        // Legacy Firestore doc with doubleValue 1.6953916012712e+19 (exact observed failure mode!)
        let lossy_num: Value = serde_json::from_str("1.6953916012712e+19").unwrap();
        let legacy_obj = make_run_obj("psrun_legacy_lossy", Value::Number(42u64.into()), lossy_num);
        store.insert_raw_predictive_stress_run_fields(
            "psrun_legacy_lossy",
            json_to_firestore_fields(&legacy_obj),
        );

        // Completely malformed doc
        let mut bad_fields = Map::new();
        bad_fields.insert(
            "owner_id".to_string(),
            serde_json::json!({ "stringValue": "admin" }),
        );
        bad_fields.insert(
            "books".to_string(),
            serde_json::json!({ "stringValue": "corrupt" }),
        );
        store.insert_raw_predictive_stress_run_fields("psrun_malformed", bad_fields);

        // Listing MUST NOT 503: returns both valid & salvaged runs + isolates malformed doc!
        let report = store
            .list_predictive_stress_runs_with_diagnostics("admin", 50)
            .await
            .unwrap();
        assert_eq!(report.total_scanned, 3);
        assert_eq!(report.valid_count, 2);
        assert_eq!(report.degraded_seed_count, 1);
        assert_eq!(report.damaged_count, 1);
        assert_eq!(report.damaged_runs[0].id, "psrun_malformed");

        let valid = report.runs.iter().find(|r| r.id == "psrun_valid").unwrap();
        assert_eq!(
            valid.books[0].baseline.representative_tail_path.seed,
            u64::MAX
        );
        assert_eq!(
            valid.books[0]
                .baseline
                .representative_tail_path
                .seed_str
                .as_deref(),
            Some("18446744073709551615")
        );
        assert_eq!(valid.exact_replay_available, Some(true));

        let salvaged = report
            .runs
            .iter()
            .find(|r| r.id == "psrun_legacy_lossy")
            .unwrap();
        assert_eq!(salvaged.exact_replay_available, Some(false));
        assert_eq!(
            salvaged.books[0]
                .baseline
                .representative_tail_path
                .replay_exact,
            Some(false)
        );
        assert!(salvaged.books[0]
            .baseline
            .representative_tail_path
            .raw_unrecoverable_seed
            .is_some());
    }
}
