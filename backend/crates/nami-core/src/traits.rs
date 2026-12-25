use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::analysis::{AnalysisRunRecord, AnalysisThreadRecord, SizingPreviewRecord};
use crate::curated::{CuratedManifest, CuratedSnapshotBundle};
use crate::errors::{NamiError, Result};
use crate::matrix::{CovarianceMatrix, EventReturnsMatrix, TimeSeriesMatrix};
use crate::personal_wealth::{
    PersonalWealthCollection, PersonalWealthRestoreSummary, PersonalWealthStoredDoc,
};
use crate::predictive_stress::{
    PredictiveForecastRecord, PredictiveMonthlyUsageDoc, PredictiveRunHistoryReport,
    PredictiveRunRepairBackup, PredictiveScenarioSetRecord, PredictiveStressRunRecord,
};
use crate::schemas::{
    AuditEntry, DailyUsageDoc, DisplayFxRatesResponse, OAuthAuthCodeRecord, OAuthClientRecord,
    PortfolioSnapshotRecord, PurgeResponse, SavedPortfolioRecord, SavedScenarioListItem,
    SavedScenarioRecord, SharedSnapshotRecord,
};
use crate::wealth::{
    GroupSnapshotRecord, HouseholdMigrationBackup, InstrumentRecord, PortfolioGroupRecord,
    SavedOptimizationRecord, TagDefinition, TagRuleRecord, TransactionRecord, WhatIfScenarioRecord,
};

/// OAuth2 Bearer access token provider for GCP REST APIs (GCS, Firestore, Vertex AI, Cloud Logging).
#[async_trait]
pub trait AccessTokenProvider: Send + Sync {
    async fn access_token(&self) -> Result<String>;
    async fn verify_ready(&self) -> Result<()>;
}

/// JSON cache abstraction (GCS `scenario_cache` / `decomposition_cache` / `market_data` / `event_returns`, or in-memory test double).
#[async_trait]
pub trait JsonCache: Send + Sync {
    async fn get_json(&self, key: &str, ttl_hours: u64) -> Result<Option<Value>>;
    async fn put_json(&self, key: &str, data: &Value) -> Result<()>;
    async fn delete(&self, key: &str) -> Result<()>;
    /// True for production GCS-backed caches that should pair with the process hot LRU.
    fn uses_hot_lru(&self) -> bool {
        false
    }
}

/// Raw low-level Gemini content generation request/response for the metering chokepoint.
#[derive(Debug, Clone)]
pub struct GenerateContentRequest {
    pub system_instruction: String,
    pub user_message: String,
    pub use_google_search: bool,
    pub response_schema: Option<Value>,
    pub thinking_level: Option<String>,
    pub max_output_tokens: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct GroundingWebChunk {
    pub uri: String,
    pub title: Option<String>,
    pub raw: Value,
}

#[derive(Debug, Clone, Default)]
pub struct UsageTokens {
    pub tokens_in: u64,
    /// Includes `thinking` tokens (billed at the output rate).
    pub tokens_out: u64,
    pub thinking: u64,
}

#[derive(Debug, Clone, Default)]
pub struct GenerateContentResponse {
    pub text: Option<String>,
    pub usage: UsageTokens,
    pub grounding_chunks: Vec<GroundingWebChunk>,
    /// Terminal Vertex candidate `finishReason` (e.g. `"STOP"`, `"MAX_TOKENS"`), when reported.
    pub finish_reason: Option<String>,
    /// Deduplicated `groundingMetadata.webSearchQueries` executed by Google Search grounding.
    pub web_search_queries: Vec<String>,
}

/// Single low-level chokepoint trait implemented by `VertexGeminiClient` and wrapped by `MeteredGeminiClient` + mocks.
#[async_trait]
pub trait GeminiTransport: Send + Sync {
    async fn generate_content(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse>;

    /// Execute a single upstream inference attempt without internal transport retries.
    /// Used by callers that enforce their own strict outer attempt & budget reservation loop
    /// (such as experimental predictive stress refresh) so total upstream calls never multiply.
    async fn generate_content_single_attempt(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        self.generate_content(req).await
    }

    async fn verify_ready(&self) -> Result<()>;
}

/// Fail-closed transport guard for server-guaranteed zero-AI code paths.
/// Returns an explicit error if any code path accidentally attempts an upstream LLM call.
pub struct ZeroCallGuardTransport;

#[async_trait]
impl GeminiTransport for ZeroCallGuardTransport {
    async fn generate_content(
        &self,
        _req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        Err(NamiError::Config(
            "Internal guard: zero-AI path attempted an upstream LLM call.".to_string(),
        ))
    }

