//! Personal Wealth persistence helpers: AES-256-GCM payload encryption with AAD binding,
//! strict owner/household scoping, fail-closed schema migration, backup/restore validation,
//! and an optional atomic file-backed store for disposable local restart verification.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use nami_core::analysis::{AnalysisRunRecord, AnalysisThreadRecord};
use nami_core::errors::{NamiError, Result};
use nami_core::personal_wealth::{
    migrate_personal_wealth_payload, PersonalWealthCollection, PersonalWealthRestoreSummary,
    PersonalWealthStoredDoc, PERSONAL_WEALTH_SCHEMA_VERSION,
};
use nami_core::predictive_stress::{
    PredictiveForecastRecord, PredictiveMonthlyUsageDoc, PredictiveScenarioSetRecord,
    PredictiveStressRunRecord,
};
use nami_core::schemas::{
    AuditEntry, DailyUsageDoc, OAuthAuthCodeRecord, OAuthClientRecord, PortfolioSnapshotRecord,
    PurgeResponse, SavedPortfolioRecord, SavedScenarioListItem, SavedScenarioRecord,
    SharedSnapshotRecord,
};
use nami_core::traits::PersistenceStore;
use nami_core::wealth::{
    GroupSnapshotRecord, InstrumentRecord, PortfolioGroupRecord, SavedOptimizationRecord,
    TagDefinition, TagRuleRecord, TransactionRecord, WhatIfScenarioRecord,
};

use crate::crypto::{is_encrypted_envelope, FieldCipher};
use crate::firestore::{InMemoryFirestoreStore, MAX_FIRESTORE_DOC_BYTES};
use crate::validate_document_id;

/// Validate owner, household, and document IDs fail-closed before touching storage.
pub fn validate_pw_identifiers(doc_id: &str, owner_id: &str, household_id: &str) -> Result<()> {
    validate_document_id(doc_id)?;
    validate_document_id(owner_id)?;
    validate_document_id(household_id)?;
    Ok(())
}

/// Build the Associated Authenticated Data (AAD) string binding ciphertext to its
/// collection, authenticated principal, household, and document ID.
pub fn pw_aad(
    collection: PersonalWealthCollection,
    owner_id: &str,
    household_id: &str,
    doc_id: &str,
) -> String {
    format!(
        "{}/{}/{}/{}",
        collection.as_collection_name(),
        owner_id,
        household_id,
        doc_id
    )
}

/// Encode `payload` for at-rest storage, encrypting with `FieldCipher` when configured.
pub fn encode_pw_payload(
    cipher: Option<&FieldCipher>,
    collection: PersonalWealthCollection,
    owner_id: &str,
    household_id: &str,
    doc_id: &str,
    payload: &Value,
) -> Result<Value> {
    let raw_bytes = serde_json::to_vec(payload)
        .map_err(|e| NamiError::Internal(format!("Failed to serialize wealth document: {e}")))?;
    if raw_bytes.len() > MAX_FIRESTORE_DOC_BYTES {
        return Err(NamiError::TooLarge(format!(
            "Personal wealth document '{doc_id}' exceeds {} byte limit.",
            MAX_FIRESTORE_DOC_BYTES
        )));
    }
    match cipher {
        Some(c) => {
            let aad = pw_aad(collection, owner_id, household_id, doc_id);
            let enc = c.encrypt_json(&aad, payload)?;
            Ok(Value::String(enc))
        }
        None => Ok(payload.clone()),
    }
}

/// Decode and migrate `payload` from storage. Fails closed if ciphertext is encountered
/// without a valid key or if `schema_version` exceeds the binary's supported version.
pub fn decode_pw_payload(
    cipher: Option<&FieldCipher>,
    collection: PersonalWealthCollection,
    owner_id: &str,
    household_id: &str,
    doc_id: &str,
    schema_version: u32,
    stored_payload: &Value,
) -> Result<(u32, Value, bool)> {
    let plain = match stored_payload {
        Value::String(s) if is_encrypted_envelope(s) => {
            let c = cipher.ok_or_else(|| {
                NamiError::StoreUnavailable(format!(
                    "Encrypted personal wealth document '{doc_id}' cannot be read without PORTFOLIO_ENCRYPTION_KEY."
                ))
            })?;
            let aad = pw_aad(collection, owner_id, household_id, doc_id);
            c.decrypt_json::<Value>(&aad, s)?
        }
        other => other.clone(),
    };
    migrate_personal_wealth_payload(collection, schema_version, plain)
}

