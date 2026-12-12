use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;

use crate::curated::{CuratedManifest, CuratedSnapshotBundle};
use crate::errors::Result;
use crate::matrix::{CovarianceMatrix, EventReturnsMatrix, TimeSeriesMatrix};
use crate::schemas::{
    AuditEntry, DailyUsageDoc, DisplayFxRatesResponse, OAuthAuthCodeRecord, OAuthClientRecord,
    PortfolioSnapshotRecord, PurgeResponse, SavedPortfolioRecord, SavedScenarioListItem,
    SavedScenarioRecord, SharedSnapshotRecord,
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
}

/// Single low-level chokepoint trait implemented by `VertexGeminiClient` and wrapped by `MeteredGeminiClient` + mocks.
#[async_trait]
pub trait GeminiTransport: Send + Sync {
    async fn generate_content(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse>;

    async fn verify_ready(&self) -> Result<()>;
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
    async fn list_snapshots(&self, portfolio_id: &str) -> Result<Vec<PortfolioSnapshotRecord>>;
    async fn delete_snapshot(&self, portfolio_id: &str, snapshot_id: &str) -> Result<()>;

    // OAuth 2.1 Dynamic Client Registration & single-use authorization codes
    async fn save_oauth_client(&self, record: &OAuthClientRecord) -> Result<()>;
    async fn get_oauth_client(&self, client_id: &str) -> Result<Option<OAuthClientRecord>>;
    async fn delete_oauth_client(&self, client_id: &str) -> Result<bool>;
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

    // Audit log & governance
    async fn write_audit(&self, entry: &AuditEntry) -> Result<()>;
    async fn list_audit(&self, limit: usize) -> Result<Vec<AuditEntry>>;
    async fn export_all(&self) -> Result<Value>;
    async fn purge_all(&self) -> Result<PurgeResponse>;
    async fn ping(&self) -> Result<()>;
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