    async fn verify_ready(&self) -> Result<()> {
        Ok(())
    }
}

/// One share split: from `date` on, `numerator` new units stand for `denominator` old ones.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitEvent {
    pub date: NaiveDate,
    pub numerator: f64,
    pub denominator: f64,
}

impl SplitEvent {
    /// New units per old unit (`10.0` for a 10-for-1 split, `0.1` for a 1-for-10 consolidation).
    pub fn ratio(&self) -> f64 {
        self.numerator / self.denominator
    }
}

/// Market data provider abstraction (Yahoo Finance v8 + cache in prod, deterministic stub in tests).
#[async_trait]
pub trait MarketDataProvider: Send + Sync {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> Result<TimeSeriesMatrix>;

    async fn fetch_daily_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_days: Option<usize>,
        auto_adjust: bool,
    ) -> Result<TimeSeriesMatrix>;

    /// Unit each ticker is quoted in, as the provider reports it (`"USD"`, `"GBP"`, `"GBp"` for
    /// pence). `None` means the provider names no currency, so the exchange suffix decides; a
    /// ticker absent from the map could not be looked up and must not be guessed.
    async fn fetch_quote_currencies(&self, tickers: &[String]) -> HashMap<String, Option<String>> {
        tickers.iter().map(|t| (t.clone(), None)).collect()
    }

    /// Splits effective after `since`, oldest first. Closes are already restated for them, so a
    /// share count written down on `since` is not. A ticker absent from the map could not be
    /// checked.
    async fn fetch_splits(
        &self,
        tickers: &[String],
        _since: NaiveDate,
    ) -> HashMap<String, Vec<SplitEvent>> {
        tickers.iter().map(|t| (t.clone(), Vec::new())).collect()
    }
}