/// Internal serialized representation persisted to disk by [`FileBackedPersistenceStore`].
#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiskPwEntry {
    doc_id: String,
    collection: PersonalWealthCollection,
    owner_id: String,
    household_id: String,
    revision: u64,
    schema_version: u32,
    /// Plaintext JSON object or `"enc:v1:..."` AES-256-GCM envelope.
    payload: Value,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DiskSnapshot {
    schema_version: u32,
    portfolios: Vec<SavedPortfolioRecord>,
    groups: Vec<PortfolioGroupRecord>,
    pw_docs: Vec<DiskPwEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sizing_previews: Vec<nami_core::analysis::SizingPreviewRecord>,
}

/// Disposable local file-backed persistence store delegating non-disk state to
/// [`InMemoryFirestoreStore`] and atomically persisting portfolios, groups, and all
/// Personal Wealth collections to a local JSON file (with optional AES-256-GCM encryption).
///
/// Intended strictly for local development & restart verification — never replaces
/// Firestore in production unless `PERSONAL_WEALTH_LOCAL_STORE_PATH` is explicitly set.
#[derive(Debug, Clone)]
pub struct FileBackedPersistenceStore {
    inner: InMemoryFirestoreStore,
    path: PathBuf,
    cipher: Option<FieldCipher>,
    io_lock: Arc<Mutex<()>>,
}

impl FileBackedPersistenceStore {
    pub fn open(path: impl AsRef<Path>, cipher: Option<FieldCipher>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let inner = InMemoryFirestoreStore::new().with_field_cipher(cipher.clone());
        let store = Self {
            inner,
            path: path.clone(),
            cipher,
            io_lock: Arc::new(Mutex::new(())),
        };
        if path.exists() {
            store.load_from_disk()?;
        }
        Ok(store)
    }

    fn load_from_disk(&self) -> Result<()> {
        let bytes = std::fs::read(&self.path).map_err(|e| {
            NamiError::StoreUnavailable(format!("Failed to read local wealth store: {e}"))
        })?;
        if bytes.is_empty() {
            return Ok(());
        }
        let snap: DiskSnapshot = serde_json::from_slice(&bytes)
            .map_err(|e| NamiError::Validation(format!("Corrupt local wealth store JSON: {e}")))?;
        if snap.schema_version > PERSONAL_WEALTH_SCHEMA_VERSION {
            return Err(NamiError::Validation(format!(
                "Unsupported local wealth store schema_version {} (max {}).",
                snap.schema_version, PERSONAL_WEALTH_SCHEMA_VERSION
            )));
        }
        // Validate every persisted personal wealth entry before hydrating memory so a
        // failed migration leaves the in-memory store untouched.
        let mut hydrated: Vec<PersonalWealthStoredDoc> = Vec::with_capacity(snap.pw_docs.len());
        for entry in snap.pw_docs {
            validate_pw_identifiers(&entry.doc_id, &entry.owner_id, &entry.household_id)?;
            let (ver, plain, _migrated) = decode_pw_payload(
                self.cipher.as_ref(),
                entry.collection,
                &entry.owner_id,
                &entry.household_id,
                &entry.doc_id,
                entry.schema_version,
                &entry.payload,
            )?;
            hydrated.push(PersonalWealthStoredDoc {
                doc_id: entry.doc_id,
                collection: entry.collection,
                owner_id: entry.owner_id,
                household_id: entry.household_id,
                revision: entry.revision,
                schema_version: ver,
                payload: plain,
                created_at: entry.created_at,
                updated_at: entry.updated_at,
            });
        }
        self.inner.hydrate_local_snapshot(
            snap.portfolios,
            snap.groups,
            hydrated,
            snap.sizing_previews,
        )?;
        Ok(())
    }

    fn flush_to_disk(&self) -> Result<()> {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (portfolios, groups, pw_docs, sizing_previews) = self.inner.extract_local_snapshot();
        let mut disk_entries = Vec::with_capacity(pw_docs.len());
        for doc in pw_docs {
            let encoded = encode_pw_payload(
                self.cipher.as_ref(),
                doc.collection,
                &doc.owner_id,
                &doc.household_id,
                &doc.doc_id,
                &doc.payload,
            )?;
            disk_entries.push(DiskPwEntry {
                doc_id: doc.doc_id,
                collection: doc.collection,
                owner_id: doc.owner_id,
                household_id: doc.household_id,
                revision: doc.revision,
                schema_version: doc.schema_version,
                payload: encoded,
                created_at: doc.created_at,
                updated_at: doc.updated_at,
            });
        }
        let snap = DiskSnapshot {
            schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
            portfolios,
            groups,
            pw_docs: disk_entries,
            sizing_previews,
        };
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to create store directory: {e}"))
            })?;
        }
        let tmp_path = self.path.with_extension("json.tmp");
        let serialized = serde_json::to_vec_pretty(&snap).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize local store snapshot: {e}"))
        })?;
        std::fs::write(&tmp_path, serialized).map_err(|e| {
            NamiError::StoreUnavailable(format!("Failed to write local store temp file: {e}"))
        })?;
        std::fs::rename(&tmp_path, &self.path).map_err(|e| {
            NamiError::StoreUnavailable(format!("Failed to atomically persist local store: {e}"))
        })?;
        Ok(())
    }
}