/// Firestore / persistence store abstraction (Firestore REST v1 in prod, `InMemoryFirestoreStore` in tests).
#[async_trait]
pub trait PersistenceStore: Send + Sync {
    // Saved scenarios
    async fn save_scenario(&self, record: &SavedScenarioRecord) -> Result<String>;
    async fn get_scenario(&self, id: &str) -> Result<Option<SavedScenarioRecord>>;
    async fn list_scenarios(
        &self,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SavedScenarioListItem>>;
    async fn delete_scenario(&self, id: &str) -> Result<()>;

    // Public read-only shared snapshots
    async fn save_shared_snapshot(&self, record: &SharedSnapshotRecord) -> Result<String>;
    async fn get_shared_snapshot(&self, share_id: &str) -> Result<Option<SharedSnapshotRecord>>;

    // Named portfolios & dated snapshots
    async fn create_portfolio(&self, record: &SavedPortfolioRecord) -> Result<String>;
    async fn get_portfolio(&self, id: &str) -> Result<Option<SavedPortfolioRecord>>;
    async fn list_portfolios(&self) -> Result<Vec<SavedPortfolioRecord>>;
    async fn update_portfolio(&self, id: &str, record: &SavedPortfolioRecord) -> Result<()>;
    async fn delete_portfolio(&self, id: &str) -> Result<usize>;
    async fn save_snapshot(
        &self,
        portfolio_id: &str,
        record: &PortfolioSnapshotRecord,
    ) -> Result<String>;
    async fn get_snapshot(
        &self,
        portfolio_id: &str,
        snapshot_id: &str,
    ) -> Result<Option<PortfolioSnapshotRecord>>;
    /// Ordered by `(as_of_date, created_at)` descending, so the first entry for a date supersedes
    /// any others saved for it.
    async fn list_snapshots(&self, portfolio_id: &str) -> Result<Vec<PortfolioSnapshotRecord>>;
    async fn delete_snapshot(&self, portfolio_id: &str, snapshot_id: &str) -> Result<()>;

    // OAuth 2.1 Dynamic Client Registration & single-use authorization codes
    async fn save_oauth_client(&self, record: &OAuthClientRecord) -> Result<()>;
    async fn get_oauth_client(&self, client_id: &str) -> Result<Option<OAuthClientRecord>>;
    async fn delete_oauth_client(&self, client_id: &str) -> Result<bool>;
    async fn count_oauth_clients(&self) -> Result<usize> {
        Ok(0)
    }
    async fn list_oauth_clients(&self) -> Result<Vec<OAuthClientRecord>> {
        Ok(Vec::new())
    }
    async fn save_oauth_code(&self, record: &OAuthAuthCodeRecord) -> Result<()>;
    async fn consume_oauth_code(&self, code_hash: &str) -> Result<Option<OAuthAuthCodeRecord>>;

    // Transactional daily LLM budget & run cap
    async fn reserve_budget(
        &self,
        day: &str,
        amount: f64,
        cap: f64,
        count_run: bool,
    ) -> Result<bool>;
    async fn settle_budget(
        &self,
        day: &str,
        reserved: f64,
        actual: f64,
        tokens_in: u64,
        tokens_out: u64,
    ) -> Result<()>;
    async fn increment_daily_run(&self, day: &str) -> Result<u64>;
    async fn usage_daily(&self, day: &str) -> Result<DailyUsageDoc>;
    async fn usage_daily_batch(&self, days: &[String]) -> Result<HashMap<String, DailyUsageDoc>>;

    // Durable brute-force passcode throttle
    async fn unlock_failure_count(&self, key: &str, window_seconds: u64) -> Result<u32>;
    async fn record_failed_unlock(&self, key: &str, window_seconds: u64) -> Result<u32>;
    async fn clear_unlock_failures(&self, key: &str) -> Result<()>;

    // Governance
    async fn write_audit(&self, entry: &AuditEntry) -> Result<()>;
    async fn list_audit(&self, limit: usize) -> Result<Vec<AuditEntry>>;
    async fn export_all(&self) -> Result<Value>;
    async fn purge_all(&self) -> Result<PurgeResponse>;
    async fn ping(&self) -> Result<()>;

    // Portfolio groups & group snapshots (Phase 3)
    async fn create_group(&self, _record: &PortfolioGroupRecord) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Portfolio groups not supported by this store".to_string(),
        ))
    }
    async fn get_group(&self, _id: &str) -> Result<Option<PortfolioGroupRecord>> {
        Ok(None)
    }
    async fn list_groups(&self) -> Result<Vec<PortfolioGroupRecord>> {
        Ok(Vec::new())
    }
    async fn update_group(&self, _id: &str, _record: &PortfolioGroupRecord) -> Result<()> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Portfolio groups not supported by this store".to_string(),
        ))
    }
    async fn delete_group(&self, _id: &str) -> Result<usize> {
        Ok(0)
    }
    async fn save_group_snapshot(
        &self,
        _group_id: &str,
        _record: &GroupSnapshotRecord,
    ) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Group snapshots not supported by this store".to_string(),
        ))
    }
    /// Same ordering contract as [`PersistenceStore::list_snapshots`].
    async fn list_group_snapshots(&self, _group_id: &str) -> Result<Vec<GroupSnapshotRecord>> {
        Ok(Vec::new())
    }

    // Tags & auto-classification rules (Phase 4)
    async fn save_tag(&self, _record: &TagDefinition) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Tags not supported by this store".to_string(),
        ))
    }
    async fn list_tags(&self) -> Result<Vec<TagDefinition>> {
        Ok(Vec::new())
    }
    async fn delete_tag(&self, _id: &str) -> Result<()> {
        Ok(())
    }
    async fn save_tag_rule(&self, _record: &TagRuleRecord) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Tag rules not supported by this store".to_string(),
        ))
    }
    async fn list_tag_rules(&self) -> Result<Vec<TagRuleRecord>> {
        Ok(Vec::new())
    }
    async fn delete_tag_rule(&self, _id: &str) -> Result<()> {
        Ok(())
    }

    // Custom instrument registry & risk proxies (Phase 6)
    async fn save_instrument(&self, _record: &InstrumentRecord) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Instruments not supported by this store".to_string(),
        ))
    }
    async fn get_instrument(&self, _instrument_id: &str) -> Result<Option<InstrumentRecord>> {
        Ok(None)
    }
    async fn list_instruments(&self) -> Result<Vec<InstrumentRecord>> {
        Ok(Vec::new())
    }
    async fn delete_instrument(&self, _instrument_id: &str) -> Result<()> {
        Ok(())
    }

    // Transactions ledger (Phase 8)
    async fn save_transaction(&self, _record: &TransactionRecord) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Transactions not supported by this store".to_string(),
        ))
    }
    async fn list_transactions(
        &self,
        _portfolio_id: Option<&str>,
    ) -> Result<Vec<TransactionRecord>> {
        Ok(Vec::new())
    }
    async fn delete_transaction(&self, _id: &str) -> Result<()> {
        Ok(())
    }

    // Saved optimizations & What-If scenarios (Phases 11 & 12)
    async fn save_optimization(&self, _record: &SavedOptimizationRecord) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Saved optimizations not supported by this store".to_string(),
        ))
    }
    async fn get_optimization(&self, _id: &str) -> Result<Option<SavedOptimizationRecord>> {
        Ok(None)
    }
    async fn list_optimizations(&self) -> Result<Vec<SavedOptimizationRecord>> {
        Ok(Vec::new())
    }
    async fn delete_optimization(&self, _id: &str) -> Result<()> {
        Ok(())
    }
    async fn save_what_if(&self, _record: &WhatIfScenarioRecord) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "What-if scenarios not supported by this store".to_string(),
        ))
    }
    async fn get_what_if(&self, _id: &str) -> Result<Option<WhatIfScenarioRecord>> {
        Ok(None)
    }
    async fn list_what_ifs(&self) -> Result<Vec<WhatIfScenarioRecord>> {
        Ok(Vec::new())
    }
    async fn delete_what_if(&self, _id: &str) -> Result<()> {
        Ok(())
    }

    // Experimental admin-only Predictive Stress Testing (Phase 71)
    async fn save_predictive_scenario_set(
        &self,
        _record: &PredictiveScenarioSetRecord,
    ) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Predictive stress scenario sets not supported by this store".to_string(),
        ))
    }
    async fn get_predictive_scenario_set(
        &self,
        _id: &str,
        _owner_id: &str,
    ) -> Result<Option<PredictiveScenarioSetRecord>> {
        Ok(None)
    }
    async fn list_predictive_scenario_sets(
        &self,
        _owner_id: &str,
        _limit: usize,
    ) -> Result<Vec<PredictiveScenarioSetRecord>> {
        Ok(Vec::new())
    }
    async fn delete_predictive_scenario_set(&self, _id: &str, _owner_id: &str) -> Result<bool> {
        Ok(false)
    }
    async fn save_predictive_stress_run(
        &self,
        _record: &PredictiveStressRunRecord,
    ) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Predictive stress runs not supported by this store".to_string(),
        ))
    }
    async fn get_predictive_stress_run(
        &self,
        _id: &str,
        _owner_id: &str,
    ) -> Result<Option<PredictiveStressRunRecord>> {
        Ok(None)
    }
    async fn list_predictive_stress_runs(
        &self,
        _owner_id: &str,
        _limit: usize,
    ) -> Result<Vec<PredictiveStressRunRecord>> {
        Ok(Vec::new())
    }
    async fn list_predictive_stress_runs_with_diagnostics(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<PredictiveRunHistoryReport> {
        let runs = self.list_predictive_stress_runs(owner_id, limit).await?;
        let valid_count = runs.len();
        let degraded_seed_count = runs
            .iter()
            .filter(|r| r.exact_replay_available == Some(false))
            .count();
        Ok(PredictiveRunHistoryReport {
            runs,
            damaged_runs: Vec::new(),
            total_scanned: valid_count,
            valid_count,
            degraded_seed_count,
            damaged_count: 0,
        })
    }
    async fn list_raw_predictive_stress_run_docs(
        &self,
        _owner_id: &str,
    ) -> Result<Vec<(String, Value)>> {
        Ok(Vec::new())
    }
    async fn put_raw_predictive_stress_run_doc(&self, _id: &str, _doc: &Value) -> Result<()> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Raw predictive stress run update not supported by this store".to_string(),
        ))
    }
    async fn save_predictive_run_repair_backup(
        &self,
        _backup: &PredictiveRunRepairBackup,
    ) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Predictive stress repair backups not supported by this store".to_string(),
        ))
    }
    async fn get_predictive_run_repair_backup(
        &self,
        _backup_id: &str,
        _owner_id: &str,
    ) -> Result<Option<PredictiveRunRepairBackup>> {
        Ok(None)
    }

    async fn save_household_migration_backup(
        &self,
        _backup: &HouseholdMigrationBackup,
    ) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Household migration backup not supported by this store".to_string(),
        ))
    }

    async fn get_household_migration_backup(
        &self,
        _backup_id: &str,
    ) -> Result<Option<HouseholdMigrationBackup>> {
        Ok(None)
    }
    async fn save_predictive_forecast(&self, _record: &PredictiveForecastRecord) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Predictive stress forecasts not supported by this store".to_string(),
        ))
    }
    async fn list_predictive_forecasts(
        &self,
        _owner_id: &str,
        _limit: usize,
    ) -> Result<Vec<PredictiveForecastRecord>> {
        Ok(Vec::new())
    }
    async fn update_predictive_forecast_outcome(
        &self,
        _id: &str,
        _owner_id: &str,
        _realized_loss_pct: f64,
    ) -> Result<Option<PredictiveForecastRecord>> {
        Ok(None)
    }
    async fn reserve_predictive_stress_budget(
        &self,
        _month_key: &str,
        _owner_id: &str,
        _amount_usd: f64,
        _monthly_cap_usd: f64,
    ) -> Result<bool> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Predictive stress budget accounting unavailable — refusing paid call (fail closed)."
                .to_string(),
        ))
    }
    #[allow(clippy::too_many_arguments)]
    async fn settle_predictive_stress_budget(
        &self,
        _month_key: &str,
        _owner_id: &str,
        _reserved_usd: f64,
        _actual_usd: f64,
        _tokens_in: u64,
        _tokens_out: u64,
        _calls: u64,
    ) -> Result<()> {
        Ok(())
    }
    async fn get_predictive_stress_usage(
        &self,
        _month_key: &str,
        _owner_id: &str,
    ) -> Result<PredictiveMonthlyUsageDoc> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Predictive stress budget status unavailable (fail closed).".to_string(),
        ))
    }

    // Admin-only Personal Wealth Planning versioned & owner/household-scoped persistence
    async fn pw_upsert_doc(
        &self,
        _collection: PersonalWealthCollection,
        _doc_id: &str,
        _owner_id: &str,
        _household_id: &str,
        _expected_revision: Option<u64>,
        _payload: &Value,
    ) -> Result<u64> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Personal wealth storage not supported by this store".to_string(),
        ))
    }

    async fn pw_get_doc(
        &self,
        _collection: PersonalWealthCollection,
        _doc_id: &str,
        _owner_id: &str,
        _household_id: &str,
    ) -> Result<Option<PersonalWealthStoredDoc>> {
        Ok(None)
    }

    async fn pw_list_docs(
        &self,
        _collection: PersonalWealthCollection,
        _owner_id: &str,
        _household_id: &str,
        _limit: usize,
    ) -> Result<Vec<PersonalWealthStoredDoc>> {
        Ok(Vec::new())
    }

    async fn pw_delete_doc(
        &self,
        _collection: PersonalWealthCollection,
        _doc_id: &str,
        _owner_id: &str,
        _household_id: &str,
        _expected_revision: Option<u64>,
    ) -> Result<bool> {
        Ok(false)
    }

    async fn pw_export_household(&self, _owner_id: &str, _household_id: &str) -> Result<Value> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Personal wealth export not supported by this store".to_string(),
        ))
    }

    async fn pw_restore_household(
        &self,
        _owner_id: &str,
        _household_id: &str,
        _bundle: &Value,
    ) -> Result<PersonalWealthRestoreSummary> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Personal wealth restore not supported by this store".to_string(),
        ))
    }

    // Durable immutable interactive analysis runs & cross-client threads (Phase 73)
    async fn save_analysis_run(&self, _record: &AnalysisRunRecord) -> Result<String> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Interactive analysis runs not supported by this store".to_string(),
        ))
    }

    async fn get_analysis_run(
        &self,
        _owner_id: &str,
        _run_id: &str,
    ) -> Result<Option<AnalysisRunRecord>> {
        Ok(None)
    }

    async fn list_analysis_runs(
        &self,
        _owner_id: &str,
        _analysis_id: Option<&str>,
    ) -> Result<Vec<AnalysisRunRecord>> {
        Ok(Vec::new())
    }

    async fn delete_analysis_run(&self, _owner_id: &str, _run_id: &str) -> Result<()> {
        Ok(())
    }

    async fn save_analysis_thread(
        &self,
        _record: &AnalysisThreadRecord,
        _expected_version: Option<u64>,
    ) -> Result<AnalysisThreadRecord> {
        Err(crate::errors::NamiError::StoreUnavailable(
            "Interactive analysis threads not supported by this store".to_string(),
        ))
    }

    async fn get_analysis_thread(
        &self,
        _owner_id: &str,
        _analysis_id: &str,
    ) -> Result<Option<AnalysisThreadRecord>> {
        Ok(None)
    }

    async fn list_analysis_threads(&self, _owner_id: &str) -> Result<Vec<AnalysisThreadRecord>> {
        Ok(Vec::new())
    }

    async fn delete_analysis_thread(&self, _owner_id: &str, _analysis_id: &str) -> Result<()> {
        Ok(())
    }

    async fn save_sizing_preview(&self, _record: &SizingPreviewRecord) -> Result<()> {
        Ok(())
    }

    async fn get_sizing_preview(
        &self,
        _owner_id: &str,
        _preview_id: &str,
    ) -> Result<Option<SizingPreviewRecord>> {
        Ok(None)
    }
}

/// Optional progress sink used by SSE endpoints and scenario/decomposition orchestration.
pub trait ProgressSink: Send + Sync {
    fn stage(&self, stage: &str, status: &str);
    fn subset(&self, done: usize, total: usize) {
        let _ = (done, total);
    }
    fn cache_hit(&self, _hit: bool) {}
}

pub struct NoopProgress;

impl ProgressSink for NoopProgress {
    fn stage(&self, _stage: &str, _status: &str) {}
}

/// Helper alias for cached event-matrix lookup across crates.
pub type CachedEventsResult = Result<Option<EventReturnsMatrix>>;

/// Versioned curated nightly factor store abstraction (`curated_factors/v3/` in object storage,
/// or `InMemoryCuratedFactorStore` in tests).
#[async_trait]
pub trait CuratedFactorStore: Send + Sync {
    async fn load_latest_manifest(&self) -> Result<Option<CuratedManifest>>;
    async fn load_factor_returns_weekly(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>>;
    async fn load_factor_prices_weekly(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>>;
    async fn load_factor_covariance(&self, as_of: &str) -> Result<Option<CovarianceMatrix>>;
    async fn load_event_returns_matrix(&self, as_of: &str) -> Result<Option<EventReturnsMatrix>>;
    async fn load_regime_indicators(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>>;
    async fn load_macro_curves_fred(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>>;
    async fn load_macro_curves_jgb(&self, _as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
        Ok(None)
    }
    async fn load_display_fx_rates(&self, as_of: &str) -> Result<Option<DisplayFxRatesResponse>>;
    async fn publish_snapshot(&self, bundle: &CuratedSnapshotBundle) -> Result<CuratedManifest>;
    async fn record_failed_run(
        &self,
        as_of: &str,
        generated_at: &str,
        manifest: &CuratedManifest,
    ) -> Result<String>;
}

/// Helper timestamp formatting.
pub fn utc_day_key(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%d").to_string()
}