pub type ValidatedRestoreItem = (PersonalWealthCollection, String, u32, Value, bool);

/// Validate a restore bundle cleanly before writing any record so failed migrations or
/// malformed bundles fail atomically without partially mutating stored household data.
pub fn parse_and_validate_restore_bundle(
    owner_id: &str,
    household_id: &str,
    bundle: &Value,
) -> Result<Vec<ValidatedRestoreItem>> {
    let Some(root) = bundle.as_object() else {
        return Err(NamiError::Validation(
            "Restore bundle must be a JSON object.".to_string(),
        ));
    };
    let bundle_ver = root
        .get("schema_version")
        .and_then(Value::as_u64)
        .unwrap_or(u64::from(PERSONAL_WEALTH_SCHEMA_VERSION)) as u32;
    if bundle_ver > PERSONAL_WEALTH_SCHEMA_VERSION {
        return Err(NamiError::Validation(format!(
            "Restore bundle schema_version {bundle_ver} exceeds supported version {}.",
            PERSONAL_WEALTH_SCHEMA_VERSION
        )));
    }
    let Some(collections) = root.get("collections").and_then(Value::as_object) else {
        return Err(NamiError::Validation(
            "Restore bundle is missing 'collections' object.".to_string(),
        ));
    };

    let mut validated = Vec::new();
    for (col_name, arr_val) in collections {
        let Some(collection) = PersonalWealthCollection::from_collection_name(col_name) else {
            return Err(NamiError::Validation(format!(
                "Unknown personal wealth collection '{col_name}' in restore bundle."
            )));
        };
        let Some(items) = arr_val.as_array() else {
            return Err(NamiError::Validation(format!(
                "Collection '{col_name}' in restore bundle must be a JSON array."
            )));
        };
        for item in items {
            let Some(obj) = item.as_object() else {
                return Err(NamiError::Validation(format!(
                    "Every item in '{col_name}' must be a JSON object."
                )));
            };
            let doc_id = obj.get("doc_id").and_then(Value::as_str).ok_or_else(|| {
                NamiError::Validation(format!("Restore item in '{col_name}' missing 'doc_id'."))
            })?;
            validate_pw_identifiers(doc_id, owner_id, household_id)?;
            let item_ver = obj
                .get("schema_version")
                .and_then(Value::as_u64)
                .unwrap_or(u64::from(bundle_ver)) as u32;
            let raw_payload = obj.get("payload").cloned().ok_or_else(|| {
                NamiError::Validation(format!(
                    "Restore item '{doc_id}' in '{col_name}' missing 'payload'."
                ))
            })?;
            let (migrated_ver, migrated_payload, was_migrated) =
                migrate_personal_wealth_payload(collection, item_ver, raw_payload)?;
            validated.push((
                collection,
                doc_id.to_string(),
                migrated_ver,
                migrated_payload,
                was_migrated,
            ));
        }
    }
    Ok(validated)
}

/// Build a canonical export JSON bundle from per-collection docs.
pub fn build_export_bundle(
    owner_id: &str,
    household_id: &str,
    by_collection: IndexMap<PersonalWealthCollection, Vec<PersonalWealthStoredDoc>>,
) -> Value {
    let mut collections_map = Map::new();
    for col in PersonalWealthCollection::ALL {
        let docs = by_collection.get(&col).cloned().unwrap_or_default();
        let arr: Vec<Value> = docs
            .into_iter()
            .map(|d| {
                json!({
                    "doc_id": d.doc_id,
                    "revision": d.revision,
                    "schema_version": d.schema_version,
                    "created_at": d.created_at,
                    "updated_at": d.updated_at,
                    "payload": d.payload,
                })
            })
            .collect();
        collections_map.insert(col.as_collection_name().to_string(), Value::Array(arr));
    }
    json!({
        "format": "nami_personal_wealth_backup",
        "schema_version": PERSONAL_WEALTH_SCHEMA_VERSION,
        "owner_id": owner_id,
        "household_id": household_id,
        "exported_at": Utc::now(),
        "collections": collections_map,
    })
}

#[async_trait]
impl PersistenceStore for FileBackedPersistenceStore {
    async fn save_scenario(&self, record: &SavedScenarioRecord) -> Result<String> {
        self.inner.save_scenario(record).await
    }
    async fn get_scenario(&self, id: &str) -> Result<Option<SavedScenarioRecord>> {
        self.inner.get_scenario(id).await
    }
    async fn list_scenarios(
        &self,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SavedScenarioListItem>> {
        self.inner.list_scenarios(tag, limit).await
    }
    async fn delete_scenario(&self, id: &str) -> Result<()> {
        self.inner.delete_scenario(id).await
    }
    async fn save_shared_snapshot(&self, record: &SharedSnapshotRecord) -> Result<String> {
        self.inner.save_shared_snapshot(record).await
    }
    async fn get_shared_snapshot(&self, share_id: &str) -> Result<Option<SharedSnapshotRecord>> {
        self.inner.get_shared_snapshot(share_id).await
    }
    async fn create_portfolio(&self, record: &SavedPortfolioRecord) -> Result<String> {
        let id = self.inner.create_portfolio(record).await?;
        self.flush_to_disk()?;
        Ok(id)
    }
    async fn get_portfolio(&self, id: &str) -> Result<Option<SavedPortfolioRecord>> {
        self.inner.get_portfolio(id).await
    }
    async fn list_portfolios(&self) -> Result<Vec<SavedPortfolioRecord>> {
        self.inner.list_portfolios().await
    }
    async fn update_portfolio(&self, id: &str, record: &SavedPortfolioRecord) -> Result<()> {
        self.inner.update_portfolio(id, record).await?;
        self.flush_to_disk()?;
        Ok(())
    }
    async fn delete_portfolio(&self, id: &str) -> Result<usize> {
        let n = self.inner.delete_portfolio(id).await?;
        self.flush_to_disk()?;
        Ok(n)
    }
    async fn save_snapshot(
        &self,
        portfolio_id: &str,
        record: &PortfolioSnapshotRecord,
    ) -> Result<String> {
        self.inner.save_snapshot(portfolio_id, record).await
    }
    async fn get_snapshot(
        &self,
        portfolio_id: &str,
        snapshot_id: &str,
    ) -> Result<Option<PortfolioSnapshotRecord>> {
        self.inner.get_snapshot(portfolio_id, snapshot_id).await
    }
    async fn list_snapshots(&self, portfolio_id: &str) -> Result<Vec<PortfolioSnapshotRecord>> {
        self.inner.list_snapshots(portfolio_id).await
    }
    async fn delete_snapshot(&self, portfolio_id: &str, snapshot_id: &str) -> Result<()> {
        self.inner.delete_snapshot(portfolio_id, snapshot_id).await
    }
    async fn save_oauth_client(&self, record: &OAuthClientRecord) -> Result<()> {
        self.inner.save_oauth_client(record).await
    }
    async fn get_oauth_client(&self, client_id: &str) -> Result<Option<OAuthClientRecord>> {
        self.inner.get_oauth_client(client_id).await
    }
    async fn delete_oauth_client(&self, client_id: &str) -> Result<bool> {
        self.inner.delete_oauth_client(client_id).await
    }
    async fn count_oauth_clients(&self) -> Result<usize> {
        self.inner.count_oauth_clients().await
    }
    async fn list_oauth_clients(&self) -> Result<Vec<OAuthClientRecord>> {
        self.inner.list_oauth_clients().await
    }
    async fn save_oauth_code(&self, record: &OAuthAuthCodeRecord) -> Result<()> {
        self.inner.save_oauth_code(record).await
    }
    async fn consume_oauth_code(&self, code_hash: &str) -> Result<Option<OAuthAuthCodeRecord>> {
        self.inner.consume_oauth_code(code_hash).await
    }
    async fn reserve_budget(
        &self,
        day: &str,
        amount: f64,
        cap: f64,
        count_run: bool,
    ) -> Result<bool> {
        self.inner.reserve_budget(day, amount, cap, count_run).await
    }
    async fn settle_budget(
        &self,
        day: &str,
        reserved: f64,
        actual: f64,
        tokens_in: u64,
        tokens_out: u64,
    ) -> Result<()> {
        self.inner
            .settle_budget(day, reserved, actual, tokens_in, tokens_out)
            .await
    }
    async fn increment_daily_run(&self, day: &str) -> Result<u64> {
        self.inner.increment_daily_run(day).await
    }
    async fn usage_daily(&self, day: &str) -> Result<DailyUsageDoc> {
        self.inner.usage_daily(day).await
    }
    async fn usage_daily_batch(&self, days: &[String]) -> Result<HashMap<String, DailyUsageDoc>> {
        self.inner.usage_daily_batch(days).await
    }
    async fn unlock_failure_count(&self, key: &str, window_seconds: u64) -> Result<u32> {
        self.inner.unlock_failure_count(key, window_seconds).await
    }
    async fn record_failed_unlock(&self, key: &str, window_seconds: u64) -> Result<u32> {
        self.inner.record_failed_unlock(key, window_seconds).await
    }
    async fn clear_unlock_failures(&self, key: &str) -> Result<()> {
        self.inner.clear_unlock_failures(key).await
    }
    async fn write_audit(&self, entry: &AuditEntry) -> Result<()> {
        self.inner.write_audit(entry).await
    }
    async fn list_audit(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        self.inner.list_audit(limit).await
    }
    async fn export_all(&self) -> Result<Value> {
        self.inner.export_all().await
    }
    async fn purge_all(&self) -> Result<PurgeResponse> {
        let out = self.inner.purge_all().await?;
        self.flush_to_disk()?;
        Ok(out)
    }
    async fn ping(&self) -> Result<()> {
        self.inner.ping().await
    }
    async fn create_group(&self, record: &PortfolioGroupRecord) -> Result<String> {
        let id = self.inner.create_group(record).await?;
        self.flush_to_disk()?;
        Ok(id)
    }
    async fn get_group(&self, id: &str) -> Result<Option<PortfolioGroupRecord>> {
        self.inner.get_group(id).await
    }
    async fn list_groups(&self) -> Result<Vec<PortfolioGroupRecord>> {
        self.inner.list_groups().await
    }
    async fn update_group(&self, id: &str, record: &PortfolioGroupRecord) -> Result<()> {
        self.inner.update_group(id, record).await?;
        self.flush_to_disk()?;
        Ok(())
    }
    async fn delete_group(&self, id: &str) -> Result<usize> {
        let n = self.inner.delete_group(id).await?;
        self.flush_to_disk()?;
        Ok(n)
    }
    async fn save_group_snapshot(
        &self,
        group_id: &str,
        record: &GroupSnapshotRecord,
    ) -> Result<String> {
        self.inner.save_group_snapshot(group_id, record).await
    }
    async fn list_group_snapshots(&self, group_id: &str) -> Result<Vec<GroupSnapshotRecord>> {
        self.inner.list_group_snapshots(group_id).await
    }
    async fn save_tag(&self, record: &TagDefinition) -> Result<String> {
        self.inner.save_tag(record).await
    }
    async fn list_tags(&self) -> Result<Vec<TagDefinition>> {
        self.inner.list_tags().await
    }
    async fn delete_tag(&self, id: &str) -> Result<()> {
        self.inner.delete_tag(id).await
    }
    async fn save_tag_rule(&self, record: &TagRuleRecord) -> Result<String> {
        self.inner.save_tag_rule(record).await
    }
    async fn list_tag_rules(&self) -> Result<Vec<TagRuleRecord>> {
        self.inner.list_tag_rules().await
    }
    async fn delete_tag_rule(&self, id: &str) -> Result<()> {
        self.inner.delete_tag_rule(id).await
    }
    async fn save_instrument(&self, record: &InstrumentRecord) -> Result<String> {
        self.inner.save_instrument(record).await
    }
    async fn get_instrument(&self, instrument_id: &str) -> Result<Option<InstrumentRecord>> {
        self.inner.get_instrument(instrument_id).await
    }
    async fn list_instruments(&self) -> Result<Vec<InstrumentRecord>> {
        self.inner.list_instruments().await
    }
    async fn delete_instrument(&self, instrument_id: &str) -> Result<()> {
        self.inner.delete_instrument(instrument_id).await
    }
    async fn save_transaction(&self, record: &TransactionRecord) -> Result<String> {
        self.inner.save_transaction(record).await
    }
    async fn list_transactions(
        &self,
        portfolio_id: Option<&str>,
    ) -> Result<Vec<TransactionRecord>> {
        self.inner.list_transactions(portfolio_id).await
    }
    async fn delete_transaction(&self, id: &str) -> Result<()> {
        self.inner.delete_transaction(id).await
    }
    async fn save_optimization(&self, record: &SavedOptimizationRecord) -> Result<String> {
        self.inner.save_optimization(record).await
    }
    async fn get_optimization(&self, id: &str) -> Result<Option<SavedOptimizationRecord>> {
        self.inner.get_optimization(id).await
    }
    async fn list_optimizations(&self) -> Result<Vec<SavedOptimizationRecord>> {
        self.inner.list_optimizations().await
    }
    async fn delete_optimization(&self, id: &str) -> Result<()> {
        self.inner.delete_optimization(id).await
    }
    async fn save_what_if(&self, record: &WhatIfScenarioRecord) -> Result<String> {
        self.inner.save_what_if(record).await
    }
    async fn get_what_if(&self, id: &str) -> Result<Option<WhatIfScenarioRecord>> {
        self.inner.get_what_if(id).await
    }
    async fn list_what_ifs(&self) -> Result<Vec<WhatIfScenarioRecord>> {
        self.inner.list_what_ifs().await
    }
    async fn delete_what_if(&self, id: &str) -> Result<()> {
        self.inner.delete_what_if(id).await
    }
    async fn save_predictive_scenario_set(
        &self,
        record: &PredictiveScenarioSetRecord,
    ) -> Result<String> {
        self.inner.save_predictive_scenario_set(record).await
    }
    async fn get_predictive_scenario_set(
        &self,
        id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveScenarioSetRecord>> {
        self.inner.get_predictive_scenario_set(id, owner_id).await
    }
    async fn list_predictive_scenario_sets(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveScenarioSetRecord>> {
        self.inner
            .list_predictive_scenario_sets(owner_id, limit)
            .await
    }
    async fn delete_predictive_scenario_set(&self, id: &str, owner_id: &str) -> Result<bool> {
        self.inner
            .delete_predictive_scenario_set(id, owner_id)
            .await
    }
    async fn save_predictive_stress_run(
        &self,
        record: &PredictiveStressRunRecord,
    ) -> Result<String> {
        self.inner.save_predictive_stress_run(record).await
    }
    async fn get_predictive_stress_run(
        &self,
        id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveStressRunRecord>> {
        self.inner.get_predictive_stress_run(id, owner_id).await
    }
    async fn list_predictive_stress_runs(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveStressRunRecord>> {
        self.inner
            .list_predictive_stress_runs(owner_id, limit)
            .await
    }
    async fn save_predictive_forecast(&self, record: &PredictiveForecastRecord) -> Result<String> {
        self.inner.save_predictive_forecast(record).await
    }
    async fn list_predictive_forecasts(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveForecastRecord>> {
        self.inner.list_predictive_forecasts(owner_id, limit).await
    }
    async fn update_predictive_forecast_outcome(
        &self,
        id: &str,
        owner_id: &str,
        realized_loss_pct: f64,
    ) -> Result<Option<PredictiveForecastRecord>> {
        self.inner
            .update_predictive_forecast_outcome(id, owner_id, realized_loss_pct)
            .await
    }
    async fn reserve_predictive_stress_budget(
        &self,
        month_key: &str,
        owner_id: &str,
        amount_usd: f64,
        monthly_cap_usd: f64,
    ) -> Result<bool> {
        self.inner
            .reserve_predictive_stress_budget(month_key, owner_id, amount_usd, monthly_cap_usd)
            .await
    }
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
        self.inner
            .settle_predictive_stress_budget(
                month_key,
                owner_id,
                reserved_usd,
                actual_usd,
                tokens_in,
                tokens_out,
                calls,
            )
            .await
    }
    async fn get_predictive_stress_usage(
        &self,
        month_key: &str,
        owner_id: &str,
    ) -> Result<PredictiveMonthlyUsageDoc> {
        self.inner
            .get_predictive_stress_usage(month_key, owner_id)
            .await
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
        let rev = self
            .inner
            .pw_upsert_doc(
                collection,
                doc_id,
                owner_id,
                household_id,
                expected_revision,
                payload,
            )
            .await?;
        self.flush_to_disk()?;
        Ok(rev)
    }

    async fn pw_get_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
    ) -> Result<Option<PersonalWealthStoredDoc>> {
        self.inner
            .pw_get_doc(collection, doc_id, owner_id, household_id)
            .await
    }

    async fn pw_list_docs(
        &self,
        collection: PersonalWealthCollection,
        owner_id: &str,
        household_id: &str,
        limit: usize,
    ) -> Result<Vec<PersonalWealthStoredDoc>> {
        self.inner
            .pw_list_docs(collection, owner_id, household_id, limit)
            .await
    }

    async fn pw_delete_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
        expected_revision: Option<u64>,
    ) -> Result<bool> {
        let deleted = self
            .inner
            .pw_delete_doc(
                collection,
                doc_id,
                owner_id,
                household_id,
                expected_revision,
            )
            .await?;
        if deleted {
            self.flush_to_disk()?;
        }
        Ok(deleted)
    }

    async fn pw_export_household(&self, owner_id: &str, household_id: &str) -> Result<Value> {
        self.inner.pw_export_household(owner_id, household_id).await
    }

    async fn pw_restore_household(
        &self,
        owner_id: &str,
        household_id: &str,
        bundle: &Value,
    ) -> Result<PersonalWealthRestoreSummary> {
        let summary = self
            .inner
            .pw_restore_household(owner_id, household_id, bundle)
            .await?;
        self.flush_to_disk()?;
        Ok(summary)
    }

    async fn save_analysis_run(&self, record: &AnalysisRunRecord) -> Result<String> {
        self.inner.save_analysis_run(record).await
    }

    async fn get_analysis_run(
        &self,
        owner_id: &str,
        run_id: &str,
    ) -> Result<Option<AnalysisRunRecord>> {
        self.inner.get_analysis_run(owner_id, run_id).await
    }

    async fn list_analysis_runs(
        &self,
        owner_id: &str,
        analysis_id: Option<&str>,
    ) -> Result<Vec<AnalysisRunRecord>> {
        self.inner.list_analysis_runs(owner_id, analysis_id).await
    }

    async fn delete_analysis_run(&self, owner_id: &str, run_id: &str) -> Result<()> {
        self.inner.delete_analysis_run(owner_id, run_id).await
    }

    async fn save_analysis_thread(
        &self,
        record: &AnalysisThreadRecord,
        expected_version: Option<u64>,
    ) -> Result<AnalysisThreadRecord> {
        self.inner
            .save_analysis_thread(record, expected_version)
            .await
    }

    async fn get_analysis_thread(
        &self,
        owner_id: &str,
        analysis_id: &str,
    ) -> Result<Option<AnalysisThreadRecord>> {
        self.inner.get_analysis_thread(owner_id, analysis_id).await
    }

    async fn list_analysis_threads(&self, owner_id: &str) -> Result<Vec<AnalysisThreadRecord>> {
        self.inner.list_analysis_threads(owner_id).await
    }

    async fn delete_analysis_thread(&self, owner_id: &str, analysis_id: &str) -> Result<()> {
        self.inner
            .delete_analysis_thread(owner_id, analysis_id)
            .await
    }

    async fn list_predictive_stress_runs_with_diagnostics(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<nami_core::predictive_stress::PredictiveRunHistoryReport> {
        self.inner
            .list_predictive_stress_runs_with_diagnostics(owner_id, limit)
            .await
    }

    async fn list_raw_predictive_stress_run_docs(
        &self,
        owner_id: &str,
    ) -> Result<Vec<(String, Value)>> {
        self.inner
            .list_raw_predictive_stress_run_docs(owner_id)
            .await
    }

    async fn put_raw_predictive_stress_run_doc(&self, id: &str, doc: &Value) -> Result<()> {
        self.inner.put_raw_predictive_stress_run_doc(id, doc).await
    }

    async fn save_predictive_run_repair_backup(
        &self,
        backup: &nami_core::predictive_stress::PredictiveRunRepairBackup,
    ) -> Result<String> {
        self.inner.save_predictive_run_repair_backup(backup).await
    }

    async fn get_predictive_run_repair_backup(
        &self,
        backup_id: &str,
        owner_id: &str,
    ) -> Result<Option<nami_core::predictive_stress::PredictiveRunRepairBackup>> {
        self.inner
            .get_predictive_run_repair_backup(backup_id, owner_id)
            .await
    }

    async fn save_household_migration_backup(
        &self,
        backup: &nami_core::wealth::HouseholdMigrationBackup,
    ) -> Result<String> {
        self.inner.save_household_migration_backup(backup).await
    }

    async fn get_household_migration_backup(
        &self,
        backup_id: &str,
    ) -> Result<Option<nami_core::wealth::HouseholdMigrationBackup>> {
        self.inner.get_household_migration_backup(backup_id).await
    }

    async fn save_sizing_preview(
        &self,
        record: &nami_core::analysis::SizingPreviewRecord,
    ) -> Result<()> {
        self.inner.save_sizing_preview(record).await?;
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.flush_to_disk())
            .await
            .map_err(|e| NamiError::Internal(format!("Local store flush join error: {e}")))??;
        Ok(())
    }

    async fn get_sizing_preview(
        &self,
        owner_id: &str,
        preview_id: &str,
    ) -> Result<Option<nami_core::analysis::SizingPreviewRecord>> {
        self.inner.get_sizing_preview(owner_id, preview_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn encrypted_file_store_survives_restart_enforces_revisions_and_rejects_bad_migration() {
        let dir = std::env::temp_dir().join(format!(
            "nami_pw_store_test_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let file = dir.join("wealth_store.json");
        let hex_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let cipher = FieldCipher::from_encoded_key(hex_key).unwrap();

        {
            let store = FileBackedPersistenceStore::open(&file, Some(cipher.clone())).unwrap();
            let r1 = store
                .pw_upsert_doc(
                    PersonalWealthCollection::Accounts,
                    "acct_cash_1",
                    "admin",
                    "hh_primary",
                    None,
                    &json!({"name": "JPY Checking", "reported_value": 1_200_000.0}),
                )
                .await
                .unwrap();
            assert_eq!(r1, 1);

            // Stale expected_revision must fail with Conflict
            let stale = store
                .pw_upsert_doc(
                    PersonalWealthCollection::Accounts,
                    "acct_cash_1",
                    "admin",
                    "hh_primary",
                    Some(99),
                    &json!({"name": "Stale"}),
                )
                .await;
            assert!(matches!(stale, Err(NamiError::Conflict(_))));

            // Wrong household cannot see or overwrite
            assert!(store
                .pw_get_doc(
                    PersonalWealthCollection::Accounts,
                    "acct_cash_1",
                    "admin",
                    "hh_other"
                )
                .await
                .unwrap()
                .is_none());

            // Disk contents must be encrypted (plaintext label absent on disk)
            let disk_text = std::fs::read_to_string(&file).unwrap();
            assert!(!disk_text.contains("JPY Checking"));
            assert!(disk_text.contains("enc:v1:"));
        }

        // Re-open with NO key -> fail closed
        assert!(FileBackedPersistenceStore::open(&file, None).is_err());

        // Re-open with correct key -> data survives restart
        let reopened = FileBackedPersistenceStore::open(&file, Some(cipher)).unwrap();
        let doc = reopened
            .pw_get_doc(
                PersonalWealthCollection::Accounts,
                "acct_cash_1",
                "admin",
                "hh_primary",
            )
            .await
            .unwrap()
            .expect("persisted doc");
        assert_eq!(doc.payload["name"], "JPY Checking");
        assert_eq!(doc.revision, 1);

        // Export & test failed-migration rejection leaves live store intact
        let backup = reopened
            .pw_export_household("admin", "hh_primary")
            .await
            .unwrap();
        let mut corrupt_future = backup.clone();
        corrupt_future["schema_version"] = json!(99);
        assert!(reopened
            .pw_restore_household("admin", "hh_primary", &corrupt_future)
            .await
            .is_err());

        // Restore original backup into clean household succeeds cleanly
        let restored = reopened
            .pw_restore_household("admin", "hh_restored", &backup)
            .await
            .unwrap();
        assert_eq!(restored.total_restored, 1);

        // Sizing previews must also survive local store restarts.
        let preview = nami_core::analysis::SizingPreviewRecord {
            preview_id: "prev_restart_1".to_string(),
            preview_digest: "digest_restart_1".to_string(),
            owner_id: "admin".to_string(),
            analysis_id: "an_restart_1".to_string(),
            comparison_id: "cmp_restart_1".to_string(),
            settings_version: 1,
            client_tab_id: None,
            run_ids: vec!["run_1".to_string()],
            parent_run_ids: vec!["run_1".to_string()],
            input_pin_hashes: Default::default(),
            locked_factors_by_parent: Default::default(),
            effective_dates_by_parent: Default::default(),
            ticker: "PLTR".to_string(),
            proceeds_ticker: "CASH".to_string(),
            direction: "trim".to_string(),
            size_value: 29.0,
            size_unit: "shares".to_string(),
            size_display: "29 shares".to_string(),
            exact_holding_fraction: None,
            proposed_weights: Default::default(),
            account_legs: Vec::new(),
            fee_summary: None,
            predicted_effects_by_parent: Default::default(),
            confirmable: true,
            blocked_reason: None,
            sizing_request: Default::default(),
            multi_market_offer: None,
            created_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::minutes(30),
            currency: Some("SGD".to_string()),
            account_plan_digest: Some("plan_1".to_string()),
            fx_rates_to_preview_ccy: Default::default(),
        };
        reopened.save_sizing_preview(&preview).await.unwrap();
        let reopened_again = FileBackedPersistenceStore::open(
            &file,
            Some(FieldCipher::from_encoded_key(hex_key).unwrap()),
        )
        .unwrap();
        let loaded_preview = reopened_again
            .get_sizing_preview("admin", "prev_restart_1")
            .await
            .unwrap()
            .expect("sizing preview survives restart");
        assert_eq!(loaded_preview.owner_id, "admin");
        assert_eq!(loaded_preview.ticker, "PLTR");
        assert_eq!(loaded_preview.size_value, 29.0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
