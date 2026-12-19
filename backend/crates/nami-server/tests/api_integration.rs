use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use http::header::{
    self, ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_ENCODING,
    CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE, WWW_AUTHENTICATE,
};
use http::{Method, Request, Response, StatusCode};
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::errors::{NamiError, Result};
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::schemas::{
    AuditEntry, DailyUsageDoc, OAuthAuthCodeRecord, OAuthClientRecord, PortfolioSnapshotRecord,
    PurgeResponse, SavedPortfolioRecord, SavedScenarioListItem, SavedScenarioRecord,
    SharedSnapshotRecord,
};
use nami_core::traits::{
    GeminiTransport, GenerateContentRequest, GenerateContentResponse, GroundingWebChunk, JsonCache,
    MarketDataProvider, PersistenceStore, UsageTokens,
};
use nami_core::{NAMI_ENGINE_VERSION, PROMPT_VERSION};
use nami_data::{InMemoryCache, InMemoryFirestoreStore, WarmCache};
use nami_llm::{today_key, ScenarioEngineDeps, ScenarioSingleFlight};
use nami_server::build_router;
use nami_server::metrics::LogEntry;
use nami_server::middleware::{ERROR_CODE_HEADER, REQUEST_ID_HEADER};
use nami_server::ratelimit::{InMemoryRateLimiter, RateLimitSpec};
use nami_server::spa::SpaConfig;
use nami_server::state::{AppState, GcsPingFn, MetricsFetcherFn};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Deterministic test doubles
// ---------------------------------------------------------------------------

struct TempSpaDir(PathBuf);

impl TempSpaDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("nami-server-it-{}", Uuid::new_v4()));
        let assets = dir.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(
            dir.join("index.html"),
            "<!doctype html><html><body>nami-spa</body></html>",
        )
        .unwrap();
        std::fs::write(dir.join("favicon.ico"), b"ICO").unwrap();
        std::fs::write(
            assets.join("app.123.js"),
            format!("console.log('{}');", "x".repeat(2048)),
        )
        .unwrap();
        Self(dir)
    }
}

impl Drop for TempSpaDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct MockMarketData {
    fail_weekly: Mutex<HashSet<String>>,
    fail_daily: Mutex<HashSet<String>>,
    fail_all_daily: AtomicBool,
}

impl MockMarketData {
    fn new() -> Self {
        Self {
            fail_weekly: Mutex::new(HashSet::new()),
            fail_daily: Mutex::new(HashSet::new()),
            fail_all_daily: AtomicBool::new(false),
        }
    }

    fn seed(ticker: &str) -> u64 {
        let mut h: u64 = 14695981039346656037;
        for b in ticker.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(1099511628211);
        }
        h
    }

    fn splitmix(mut x: u64) -> f64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D049BB133111EB);
        x = x ^ (x >> 31);
        (x as f64) / (u64::MAX as f64)
    }

    fn weekly_return(ticker: &str, step: usize) -> f64 {
        let common_u = Self::splitmix(((step as u64) + 1).wrapping_mul(0x9E3779B97F4A7C15));
        let common_r = (common_u - 0.5) * 0.04;
        let idio_u = Self::splitmix(
            Self::seed(ticker).wrapping_add((step as u64).wrapping_mul(0xBF58476D1CE4E5B9)),
        );
        let idio_r = (idio_u - 0.5) * 0.03;

        match ticker {
            "SPY" => common_r + 0.08 * idio_r,
            "XLK" => 1.2 * common_r + 0.10 * idio_r,
            "ACWI" => 0.92 * common_r + 0.10 * idio_r,
            "^VIX" => -2.2 * common_r + 0.4 * idio_r,
            "^VIX3M" => -1.6 * common_r + 0.35 * idio_r,
            "SHY" => -0.05 * common_r + 0.04 * idio_r,
            "USDJPY=X" | "EURUSD=X" | "GBPUSD=X" | "USDSGD=X" | "USDHKD=X" => {
                0.1 * common_r + 0.2 * idio_r
            }
            _ => 0.65 * common_r + 0.8 * idio_r,
        }
    }

    fn base_price(ticker: &str) -> f64 {
        match ticker {
            "^VIX" => 18.0,
            "^VIX3M" => 20.5,
            "^TNX" => 4.2,
            "USDJPY=X" => 152.0,
            "EURUSD=X" => 1.09,
            "GBPUSD=X" => 1.27,
            "USDSGD=X" => 1.3176,
            "USDHKD=X" => 7.7831,
            "AAPL" => 200.0,
            "MSFT" => 400.0,
            "7203.T" => 3000.0,
            _ => 100.0,
        }
    }

    fn event_return_for_ticker(ticker: &str, scale: f64) -> f64 {
        match ticker {
            "SPY" | "ACWI" | "EFA" => -0.22 * scale,
            "XLK" | "XLY" | "XLC" | "MTUM" => -0.26 * scale,
            "XLF" | "XLI" | "XLB" | "XLRE" | "SIZE" => -0.24 * scale,
            "XLV" | "XLP" | "XLU" | "USMV" | "QUAL" | "VLUE" => -0.14 * scale,
            "XLE" | "CL=F" => -0.20 * scale,
            "^VIX" => 0.85 * scale,
            "^TNX" => -0.15 * scale,
            "DX-Y.NYB" => 0.04 * scale,
            "HYG" => -0.12 * scale,
            "GLD" => 0.05 * scale,
            "SHY" => 0.012 * scale,
            _ => -0.18 * scale,
        }
    }
}

#[async_trait]
impl MarketDataProvider for MockMarketData {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> Result<TimeSeriesMatrix> {
        {
            let failing = self.fail_weekly.lock().unwrap();
            for t in tickers {
                if failing.contains(t) {
                    return Err(NamiError::Unavailable(format!(
                        "Mock weekly failure for {t}"
                    )));
                }
            }
        }

        let n_weeks = lookback_weeks.unwrap_or(110).max(80);
        let anchor_end = end
            .map(|e| e - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
        let offset = anchor_end.weekday().num_days_from_monday() as i64;
        let last_monday = anchor_end - ChronoDuration::days(offset);
        let first_monday = match start {
            Some(s) => {
                let s_off = s.weekday().num_days_from_monday() as i64;
                (s - ChronoDuration::days(s_off))
                    .min(last_monday - ChronoDuration::weeks(n_weeks as i64 - 1))
            }
            None => last_monday - ChronoDuration::weeks(n_weeks as i64 - 1),
        };

        let mut dates = Vec::new();
        let mut cur = first_monday;
        while cur <= last_monday {
            dates.push(cur);
            cur += ChronoDuration::weeks(1);
        }

        let mut rows = vec![vec![0.0_f64; tickers.len()]; dates.len()];
        for (ci, ticker) in tickers.iter().enumerate() {
            let mut px = Self::base_price(ticker);
            for (ri, row) in rows.iter_mut().enumerate() {
                let r = Self::weekly_return(ticker, ri);
                px *= (1.0 + r).max(0.2);
                row[ci] = px;
            }
        }

        Ok(TimeSeriesMatrix {
            dates,
            columns: tickers.to_vec(),
            rows,
        })
    }

    async fn fetch_daily_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        _lookback_days: Option<usize>,
        _auto_adjust: bool,
    ) -> Result<TimeSeriesMatrix> {
        if self.fail_all_daily.load(Ordering::SeqCst) {
            return Err(NamiError::Unavailable("Mock daily market outage".into()));
        }
        {
            let failing = self.fail_daily.lock().unwrap();
            for t in tickers {
                if failing.contains(t) {
                    return Err(NamiError::Unavailable(format!(
                        "Mock daily failure for {t}"
                    )));
                }
            }
        }

        let end_inclusive = end
            .map(|e| e - ChronoDuration::days(1))
            .unwrap_or_else(latest_market_date);
        let start_date = start.unwrap_or(end_inclusive - ChronoDuration::days(10));
        let dates = if start_date < end_inclusive {
            vec![start_date, end_inclusive]
        } else {
            vec![end_inclusive - ChronoDuration::days(1), end_inclusive]
        };

        let scale = match start_date.year() {
            2020 => 1.0,  // covid-crash-2020
            2018 => 0.65, // q4-trade-war-2018
            2023 => 0.35, // svb-banking-2023
            y if y % 2 == 0 => 0.8,
            _ => 0.5,
        };
        let mut first_row = Vec::with_capacity(tickers.len());
        let mut last_row = Vec::with_capacity(tickers.len());
        for ticker in tickers {
            let base = Self::base_price(ticker);
            let is_fx_or_mark = matches!(
                ticker.as_str(),
                "USDJPY=X" | "EURUSD=X" | "GBPUSD=X" | "USDSGD=X" | "USDHKD=X"
            ) || end_inclusive
                >= latest_market_date() - ChronoDuration::days(7);
            first_row.push(base);
            if is_fx_or_mark {
                last_row.push(base);
            } else {
                let ret = Self::event_return_for_ticker(ticker, scale);
                last_row.push(base * (1.0 + ret));
            }
        }

        Ok(TimeSeriesMatrix {
            dates,
            columns: tickers.to_vec(),
            rows: vec![first_row, last_row],
        })
    }
}

struct MockGemini {
    calls: AtomicUsize,
    delay_ms: AtomicU64,
    fail_ready: AtomicBool,
    fail_all: AtomicBool,
    rerun_required_adjust: AtomicBool,
    tokens_per_call: Mutex<(u64, u64)>,
}

impl MockGemini {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            delay_ms: AtomicU64::new(0),
            fail_ready: AtomicBool::new(false),
            fail_all: AtomicBool::new(false),
            rerun_required_adjust: AtomicBool::new(false),
            tokens_per_call: Mutex::new((500, 300)),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl GeminiTransport for MockGemini {
    async fn generate_content(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_all.load(Ordering::SeqCst) {
            return Err(NamiError::Unavailable(
                "Mock provider unavailable (503)".into(),
            ));
        }
        let delay = self.delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let (tin, tout) = *self.tokens_per_call.lock().unwrap();
        let usage = UsageTokens {
            tokens_in: tin,
            tokens_out: tout,
            thinking: tout / 2,
        };

        if req.response_schema.is_none() {
            let chunks = if req.use_google_search {
                vec![GroundingWebChunk {
                    uri: "https://example.org/macro-brief".to_string(),
                    title: Some("Macro Stress Brief".to_string()),
                    raw: json!({"web": {"uri": "https://example.org/macro-brief", "title": "Macro Stress Brief"}}),
                }]
            } else {
                Vec::new()
            };
            return Ok(GenerateContentResponse {
                text: Some(
                    "Grounded stress narrative with risk-off equity drawdown and volatility spike."
                        .to_string(),
                ),
                usage,
                grounding_chunks: chunks,
                ..Default::default()
            });
        }

        let props = req
            .response_schema
            .as_ref()
            .and_then(|s| s.get("properties"))
            .and_then(Value::as_object)
            .unwrap();

        if props.contains_key("selected_events") {
            return Ok(GenerateContentResponse {
                text: Some(
                    json!({
                        "selected_events": [
                            {"event_id": "covid-crash-2020", "why_relevant": "Severe global selloff."},
                            {"event_id": "q4-trade-war-2018", "why_relevant": "Trade & rate repricing."},
                            {"event_id": "svb-banking-2023", "why_relevant": "Financial & rate tightening shock."}
                        ],
                        "reasoning": "Matched historical analogs."
                    })
                    .to_string(),
                ),
                usage,
                grounding_chunks: Vec::new(),
                ..Default::default()
            });
        }

        if props.contains_key("factor_shocks") {
            return Ok(GenerateContentResponse {
                text: Some(
                    json!({
                        "factor_shocks": [
                            {"factor": "SPY", "shock": -0.15, "reasoning": "Broad equity repricing."},
                            {"factor": "XLK", "shock": -0.18, "reasoning": "Tech multiple compression."},
                            {"factor": "VIX", "shock": 0.45, "reasoning": "Implied vol jump."}
                        ],
                        "periphery_shocks": [],
                        "narrative": "Grounded stress narrative with risk-off equity drawdown and volatility spike."
                    })
                    .to_string(),
                ),
                usage,
                grounding_chunks: Vec::new(),
                ..Default::default()
            });
        }

        if props.contains_key("scope") {
            if self.rerun_required_adjust.load(Ordering::SeqCst) {
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "scope": "rerun_required",
                            "edits": [],
                            "rejection_reason": "Adding a sovereign default introduces a new transmission mechanism."
                        })
                        .to_string(),
                    ),
                    usage,
                    grounding_chunks: Vec::new(),
                    ..Default::default()
                });
            }
            return Ok(GenerateContentResponse {
                text: Some(
                    json!({
                        "scope": "local",
                        "edits": [
                            {"factor": "SPY", "new_shock": -0.18, "reasoning": "Deepened market shock."}
                        ],
                        "rejection_reason": null
                    })
                    .to_string(),
                ),
                usage,
                grounding_chunks: Vec::new(),
                ..Default::default()
            });
        }

        if props.contains_key("checkpoints") {
            return Ok(GenerateContentResponse {
                text: Some(
                    json!({
                        "narrative": "Multi-horizon macro tightening path.",
                        "macro_assumptions": ["Rates rise 60 bps over 3M then ease"],
                        "checkpoints": [
                            {
                                "label": "1M",
                                "horizon_weeks": 4.0,
                                "narrative_note": "Initial repricing.",
                                "macro_anchors": [
                                    {"factor": "TNX", "shock": 0.004, "reasoning": "Yield spike"},
                                    {"factor": "VIX", "shock": 0.35, "reasoning": "Vol jump"}
                                ],
                                "overrides": [],
                                "periphery_shocks": []
                            },
                            {
                                "label": "3M",
                                "horizon_weeks": 13.0,
                                "narrative_note": "Peak pressure.",
                                "macro_anchors": [
                                    {"factor": "TNX", "shock": 0.006, "reasoning": "Higher for longer"},
                                    {"factor": "VIX", "shock": 0.25, "reasoning": "Elevated vol"}
                                ],
                                "overrides": [],
                                "periphery_shocks": []
                            }
                        ]
                    })
                    .to_string(),
                ),
                usage,
                grounding_chunks: Vec::new(),
                ..Default::default()
            });
        }

        if props.contains_key("sub_narratives") {
            return Ok(GenerateContentResponse {
                text: Some(
                    json!({
                        "sub_narratives": [
                            "Policy rate spike tightens financial conditions.",
                            "Supply chain tariff shock hits tech margins."
                        ]
                    })
                    .to_string(),
                ),
                usage,
                grounding_chunks: Vec::new(),
                ..Default::default()
            });
        }

        unreachable!("unexpected response schema in MockGemini")
    }

    async fn verify_ready(&self) -> Result<()> {
        if self.fail_ready.load(Ordering::SeqCst) {
            Err(NamiError::Unavailable("Gemini ADC unavailable".into()))
        } else {
            Ok(())
        }
    }
}

struct ToggleCache {
    inner: InMemoryCache,
    fail_reads: AtomicBool,
}

impl ToggleCache {
    fn new() -> Self {
        Self {
            inner: InMemoryCache::new(),
            fail_reads: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl JsonCache for ToggleCache {
    async fn get_json(&self, key: &str, ttl_hours: u64) -> Result<Option<Value>> {
        if self.fail_reads.load(Ordering::SeqCst) {
            return Err(NamiError::Unavailable("GCS 403 denied".into()));
        }
        self.inner.get_json(key, ttl_hours).await
    }

    async fn put_json(&self, key: &str, data: &Value) -> Result<()> {
        self.inner.put_json(key, data).await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.inner.delete(key).await
    }
}

struct ToggleStore {
    inner: InMemoryFirestoreStore,
    fail_all: AtomicBool,
}

impl ToggleStore {
    fn new() -> Self {
        Self {
            inner: InMemoryFirestoreStore::new(),
            fail_all: AtomicBool::new(false),
        }
    }

    fn check(&self) -> Result<()> {
        if self.fail_all.load(Ordering::SeqCst) {
            Err(NamiError::StoreUnavailable(
                "The database (default) does not exist.".into(),
            ))
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl PersistenceStore for ToggleStore {
    async fn save_scenario(&self, record: &SavedScenarioRecord) -> Result<String> {
        self.check()?;
        self.inner.save_scenario(record).await
    }
    async fn get_scenario(&self, id: &str) -> Result<Option<SavedScenarioRecord>> {
        self.check()?;
        self.inner.get_scenario(id).await
    }
    async fn list_scenarios(
        &self,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SavedScenarioListItem>> {
        self.check()?;
        self.inner.list_scenarios(tag, limit).await
    }
    async fn delete_scenario(&self, id: &str) -> Result<()> {
        self.check()?;
        self.inner.delete_scenario(id).await
    }
    async fn save_shared_snapshot(&self, record: &SharedSnapshotRecord) -> Result<String> {
        self.check()?;
        self.inner.save_shared_snapshot(record).await
    }
    async fn get_shared_snapshot(&self, share_id: &str) -> Result<Option<SharedSnapshotRecord>> {
        self.check()?;
        self.inner.get_shared_snapshot(share_id).await
    }
    async fn create_portfolio(&self, record: &SavedPortfolioRecord) -> Result<String> {
        self.check()?;
        self.inner.create_portfolio(record).await
    }
    async fn get_portfolio(&self, id: &str) -> Result<Option<SavedPortfolioRecord>> {
        self.check()?;
        self.inner.get_portfolio(id).await
    }
    async fn list_portfolios(&self) -> Result<Vec<SavedPortfolioRecord>> {
        self.check()?;
        self.inner.list_portfolios().await
    }
    async fn update_portfolio(&self, id: &str, record: &SavedPortfolioRecord) -> Result<()> {
        self.check()?;
        self.inner.update_portfolio(id, record).await
    }
    async fn delete_portfolio(&self, id: &str) -> Result<usize> {
        self.check()?;
        self.inner.delete_portfolio(id).await
    }
    async fn save_snapshot(
        &self,
        portfolio_id: &str,
        record: &PortfolioSnapshotRecord,
    ) -> Result<String> {
        self.check()?;
        self.inner.save_snapshot(portfolio_id, record).await
    }
    async fn get_snapshot(
        &self,
        portfolio_id: &str,
        snapshot_id: &str,
    ) -> Result<Option<PortfolioSnapshotRecord>> {
        self.check()?;
        self.inner.get_snapshot(portfolio_id, snapshot_id).await
    }
    async fn list_snapshots(&self, portfolio_id: &str) -> Result<Vec<PortfolioSnapshotRecord>> {
        self.check()?;
        self.inner.list_snapshots(portfolio_id).await
    }
    async fn delete_snapshot(&self, portfolio_id: &str, snapshot_id: &str) -> Result<()> {
        self.check()?;
        self.inner.delete_snapshot(portfolio_id, snapshot_id).await
    }
    async fn save_oauth_client(&self, record: &OAuthClientRecord) -> Result<()> {
        self.check()?;
        self.inner.save_oauth_client(record).await
    }
    async fn get_oauth_client(&self, client_id: &str) -> Result<Option<OAuthClientRecord>> {
        self.check()?;
        self.inner.get_oauth_client(client_id).await
    }
    async fn delete_oauth_client(&self, client_id: &str) -> Result<bool> {
        self.check()?;
        self.inner.delete_oauth_client(client_id).await
    }
    async fn save_oauth_code(&self, record: &OAuthAuthCodeRecord) -> Result<()> {
        self.check()?;
        self.inner.save_oauth_code(record).await
    }
    async fn consume_oauth_code(&self, code_hash: &str) -> Result<Option<OAuthAuthCodeRecord>> {
        self.check()?;
        self.inner.consume_oauth_code(code_hash).await
    }
    async fn reserve_budget(
        &self,
        day: &str,
        amount: f64,
        cap: f64,
        count_run: bool,
    ) -> Result<bool> {
        self.check()?;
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
        self.check()?;
        self.inner
            .settle_budget(day, reserved, actual, tokens_in, tokens_out)
            .await
    }
    async fn increment_daily_run(&self, day: &str) -> Result<u64> {
        self.check()?;
        self.inner.increment_daily_run(day).await
    }
    async fn usage_daily(&self, day: &str) -> Result<DailyUsageDoc> {
        self.check()?;
        self.inner.usage_daily(day).await
    }
    async fn usage_daily_batch(&self, days: &[String]) -> Result<HashMap<String, DailyUsageDoc>> {
        self.check()?;
        self.inner.usage_daily_batch(days).await
    }
    async fn unlock_failure_count(&self, key: &str, window_seconds: u64) -> Result<u32> {
        self.check()?;
        self.inner.unlock_failure_count(key, window_seconds).await
    }
    async fn record_failed_unlock(&self, key: &str, window_seconds: u64) -> Result<u32> {
        self.check()?;
        self.inner.record_failed_unlock(key, window_seconds).await
    }
    async fn clear_unlock_failures(&self, key: &str) -> Result<()> {
        self.check()?;
        self.inner.clear_unlock_failures(key).await
    }
    async fn write_audit(&self, entry: &AuditEntry) -> Result<()> {
        self.check()?;
        self.inner.write_audit(entry).await
    }
    async fn list_audit(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        self.check()?;
        self.inner.list_audit(limit).await
    }
    async fn export_all(&self) -> Result<Value> {
        self.check()?;
        self.inner.export_all().await
    }
    async fn purge_all(&self) -> Result<PurgeResponse> {
        self.check()?;
        self.inner.purge_all().await
    }
    async fn ping(&self) -> Result<()> {
        self.check()?;
        self.inner.ping().await
    }
}

struct TestHarness {
    app: Router,
    store: Arc<ToggleStore>,
    market: Arc<MockMarketData>,
    gemini: Arc<MockGemini>,
    scenario_cache: Arc<ToggleCache>,
    warm_cache: Arc<WarmCache>,
    gcs_fail: Arc<AtomicBool>,
    _spa_guard: TempSpaDir,
}

impl TestHarness {
    fn new() -> Self {
        Self::with_custom(
            Config::default(),
            Some("test-passcode".to_string()),
            true,
            Arc::new(|_days| Box::pin(async { Ok(Vec::new()) })),
        )
    }

    fn with_custom(
        config: Config,
        passcode_override: Option<String>,
        disable_rate_limiters: bool,
        metrics_fetcher: MetricsFetcherFn,
    ) -> Self {
        Self::with_custom_and_curated(
            config,
            passcode_override,
            disable_rate_limiters,
            metrics_fetcher,
            None,
        )
    }

    fn with_custom_and_curated(
        config: Config,
        passcode_override: Option<String>,
        disable_rate_limiters: bool,
        metrics_fetcher: MetricsFetcherFn,
        curated_store: Option<Arc<dyn nami_core::traits::CuratedFactorStore>>,
    ) -> Self {
        let store = Arc::new(ToggleStore::new());
        let market = Arc::new(MockMarketData::new());
        let gemini = Arc::new(MockGemini::new());
        let scenario_cache = Arc::new(ToggleCache::new());
        let decomposition_cache = Arc::new(InMemoryCache::new());
        let warm_cache = Arc::new(WarmCache::with_stores(None, curated_store));
        let gcs_fail = Arc::new(AtomicBool::new(false));
        let gcs_fail_ping = Arc::clone(&gcs_fail);
        let gcs_bucket_ping: GcsPingFn = Arc::new(move || {
            let flag = Arc::clone(&gcs_fail_ping);
            Box::pin(async move {
                if flag.load(Ordering::SeqCst) {
                    Err(NamiError::Unavailable("GCS bucket unreachable".into()))
                } else {
                    Ok(())
                }
            })
        });

        let deps = Arc::new(ScenarioEngineDeps {
            config: config.clone(),
            market: market.clone(),
            warm_cache: Arc::clone(&warm_cache),
            scenario_cache: scenario_cache.clone(),
            decomposition_cache,
            single_flight: Arc::new(ScenarioSingleFlight::new()),
        });

        let llm_limiter = Arc::new(InMemoryRateLimiter::with_disabled(
            RateLimitSpec::parse(&config.rate_limit_llm).unwrap(),
            disable_rate_limiters,
        ));
        let unlock_limiter = Arc::new(InMemoryRateLimiter::with_disabled(
            RateLimitSpec::parse(&config.rate_limit_unlock).unwrap(),
            disable_rate_limiters,
        ));
        let interest_limiter = Arc::new(InMemoryRateLimiter::with_disabled(
            RateLimitSpec::parse("30/minute").unwrap(),
            disable_rate_limiters,
        ));

        let spa_guard = TempSpaDir::new();
        let state = AppState {
            config,
            deps,
            store: store.clone(),
            gemini_transport: gemini.clone(),
            auth_provider: None,
            gcs_bucket_ping,
            http_client: reqwest::Client::new(),
            llm_limiter,
            unlock_limiter,
            interest_limiter,
            passcode_override,
            spa_config: SpaConfig::new(spa_guard.0.clone()),
            docs_dir: None,
            metrics_fetcher,
            predictive_refresh_sf: Arc::new(nami_llm::PredictiveRefreshSingleFlight::new()),
            predictive_jobs: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            analysis_review_cache: Arc::new(nami_llm::AnalysisReviewCache::new()),
            analysis_run_reviews: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        };

        let app = build_router(state);
        Self {
            app,
            store,
            market,
            gemini,
            scenario_cache,
            warm_cache,
            gcs_fail,
            _spa_guard: spa_guard,
        }
    }

    async fn send(&self, req: Request<Body>) -> Response<Body> {
        self.app.clone().oneshot(req).await.unwrap()
    }

    async fn get(&self, uri: &str, cookie: Option<&str>) -> Response<Body> {
        let mut b = Request::builder().method(Method::GET).uri(uri);
        if let Some(c) = cookie {
            b = b.header(COOKIE, c);
        }
        self.send(b.body(Body::empty()).unwrap()).await
    }

    async fn post_json(&self, uri: &str, payload: &Value, cookie: Option<&str>) -> Response<Body> {
        let mut b = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            b = b.header(COOKIE, c);
        }
        self.send(b.body(Body::from(payload.to_string())).unwrap())
            .await
    }

    async fn patch_json(&self, uri: &str, payload: &Value, cookie: Option<&str>) -> Response<Body> {
        let mut b = Request::builder()
            .method(Method::PATCH)
            .uri(uri)
            .header(CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            b = b.header(COOKIE, c);
        }
        self.send(b.body(Body::from(payload.to_string())).unwrap())
            .await
    }

    async fn delete(&self, uri: &str, cookie: Option<&str>) -> Response<Body> {
        let mut b = Request::builder().method(Method::DELETE).uri(uri);
        if let Some(c) = cookie {
            b = b.header(COOKIE, c);
        }
        self.send(b.body(Body::empty()).unwrap()).await
    }

    async fn unlock_admin_cookie(&self) -> String {
        let resp = self
            .post_json(
                "/api/auth/unlock",
                &json!({"passcode": "test-passcode"}),
                None,
            )
            .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let set_cookie = resp
            .headers()
            .get(SET_COOKIE)
            .expect("Set-Cookie header")
            .to_str()
            .unwrap();
        set_cookie.split(';').next().unwrap().to_string()
    }
}

async fn read_json(resp: Response<Body>) -> Value {
    let bytes = to_bytes(resp.into_body(), 10 * 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).expect("valid JSON response")
}

async fn read_text(resp: Response<Body>) -> String {
    let bytes = to_bytes(resp.into_body(), 10 * 1024 * 1024).await.unwrap();
    String::from_utf8(bytes.to_vec()).expect("valid UTF-8 response")
}

fn parse_sse_events(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|json_str| serde_json::from_str(json_str).expect("valid SSE JSON frame"))
        .collect()
}

// ---------------------------------------------------------------------------
// 1. Public metadata, docs, FX, factors, samples, portfolio validation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn health_meta_methodology_fx_factors_samples_and_validate() {
    let h = TestHarness::new();

    // GET /api/health
    let health_resp = h
        .send(
            Request::builder()
                .uri("/api/health")
                .header(REQUEST_ID_HEADER, "req-health-1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(health_resp.status(), StatusCode::OK);
    assert_eq!(
        health_resp.headers().get(REQUEST_ID_HEADER).unwrap(),
        "req-health-1"
    );
    assert_eq!(read_json(health_resp).await, json!({"status": "ok"}));

    // GET /api/meta
    let meta_resp = h.get("/api/meta", None).await;
    assert_eq!(meta_resp.status(), StatusCode::OK);
    assert_eq!(
        meta_resp.headers().get(CACHE_CONTROL).unwrap(),
        "public, max-age=300"
    );
    assert_eq!(
        read_json(meta_resp).await,
        json!({"disclaimer": DISCLAIMER_SHORT})
    );

    // GET /api/docs/methodology (en, ja, invalid -> 422)
    let en_resp = h.get("/api/docs/methodology", None).await;
    assert_eq!(en_resp.status(), StatusCode::OK);
    assert_eq!(
        en_resp.headers().get(CONTENT_TYPE).unwrap(),
        "text/plain; charset=utf-8"
    );
    assert_eq!(
        en_resp.headers().get(CACHE_CONTROL).unwrap(),
        "public, max-age=300"
    );
    assert!(read_text(en_resp).await.contains("# Methodology"));

    let ja_resp = h.get("/api/docs/methodology?lang=ja", None).await;
    assert_eq!(ja_resp.status(), StatusCode::OK);
    assert!(!read_text(ja_resp).await.is_empty());

    let bad_lang = h.get("/api/docs/methodology?lang=fr", None).await;
    assert_eq!(bad_lang.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // GET /api/fx/rates (healthy + fail-closed empty rates on outage)
    let fx_resp = h.get("/api/fx/rates", None).await;
    assert_eq!(fx_resp.status(), StatusCode::OK);
    assert_eq!(
        fx_resp.headers().get(CACHE_CONTROL).unwrap(),
        "public, max-age=300"
    );
    let fx_json = read_json(fx_resp).await;
    assert_eq!(fx_json["base"], "USD");
    assert!(fx_json["rates"]["JPY"].as_f64().unwrap() > 100.0);
    assert!(fx_json["rates"]["EUR"].as_f64().unwrap() > 0.5);
    assert!(fx_json["rates"]["GBP"].as_f64().unwrap() > 0.5);
    assert_eq!(fx_json["rates"]["SGD"], 1.3176);
    assert_eq!(fx_json["rates"]["HKD"], 7.7831);
    for code in ["SGD", "HKD"] {
        assert_eq!(fx_json["as_of"][code], fx_json["as_of"]["JPY"]);
    }

    let h_outage = TestHarness::new();
    h_outage.market.fail_all_daily.store(true, Ordering::SeqCst);
    let fx_down = h_outage.get("/api/fx/rates", None).await;
    assert_eq!(fx_down.status(), StatusCode::OK);
    assert_eq!(read_json(fx_down).await["rates"], json!({}));

    // GET /api/factors
    let factors_resp = h.get("/api/factors", None).await;
    assert_eq!(factors_resp.status(), StatusCode::OK);
    assert_eq!(
        factors_resp.headers().get(CACHE_CONTROL).unwrap(),
        "public, max-age=300"
    );
    let factors_json = read_json(factors_resp).await;
    let factors_arr = factors_json.as_array().unwrap();
    assert_eq!(factors_arr.len(), 28);
    assert!(factors_arr
        .iter()
        .any(|f| f["key"] == "EWJ" && f["unit"] == "simple_return"));
    assert!(factors_arr
        .iter()
        .any(|f| f["key"] == "USDJPY" && f["unit"] == "log_return"));
    assert!(factors_arr
        .iter()
        .any(|f| f["key"] == "TNX" && f["unit"] == "yield_change"));

    // GET /api/portfolios/samples
    let samples_resp = h.get("/api/portfolios/samples", None).await;
    assert_eq!(samples_resp.status(), StatusCode::OK);
    assert_eq!(
        samples_resp.headers().get(CACHE_CONTROL).unwrap(),
        "public, max-age=300"
    );
    assert_eq!(read_json(samples_resp).await.as_array().unwrap().len(), 4);

    // GET /api/portfolios/ticker-metadata (full & filtered with unknown ticker)
    let full_meta = h.get("/api/portfolios/ticker-metadata", None).await;
    assert_eq!(full_meta.status(), StatusCode::OK);
    assert_eq!(
        full_meta.headers().get(CACHE_CONTROL).unwrap(),
        "public, max-age=300"
    );
    assert!(read_json(full_meta).await["ticker_meta"]["AAPL"].is_object());

    let filtered_meta = h
        .get(
            "/api/portfolios/ticker-metadata?tickers=aapl,unknown_xyz",
            None,
        )
        .await;
    assert_eq!(filtered_meta.status(), StatusCode::OK);
    let fm = read_json(filtered_meta).await;
    assert_eq!(
        fm["ticker_meta"]["UNKNOWN_XYZ"],
        json!({"sector": "Unknown", "country": "Unknown"})
    );
    assert!(fm["ticker_meta"]["AAPL"]["sector"].as_str().unwrap() != "Unknown");

    // GET /api/scenarios/samples
    let sc_samples = h.get("/api/scenarios/samples", None).await;
    assert_eq!(sc_samples.status(), StatusCode::OK);
    assert_eq!(
        sc_samples.headers().get(CACHE_CONTROL).unwrap(),
        "public, max-age=300"
    );
    assert_eq!(read_json(sc_samples).await.as_array().unwrap().len(), 9);

    // POST /api/portfolio/validate (strictly admin-only; visitor -> 403; admin percent normalization + L/S + invalid + unknown field -> 422)
    let val_visitor = h
        .post_json(
            "/api/portfolio/validate",
            &json!({"holdings": {"aapl": 60.0, "msft": 40.0}}),
            None,
        )
        .await;
    assert_eq!(val_visitor.status(), StatusCode::FORBIDDEN);

    let admin_cookie = h.unlock_admin_cookie().await;
    let val_ok = h
        .post_json(
            "/api/portfolio/validate",
            &json!({"holdings": {"aapl": 60.0, "msft": 40.0}}),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(val_ok.status(), StatusCode::OK);
    let val_ok_json = read_json(val_ok).await;
    assert_eq!(val_ok_json["ok"], true);
    assert!((val_ok_json["normalized_holdings"]["AAPL"].as_f64().unwrap() - 0.6).abs() < 1e-9);
    assert!((val_ok_json["gross_exposure"].as_f64().unwrap() - 1.0).abs() < 1e-9);
    assert!((val_ok_json["net_exposure"].as_f64().unwrap() - 1.0).abs() < 1e-9);

    // Phase 58: funded 130/30 and dollar-neutral L/S books validate cleanly with signed weights
    let val_ls = h
        .post_json(
            "/api/portfolio/validate",
            &json!({"holdings": {"AAPL": 0.65, "MSFT": 0.65, "XLE": -0.30}}),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(val_ls.status(), StatusCode::OK);
    let val_ls_json = read_json(val_ls).await;
    assert_eq!(val_ls_json["ok"], true);
    assert!((val_ls_json["gross_exposure"].as_f64().unwrap() - 1.6).abs() < 1e-9);
    assert!((val_ls_json["net_exposure"].as_f64().unwrap() - 1.0).abs() < 1e-9);

    let val_dn = h
        .post_json(
            "/api/portfolio/validate",
            &json!({"holdings": {"AAPL": 0.50, "XLE": -0.50}}),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(val_dn.status(), StatusCode::OK);
    let val_dn_json = read_json(val_dn).await;
    assert_eq!(val_dn_json["ok"], true);
    assert!((val_dn_json["gross_exposure"].as_f64().unwrap() - 1.0).abs() < 1e-9);
    assert!(val_dn_json["net_exposure"].as_f64().unwrap().abs() < 1e-9);

    let val_bad = h
        .post_json(
            "/api/portfolio/validate",
            &json!({"holdings": {"CASH": 1.0}}),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(val_bad.status(), StatusCode::OK);
    assert_eq!(read_json(val_bad).await["ok"], false);

    let unknown_field = h
        .post_json(
            "/api/portfolio/validate",
            &json!({"holdings": {"AAPL": 1.0}, "bogus": true}),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(unknown_field.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

// ---------------------------------------------------------------------------
// 2. Readiness probe (healthy 200 & degraded 503)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ready_probe_healthy_and_degraded_503() {
    let h = TestHarness::new();

    let ok = h.get("/api/ready", None).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(
        read_json(ok).await,
        json!({"ready": true, "checks": {"firestore": "ok", "gcs": "ok", "gemini": "ok"}})
    );

    h.gcs_fail.store(true, Ordering::SeqCst);
    let gcs_down = h.get("/api/ready", None).await;
    assert_eq!(gcs_down.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        read_json(gcs_down).await,
        json!({"ready": false, "checks": {"firestore": "ok", "gcs": "unavailable", "gemini": "ok"}})
    );
    h.gcs_fail.store(false, Ordering::SeqCst);

    h.store.fail_all.store(true, Ordering::SeqCst);
    let fs_down = h.get("/api/ready", None).await;
    assert_eq!(fs_down.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        read_json(fs_down).await["checks"]["firestore"],
        "unavailable"
    );
    h.store.fail_all.store(false, Ordering::SeqCst);

    h.gemini.fail_ready.store(true, Ordering::SeqCst);
    let gem_down = h.get("/api/ready", None).await;
    assert_eq!(gem_down.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(read_json(gem_down).await["checks"]["gemini"], "unavailable");
}

// ---------------------------------------------------------------------------
// 3. Access, auth unlock/lock, durable lockout, and unconfigured passcode
// ---------------------------------------------------------------------------

#[tokio::test]
async fn access_unlock_lock_durable_lockout_and_unconfigured_passcode() {
    let cfg = Config {
        unlock_max_failures: 2,
        ..Config::default()
    };
    let h = TestHarness::with_custom(
        cfg,
        Some("test-passcode".to_string()),
        true,
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
    );

    // Visitor access
    let acc = h.get("/api/access", None).await;
    assert_eq!(acc.status(), StatusCode::OK);
    assert_eq!(acc.headers().get(CACHE_CONTROL).unwrap(), "no-store");
    let acc_json = read_json(acc).await;
    assert_eq!(acc_json["access_mode"], "visitor");
    assert_eq!(acc_json["admin_available"], true);
    assert_eq!(acc_json["permissions"]["custom_portfolio"], false);

    // Durable lockout after 2 failures for attacker IP 1.2.3.4
    for _ in 0..2 {
        let bad = h
            .send(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/auth/unlock")
                    .header(CONTENT_TYPE, "application/json")
                    .header("x-forwarded-for", "1.2.3.4")
                    .body(Body::from(r#"{"passcode":"wrong"}"#))
                    .unwrap(),
            )
            .await;
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    }
    // Even the right passcode is rejected with 429 rate_limited while locked out.
    let locked = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/unlock")
                .header(CONTENT_TYPE, "application/json")
                .header("x-forwarded-for", "1.2.3.4")
                .body(Body::from(r#"{"passcode":"test-passcode"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        locked.headers().get(ERROR_CODE_HEADER).unwrap(),
        "rate_limited"
    );

    // Different IP unlocks cleanly
    let good = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/unlock")
                .header(CONTENT_TYPE, "application/json")
                .header("x-forwarded-for", "8.8.8.8")
                .body(Body::from(r#"{"passcode":"test-passcode"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(good.status(), StatusCode::OK);
    let set_cookie = good
        .headers()
        .get(SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.starts_with("nami_admin=admin."));
    assert!(set_cookie.contains("HttpOnly"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    assert_eq!(read_json(good).await["access_mode"], "admin");

    // GET /api/access with cookie -> admin
    let admin_acc = h.get("/api/access", Some(&cookie)).await;
    assert_eq!(read_json(admin_acc).await["access_mode"], "admin");

    // POST /api/auth/lock accepts `{}` JSON body AND clears cookie
    let lock_resp = h
        .post_json("/api/auth/lock", &json!({}), Some(&cookie))
        .await;
    assert_eq!(lock_resp.status(), StatusCode::OK);
    let clear_cookie = lock_resp
        .headers()
        .get(SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(clear_cookie.contains("Max-Age=0"));
    assert_eq!(read_json(lock_resp).await["access_mode"], "visitor");

    // POST /api/auth/lock also accepts empty body
    let lock_empty = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/lock")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(lock_empty.status(), StatusCode::OK);

    // Unconfigured passcode -> 503 on unlock, admin_available=false
    let h_unconf = TestHarness::with_custom(
        Config::default(),
        Some(String::new()),
        true,
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
    );
    assert_eq!(
        read_json(h_unconf.get("/api/access", None).await).await["admin_available"],
        false
    );
    let unconf_unlock = h_unconf
        .post_json("/api/auth/unlock", &json!({"passcode": "anything"}), None)
        .await;
    assert_eq!(unconf_unlock.status(), StatusCode::SERVICE_UNAVAILABLE);
}

// ---------------------------------------------------------------------------
// 4. Scenario run: visitor rules, validation, cache hit, single-flight
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scenario_run_visitor_guards_validation_cache_hit_and_single_flight() {
    let h = TestHarness::new();
    let cookie = h.unlock_admin_cookie().await;

    // Visitor rejects admin-only fields
    for payload in [
        json!({"sample_scenario_key": "china_tariffs", "portfolio_holdings": {"AAPL": 1.0}}),
        json!({"sample_scenario_key": "china_tariffs", "portfolio_key": "us_tech_growth", "portfolio_name": "Mine"}),
        json!({"sample_scenario_key": "china_tariffs", "portfolio_key": "us_tech_growth", "position_quantities": {"AAPL": 10.0}}),
        json!({"sample_scenario_key": "china_tariffs", "portfolio_key": "us_tech_growth", "portfolio_nav": 100000.0}),
        json!({"sample_scenario_key": "china_tariffs", "portfolio_key": "us_tech_growth", "reporting_currency": "USD"}),
        json!({"sample_scenario_key": "china_tariffs", "portfolio_key": "us_tech_growth", "benchmark": "SPY"}),
        json!({"sample_scenario_key": "china_tariffs", "portfolio_key": "us_tech_growth", "as_of_date": "2024-06-14"}),
    ] {
        let resp = h.post_json("/api/scenarios/run", &payload, None).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "payload={payload}");
    }

    // Text length validation -> 422
    let too_short = h
        .post_json(
            "/api/scenarios/run",
            &json!({"scenario_text": "short", "portfolio_key": "us_tech_growth"}),
            None,
        )
        .await;
    assert_eq!(too_short.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let too_long = h
        .post_json(
            "/api/scenarios/run",
            &json!({"scenario_text": "x".repeat(2001), "portfolio_key": "us_tech_growth"}),
            None,
        )
        .await;
    assert_eq!(too_long.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Admin future as_of_date -> 422; non-USD reporting_currency -> 422
    let future_date = (latest_market_date() + ChronoDuration::days(5))
        .format("%Y-%m-%d")
        .to_string();
    let future_resp = h
        .post_json(
            "/api/scenarios/run",
            &json!({"sample_scenario_key": "china_tariffs", "portfolio_key": "us_tech_growth", "as_of_date": future_date}),
            Some(&cookie),
        )
        .await;
    assert_eq!(future_resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let non_usd = h
        .post_json(
            "/api/scenarios/run",
            &json!({"sample_scenario_key": "china_tariffs", "portfolio_key": "us_tech_growth", "portfolio_nav": 100000.0, "reporting_currency": "EUR"}),
            Some(&cookie),
        )
        .await;
    assert_eq!(non_usd.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Visitor custom scenario text on sample portfolio -> 200
    let body = json!({
        "scenario_text": "Sudden global semiconductor export ban and yield jump",
        "portfolio_key": "us_tech_growth"
    });
    let first = h.post_json("/api/scenarios/run", &body, None).await;
    assert_eq!(first.status(), StatusCode::OK);
    let first_json = read_json(first).await;
    assert!(first_json["cache_key"].as_str().unwrap().len() == 64);
    assert_eq!(
        first_json["reproducibility"]["nami_engine_version"],
        NAMI_ENGINE_VERSION
    );
    assert_eq!(
        first_json["reproducibility"]["prompt_version"],
        PROMPT_VERSION
    );
    assert!(first_json["analog_events"].as_object().unwrap().len() >= 30);
    let calls_after_first = h.gemini.call_count();
    assert_eq!(calls_after_first, 3); // select_analogs + grounded_narrative + extract_shocks

    // Second identical call hits cache -> 0 new Gemini calls
    let second = h.post_json("/api/scenarios/run", &body, None).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(h.gemini.call_count(), calls_after_first);

    // Single-flight: two concurrent identical misses execute Gemini ONCE!
    let sf_body = json!({
        "scenario_text": "Concurrent single-flight oil chokepoint stress test",
        "portfolio_key": "defensive_mix"
    });
    h.gemini.delay_ms.store(40, Ordering::SeqCst);
    let calls_before_sf = h.gemini.call_count();
    let (r1, r2) = tokio::join!(
        h.post_json("/api/scenarios/run", &sf_body, None),
        h.post_json("/api/scenarios/run", &sf_body, None),
    );
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(h.gemini.call_count() - calls_before_sf, 3);
}

// ---------------------------------------------------------------------------
// 5. Scenario run-stream SSE preamble, stage frames, done, and gzip bypass
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scenario_run_stream_sse_frames_and_gzip_bypass() {
    let h = TestHarness::new();
    let payload = json!({
        "scenario_text": "Streaming stress test for credit spread blowout",
        "portfolio_key": "us_tech_growth"
    });

    let resp = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/scenarios/run-stream")
                .header(CONTENT_TYPE, "application/json")
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers().get(CONTENT_ENCODING).is_none(),
        "SSE stream must bypass gzip compression"
    );
    assert_eq!(
        resp.headers().get(CONTENT_TYPE).unwrap(),
        "text/event-stream; charset=utf-8"
    );
    assert_eq!(resp.headers().get(CACHE_CONTROL).unwrap(), "no-cache");
    assert_eq!(resp.headers().get("x-accel-buffering").unwrap(), "no");

    let text = read_text(resp).await;
    assert!(text.starts_with(": connected\n\n"));
    let events = parse_sse_events(&text);
    let stages: Vec<&str> = events
        .iter()
        .filter_map(|e| e.get("stage").and_then(Value::as_str))
        .collect();
    assert!(stages.contains(&"cache_check"));
    assert!(stages.contains(&"market"));
    assert!(stages.contains(&"analogs"));
    assert!(stages.contains(&"envelope"));
    assert!(stages.contains(&"narrative"));
    assert!(stages.contains(&"betas"));
    assert!(stages.contains(&"attribution"));
    assert_eq!(stages.last().copied(), Some("done"));

    let done = events.last().unwrap();
    assert!(done["result"]["cache_key"].as_str().is_some());
    assert_eq!(
        done["result"]["reproducibility"]["nami_engine_version"],
        NAMI_ENGINE_VERSION
    );
}

// ---------------------------------------------------------------------------
// 6. Run cap & budget exhaustion -> 429 with X-Error-Code
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_cap_and_budget_exhausted_return_coded_429() {
    // Run cap = 0 -> 429 X-Error-Code: run_cap
    let cfg_cap = Config {
        daily_llm_run_cap: 0,
        ..Config::default()
    };
    let h_cap = TestHarness::with_custom(
        cfg_cap,
        Some("test-passcode".into()),
        true,
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
    );
    let run_body = json!({
        "scenario_text": "Run cap rejection check scenario",
        "portfolio_key": "us_tech_growth"
    });
    let r = h_cap.post_json("/api/scenarios/run", &run_body, None).await;
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.headers().get(ERROR_CODE_HEADER).unwrap(), "run_cap");

    let r_stream = h_cap
        .post_json("/api/scenarios/run-stream", &run_body, None)
        .await;
    assert_eq!(r_stream.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        r_stream.headers().get(ERROR_CODE_HEADER).unwrap(),
        "run_cap"
    );

    // Exhausted daily cost cap -> 429 budget_exhausted on /run, SSE error on /run-stream
    let cfg_budget = Config {
        daily_llm_cost_cap_usd: 0.001,
        ..Config::default()
    };
    let h_budget = TestHarness::with_custom(
        cfg_budget,
        Some("test-passcode".into()),
        true,
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
    );
    let b = h_budget
        .post_json("/api/scenarios/run", &run_body, None)
        .await;
    assert_eq!(b.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        b.headers().get(ERROR_CODE_HEADER).unwrap(),
        "budget_exhausted"
    );

    let b_stream = h_budget
        .post_json("/api/scenarios/run-stream", &run_body, None)
        .await;
    assert_eq!(b_stream.status(), StatusCode::OK);
    let evs = parse_sse_events(&read_text(b_stream).await);
    let err = evs.iter().find(|e| e["stage"] == "error").unwrap();
    assert_eq!(err["code"], "budget_exhausted");
}

// ---------------------------------------------------------------------------
// 7. Adjust shocks & stream: manual, rerun_required 422, expired 410, outage 503
// ---------------------------------------------------------------------------

#[tokio::test]
async fn adjust_shocks_and_stream_cover_full_error_ladder_and_success() {
    let h = TestHarness::new();
    let cookie = h.unlock_admin_cookie().await;

    // Visitor forbidden -> 403
    let v = h
        .post_json(
            "/api/scenarios/adjust-shocks",
            &json!({"cache_key": "k", "overrides": {"SPY": -0.10}}),
            None,
        )
        .await;
    assert_eq!(v.status(), StatusCode::FORBIDDEN);

    // XOR violation -> 400
    let xor_both = h
        .post_json(
            "/api/scenarios/adjust-shocks",
            &json!({"cache_key": "k", "overrides": {"SPY": -0.10}, "adjustment_text": "more"}),
            Some(&cookie),
        )
        .await;
    assert_eq!(xor_both.status(), StatusCode::BAD_REQUEST);

    let xor_neither = h
        .post_json(
            "/api/scenarios/adjust-shocks",
            &json!({"cache_key": "k"}),
            Some(&cookie),
        )
        .await;
    assert_eq!(xor_neither.status(), StatusCode::BAD_REQUEST);

    // Expired / missing cache key -> 410
    let expired = h
        .post_json(
            "/api/scenarios/adjust-shocks",
            &json!({"cache_key": "nonexistent-key", "overrides": {"SPY": -0.10}}),
            Some(&cookie),
        )
        .await;
    assert_eq!(expired.status(), StatusCode::GONE);

    // First run a scenario so we have a valid canonical cache key
    let run_resp = h
        .post_json(
            "/api/scenarios/run",
            &json!({"scenario_text": "Base scenario for adjustment testing", "portfolio_key": "us_tech_growth"}),
            Some(&cookie),
        )
        .await;
    assert_eq!(run_resp.status(), StatusCode::OK);
    let cache_key = read_json(run_resp).await["cache_key"]
        .as_str()
        .unwrap()
        .to_string();

    // Manual override -> 200, reproducibility is null, adjustment_history has 1 entry
    let manual = h
        .post_json(
            "/api/scenarios/adjust-shocks",
            &json!({
                "cache_key": cache_key,
                "overrides": {"SPY": -0.18, "XLK": -0.20, "VIX": 0.50}
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(manual.status(), StatusCode::OK);
    let manual_json = read_json(manual).await;
    assert_eq!(manual_json["cache_key"], cache_key);
    assert!(manual_json["reproducibility"].is_null());
    assert_eq!(
        manual_json["result"]["adjustment_history"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Local prompt adjustment -> 200 with prompt kind in adjustment_history
    let prompt_ok = h
        .post_json(
            "/api/scenarios/adjust-shocks",
            &json!({"cache_key": cache_key, "adjustment_text": "deepen SPY shock to -18%"}),
            Some(&cookie),
        )
        .await;
    assert_eq!(prompt_ok.status(), StatusCode::OK);
    let prompt_json = read_json(prompt_ok).await;
    assert_eq!(
        prompt_json["result"]["adjustment_history"][0]["kind"],
        "prompt"
    );

    // Stream variant with manual override -> 200 SSE stage "adjust" -> "done"
    let manual_stream = h
        .post_json(
            "/api/scenarios/adjust-shocks-stream",
            &json!({
                "cache_key": cache_key,
                "overrides": {"SPY": -0.18, "XLK": -0.20, "VIX": 0.50}
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(manual_stream.status(), StatusCode::OK);
    let manual_evs = parse_sse_events(&read_text(manual_stream).await);
    assert_eq!(manual_evs[0]["stage"], "adjust");
    assert_eq!(manual_evs.last().unwrap()["stage"], "done");
    assert!(manual_evs.last().unwrap()["result"]["reproducibility"].is_null());

    // Prompt edit returning rerun_required -> 422 X-Error-Code: rerun_required
    h.gemini.rerun_required_adjust.store(true, Ordering::SeqCst);
    let rerun = h
        .post_json(
            "/api/scenarios/adjust-shocks",
            &json!({"cache_key": cache_key, "adjustment_text": "add sovereign default"}),
            Some(&cookie),
        )
        .await;
    assert_eq!(rerun.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        rerun.headers().get(ERROR_CODE_HEADER).unwrap(),
        "rerun_required"
    );

    // Stream variant emits in-band SSE error with code: "rerun_required"
    let rerun_stream = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/scenarios/adjust-shocks-stream")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, &cookie)
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(Body::from(
                    json!({"cache_key": cache_key, "adjustment_text": "add sovereign default"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(rerun_stream.status(), StatusCode::OK);
    assert!(rerun_stream.headers().get(CONTENT_ENCODING).is_none());
    let stream_text = read_text(rerun_stream).await;
    assert!(stream_text.starts_with(": connected\n\n"));
    let evs = parse_sse_events(&stream_text);
    assert_eq!(evs[0]["stage"], "adjust");
    assert_eq!(evs.last().unwrap()["code"], "rerun_required");

    // Cache backend outage -> 503 X-Error-Code: unavailable (NOT 410 or 422!)
    h.scenario_cache.fail_reads.store(true, Ordering::SeqCst);
    let cache_down = h
        .post_json(
            "/api/scenarios/adjust-shocks",
            &json!({"cache_key": cache_key, "overrides": {"SPY": -0.18, "XLK": -0.20, "VIX": 0.50}}),
            Some(&cookie),
        )
        .await;
    assert_eq!(cache_down.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        cache_down.headers().get(ERROR_CODE_HEADER).unwrap(),
        "unavailable"
    );
}

// ---------------------------------------------------------------------------
// 8. Decompose & decompose-stream + mid-compute budget exhaustion -> 429
// ---------------------------------------------------------------------------

#[tokio::test]
async fn decompose_stream_subsets_and_mid_compute_budget_429() {
    let h = TestHarness::new();
    let cookie = h.unlock_admin_cookie().await;

    let run_resp = h
        .post_json(
            "/api/scenarios/run",
            &json!({"scenario_text": "Rates spike and tariff supply shock compress tech", "portfolio_key": "us_tech_growth"}),
            Some(&cookie),
        )
        .await;
    assert_eq!(run_resp.status(), StatusCode::OK);
    let source_result = read_json(run_resp).await["result"].clone();

    // Visitor rejected -> 403
    let v = h
        .post_json(
            "/api/scenarios/decompose",
            &json!({"result": source_result}),
            None,
        )
        .await;
    assert_eq!(v.status(), StatusCode::FORBIDDEN);

    // Admin /decompose -> 200 with narrative_shapley, cache_key=null, reproducibility=null
    let dec = h
        .post_json(
            "/api/scenarios/decompose",
            &json!({"result": source_result}),
            Some(&cookie),
        )
        .await;
    assert_eq!(dec.status(), StatusCode::OK);
    let dec_json = read_json(dec).await;
    assert!(dec_json["cache_key"].is_null());
    assert!(dec_json["reproducibility"].is_null());
    assert_eq!(
        dec_json["result"]["narrative_shapley"]["n_subsets_evaluated"],
        4
    );

    // Admin /decompose-stream -> SSE subset progress frames + done + gzip bypass
    let dec_stream = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/scenarios/decompose-stream")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, &cookie)
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(Body::from(json!({"result": source_result}).to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(dec_stream.status(), StatusCode::OK);
    assert!(dec_stream.headers().get(CONTENT_ENCODING).is_none());
    let text = read_text(dec_stream).await;
    assert!(text.starts_with(": connected\n\n"));
    let evs = parse_sse_events(&text);
    let subset_evs: Vec<&Value> = evs.iter().filter(|e| e["stage"] == "subset").collect();
    assert_eq!(subset_evs.len(), 3);
    assert_eq!(subset_evs.last().unwrap()["done"], 3);
    assert_eq!(subset_evs.last().unwrap()["total"], 3);
    assert_eq!(evs.last().unwrap()["stage"], "done");

    // Mid-compute budget cap hit during 2^N subset calls -> 429 X-Error-Code: budget_exhausted
    let cfg_mid = Config {
        // Allow 1 call (decomposition), then trip budget cap on subset calls!
        daily_llm_cost_cap_usd: 0.05,
        ..Config::default()
    };
    let h_mid = TestHarness::with_custom(
        cfg_mid,
        Some("test-passcode".into()),
        true,
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
    );
    *h_mid.gemini.tokens_per_call.lock().unwrap() = (10_000, 5_000);
    let mid_cookie = h_mid.unlock_admin_cookie().await;
    let mid_resp = h_mid
        .post_json(
            "/api/scenarios/decompose",
            &json!({"result": source_result}),
            Some(&mid_cookie),
        )
        .await;
    assert_eq!(mid_resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        mid_resp.headers().get(ERROR_CODE_HEADER).unwrap(),
        "budget_exhausted"
    );
}

// ---------------------------------------------------------------------------
// 9. Free engine: profile(-stream), events-replay(-stream), stress-pack(-stream), complete-shocks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn free_engine_endpoints_and_complete_shocks_with_tensioned_shocks() {
    let h = TestHarness::new();

    // Visitor custom holdings rejected on profile, events-replay, stress-pack, complete-shocks,
    // and complete-horizon-path -> 403 (free/visitor mode is strictly sample books only).
    for (path, payload) in [
        (
            "/api/portfolios/profile",
            json!({"portfolio_holdings": {"AAPL": 1.0}}),
        ),
        (
            "/api/portfolios/profile-stream",
            json!({"portfolio_holdings": {"AAPL": 1.0}}),
        ),
        (
            "/api/portfolios/events-replay",
            json!({"portfolio_holdings": {"AAPL": 1.0}}),
        ),
        (
            "/api/portfolios/events-replay-stream",
            json!({"portfolio_holdings": {"AAPL": 1.0}}),
        ),
        (
            "/api/portfolios/stress-pack",
            json!({"portfolio_holdings": {"AAPL": 0.6, "MSFT": 0.4}}),
        ),
        (
            "/api/portfolios/stress-pack-stream",
            json!({"portfolio_holdings": {"AAPL": 0.6, "MSFT": 0.4}}),
        ),
        (
            "/api/factors/complete-shocks",
            json!({"anchors": {"SPY": -0.10}, "portfolio_holdings": {"AAPL": 1.0}}),
        ),
        (
            "/api/factors/complete-horizon-path",
            json!({
                "portfolio_holdings": {"AAPL": 1.0},
                "checkpoints": [{"label": "1M", "horizon_weeks": 4.0, "macro_anchors": {"TNX": 0.005}}]
            }),
        ),
    ] {
        let r = h.post_json(path, &payload, None).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "path={path}");
    }

    // Visitor sample book succeeds on profile & profile-stream
    let prof = h
        .post_json(
            "/api/portfolios/profile",
            &json!({"portfolio_key": "us_tech_growth"}),
            None,
        )
        .await;
    assert_eq!(prof.status(), StatusCode::OK);
    assert_eq!(read_json(prof).await["n_factors"], 28);

    let prof_s = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/portfolios/profile-stream")
                .header(CONTENT_TYPE, "application/json")
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(Body::from(r#"{"portfolio_key":"us_tech_growth"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(prof_s.status(), StatusCode::OK);
    assert!(prof_s.headers().get(CONTENT_ENCODING).is_none());
    let prof_evs = parse_sse_events(&read_text(prof_s).await);
    assert_eq!(prof_evs[0]["stage"], "market");
    assert_eq!(prof_evs.last().unwrap()["stage"], "done");

    // Visitor sample book succeeds on events-replay & events-replay-stream
    let rep = h
        .post_json(
            "/api/portfolios/events-replay",
            &json!({"portfolio_key": "us_tech_growth"}),
            None,
        )
        .await;
    assert_eq!(rep.status(), StatusCode::OK);
    assert_eq!(
        read_json(rep).await["per_event"].as_array().unwrap().len(),
        31
    );

    let rep_s = h
        .post_json(
            "/api/portfolios/events-replay-stream",
            &json!({"portfolio_key": "us_tech_growth"}),
            None,
        )
        .await;
    assert_eq!(rep_s.status(), StatusCode::OK);
    let rep_evs = parse_sse_events(&read_text(rep_s).await);
    assert_eq!(rep_evs.last().unwrap()["stage"], "done");

    // Stress pack: visitors can score curated sample books (default `{}` -> msci_world);
    // custom holdings require admin mode.
    let admin_cookie = h.unlock_admin_cookie().await;
    let custom_sp = h
        .post_json(
            "/api/portfolios/stress-pack",
            &json!({
                "portfolio_name": "Admin Custom Book",
                "portfolio_holdings": {"AAPL": 0.6, "MSFT": 0.4}
            }),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(custom_sp.status(), StatusCode::OK);
    let sp_json = read_json(custom_sp).await;
    assert_eq!(sp_json["portfolio_name"], "Admin Custom Book");
    assert_eq!(sp_json["scenarios"].as_array().unwrap().len(), 9);

    let default_sp = h
        .post_json("/api/portfolios/stress-pack", &json!({}), None)
        .await;
    assert_eq!(default_sp.status(), StatusCode::OK);
    assert!(read_json(default_sp).await["portfolio_name"]
        .as_str()
        .unwrap()
        .contains("MSCI World"));

    let sp_stream = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/portfolios/stress-pack-stream")
                .header(CONTENT_TYPE, "application/json")
                .header(header::ACCEPT_ENCODING, "gzip")
                .header(COOKIE, &admin_cookie)
                .body(Body::from(
                    r#"{"portfolio_holdings":{"AAPL":0.5,"MSFT":0.5}}"#,
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(sp_stream.status(), StatusCode::OK);
    assert!(sp_stream.headers().get(CONTENT_ENCODING).is_none());
    let sp_evs = parse_sse_events(&read_text(sp_stream).await);
    assert_eq!(sp_evs.last().unwrap()["stage"], "done");
    assert_eq!(
        sp_evs.last().unwrap()["result"]["scenarios"]
            .as_array()
            .unwrap()
            .len(),
        9
    );

    // POST /api/factors/complete-shocks with opposing highly-correlated anchors -> Phase 54 tensioned_shocks!
    let comp = h
        .post_json(
            "/api/factors/complete-shocks",
            &json!({
                "anchors": {"SPY": -0.15, "XLK": 0.15},
                "horizon_weeks": 4.0,
                "portfolio_key": "us_tech_growth"
            }),
            None,
        )
        .await;
    assert_eq!(comp.status(), StatusCode::OK);
    let comp_json = read_json(comp).await;
    assert_eq!(comp_json["completed_shocks"].as_object().unwrap().len(), 28);
    assert!(comp_json["anchored_pnl"].is_number());
    assert!(comp_json["completed_pnl"].is_number());
    assert!(comp_json["student_t_tail_prob"].is_number());
    assert_eq!(comp_json["tail_model"], "student_t_5");
    assert!(
        !comp_json["tensioned_shocks"].as_array().unwrap().is_empty(),
        "expected non-empty Phase 54 tensioned_shocks for opposing SPY/XLK anchors"
    );

    // Phase 58: backdated `as_of_date` is accepted and honored by `/api/factors/complete-shocks`
    let comp_hist = h
        .post_json(
            "/api/factors/complete-shocks",
            &json!({
                "anchors": {"SPY": -0.10},
                "horizon_weeks": 4.0,
                "as_of_date": "2024-08-05",
                "portfolio_key": "us_tech_growth"
            }),
            None,
        )
        .await;
    assert_eq!(comp_hist.status(), StatusCode::OK);
    let comp_hist_json = read_json(comp_hist).await;
    assert_eq!(
        comp_hist_json["completed_shocks"]
            .as_object()
            .unwrap()
            .len(),
        28
    );
    assert_eq!(comp_hist_json["tail_model"], "student_t_5");
}

// ---------------------------------------------------------------------------
// 10. Saved scenarios, shared snapshots, portfolios, snapshots, audit, export, purge
// ---------------------------------------------------------------------------

#[tokio::test]
async fn saved_analytics_shared_snapshots_portfolios_audit_export_purge_and_outage() {
    let h = TestHarness::new();
    let cookie = h.unlock_admin_cookie().await;

    // Generate a real run payload to save/share
    let run_resp = h
        .post_json(
            "/api/scenarios/run",
            &json!({"sample_scenario_key": "china_tariffs", "portfolio_key": "us_tech_growth"}),
            Some(&cookie),
        )
        .await;
    assert_eq!(run_resp.status(), StatusCode::OK);
    let run_json = read_json(run_resp).await;

    // Visitor blocked on admin saved endpoints
    assert_eq!(
        h.get("/api/saved-scenarios", None).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.get("/api/portfolios", None).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.get("/api/audit", None).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.get("/api/export", None).await.status(),
        StatusCode::FORBIDDEN
    );

    // Save scenario
    let saved_resp = h
        .post_json(
            "/api/saved-scenarios",
            &json!({
                "name": "Tariff Stress Q3!",
                "tags": ["tariffs", "tech"],
                "notes": "Board deck",
                "owner_label": "risk-team",
                "result": run_json["result"],
                "analog_events_snapshot": run_json["analog_events"],
                "reproducibility": run_json["reproducibility"]
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(saved_resp.status(), StatusCode::OK);
    let saved_json = read_json(saved_resp).await;
    let scenario_id = saved_json["id"].as_str().unwrap().to_string();

    // List with tag filter + bad limit -> 400
    let list_filtered = h
        .get("/api/saved-scenarios?tag=tariffs&limit=10", Some(&cookie))
        .await;
    assert_eq!(list_filtered.status(), StatusCode::OK);
    assert_eq!(read_json(list_filtered).await.as_array().unwrap().len(), 1);

    assert_eq!(
        h.get("/api/saved-scenarios?limit=0", Some(&cookie))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );

    // Read by ID & download JSON attachment
    let got = h
        .get(
            &format!("/api/saved-scenarios/{scenario_id}"),
            Some(&cookie),
        )
        .await;
    assert_eq!(got.status(), StatusCode::OK);
    assert_eq!(read_json(got).await["name"], "Tariff Stress Q3!");

    let dl = h
        .get(
            &format!("/api/saved-scenarios/{scenario_id}/json"),
            Some(&cookie),
        )
        .await;
    assert_eq!(dl.status(), StatusCode::OK);
    let disp = dl
        .headers()
        .get(CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(disp.contains(&format!(
        "nami-scenario-Tariff_Stress_Q3_-{scenario_id}.json"
    )));

    // Shared snapshot: admin-only create, public read, expired/missing -> 404
    let share_payload = json!({
        "name": "Shared Tariff View",
        "result": run_json["result"],
        "analog_events_snapshot": run_json["analog_events"],
        "reproducibility": run_json["reproducibility"]
    });
    assert_eq!(
        h.post_json("/api/shared-snapshots", &share_payload, None)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let share_created = h
        .post_json("/api/shared-snapshots", &share_payload, Some(&cookie))
        .await;
    assert_eq!(share_created.status(), StatusCode::OK);
    let share_json = read_json(share_created).await;
    let share_id = share_json["share_id"].as_str().unwrap().to_string();
    assert!(share_id.len() >= 20);

    // Public visitor read succeeds with DISCLAIMER_SHORT
    let public_share = h
        .get(&format!("/api/shared-snapshots/{share_id}"), None)
        .await;
    assert_eq!(public_share.status(), StatusCode::OK);
    assert_eq!(
        read_json(public_share).await["disclaimer"],
        DISCLAIMER_SHORT
    );

    // Missing or overly long share_id -> 404
    assert_eq!(
        h.get("/api/shared-snapshots/no-such-id", None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.get(&format!("/api/shared-snapshots/{}", "a".repeat(65)), None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    // Expired share snapshot -> 404
    let expired_share = SharedSnapshotRecord {
        share_id: "expired_share_1".to_string(),
        name: "Expired".to_string(),
        created_at: Utc::now() - ChronoDuration::days(40),
        expires_at: Utc::now() - ChronoDuration::days(1),
        disclaimer: DISCLAIMER_SHORT.to_string(),
        result: serde_json::from_value(run_json["result"].clone()).unwrap(),
        analog_events_snapshot: serde_json::from_value(run_json["analog_events"].clone()).unwrap(),
        reproducibility: serde_json::from_value(run_json["reproducibility"].clone()).unwrap(),
    };
    h.store.save_shared_snapshot(&expired_share).await.unwrap();
    assert_eq!(
        h.get("/api/shared-snapshots/expired_share_1", None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    // Portfolios & snapshots
    let pf_resp = h
        .post_json(
            "/api/portfolios",
            &json!({"name": "Core Book", "description": "Primary equities"}),
            Some(&cookie),
        )
        .await;
    assert_eq!(pf_resp.status(), StatusCode::OK);
    let pid = read_json(pf_resp).await["id"].as_str().unwrap().to_string();

    assert_eq!(
        read_json(h.get("/api/portfolios", Some(&cookie)).await)
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Future snapshot date -> 422; invalid holdings -> 400; unknown portfolio -> 404
    let future = (latest_market_date() + ChronoDuration::days(3))
        .format("%Y-%m-%d")
        .to_string();
    assert_eq!(
        h.post_json(
            &format!("/api/portfolios/{pid}/snapshots"),
            &json!({"as_of_date": future, "holdings": {"AAPL": 1.0}}),
            Some(&cookie),
        )
        .await
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        h.post_json(
            &format!("/api/portfolios/{pid}/snapshots"),
            &json!({"as_of_date": "2026-01-15", "holdings": {"AAPL": 0.3}}),
            Some(&cookie),
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        h.post_json(
            "/api/portfolios/missing-pf/snapshots",
            &json!({"as_of_date": "2026-01-15", "holdings": {"AAPL": 1.0}}),
            Some(&cookie),
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    let snap_resp = h
        .post_json(
            &format!("/api/portfolios/{pid}/snapshots"),
            &json!({"as_of_date": "2026-01-15", "holdings": {"aapl": 60.0, "msft": 40.0}}),
            Some(&cookie),
        )
        .await;
    assert_eq!(snap_resp.status(), StatusCode::OK);
    let sid = read_json(snap_resp).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let snaps = h
        .get(&format!("/api/portfolios/{pid}/snapshots"), Some(&cookie))
        .await;
    assert_eq!(snaps.status(), StatusCode::OK);
    assert_eq!(read_json(snaps).await.as_array().unwrap().len(), 1);

    let single_snap = h
        .get(
            &format!("/api/portfolios/{pid}/snapshots/{sid}"),
            Some(&cookie),
        )
        .await;
    assert_eq!(single_snap.status(), StatusCode::OK);
    assert_eq!(read_json(single_snap).await["holdings"]["AAPL"], 0.6);

    // Export all
    let exp = h.get("/api/export", Some(&cookie)).await;
    assert_eq!(exp.status(), StatusCode::OK);
    assert_eq!(
        exp.headers().get(CONTENT_DISPOSITION).unwrap(),
        "attachment; filename=\"nami-export.json\""
    );
    let exp_json = read_json(exp).await;
    assert_eq!(exp_json["scenarios"].as_array().unwrap().len(), 1);
    assert_eq!(exp_json["portfolios"].as_array().unwrap().len(), 1);

    // Delete scenario -> 204, then GET -> 404
    let del = h
        .delete(
            &format!("/api/saved-scenarios/{scenario_id}"),
            Some(&cookie),
        )
        .await;
    assert_eq!(del.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        h.get(
            &format!("/api/saved-scenarios/{scenario_id}"),
            Some(&cookie)
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    // Purge confirm guard -> 400; DELETE -> purges data, preserves audit & logs admin.purge
    assert_eq!(
        h.post_json("/api/admin/purge", &json!({"confirm": "NO"}), Some(&cookie))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let purged = h
        .post_json(
            "/api/admin/purge",
            &json!({"confirm": "DELETE"}),
            Some(&cookie),
        )
        .await;
    assert_eq!(purged.status(), StatusCode::OK);
    let purged_json = read_json(purged).await;
    assert_eq!(purged_json["portfolios"], 1);
    assert_eq!(purged_json["snapshots"], 1);

    // Audit trail survives purge and includes admin.purge
    let audit = h.get("/api/audit?limit=50", Some(&cookie)).await;
    assert_eq!(audit.status(), StatusCode::OK);
    let actions: Vec<String> = read_json(audit)
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap().to_string())
        .collect();
    assert!(actions.contains(&"auth.unlock".to_string()));
    assert!(actions.contains(&"scenario.save".to_string()));
    assert!(actions.contains(&"scenario.delete".to_string()));
    assert!(actions.contains(&"share.create".to_string()));
    assert!(actions.contains(&"portfolio.create".to_string()));
    assert!(actions.contains(&"snapshot.create".to_string()));
    assert!(actions.contains(&"admin.purge".to_string()));

    // Store outage surfaces as coded 503 unavailable with real cause
    h.store.fail_all.store(true, Ordering::SeqCst);
    let down = h.get("/api/portfolios", Some(&cookie)).await;
    assert_eq!(down.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        down.headers().get(ERROR_CODE_HEADER).unwrap(),
        "unavailable"
    );
    assert!(read_json(down).await["detail"]
        .as_str()
        .unwrap()
        .contains("Saved-analytics store unavailable:"));
}

// ---------------------------------------------------------------------------
// 11. Status, usage, and metrics (admin gating, degradation, zero ip_hash leak)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn status_usage_and_metrics_gating_and_independent_degradation() {
    let entries = vec![
        LogEntry {
            day: today_key(),
            path: "/api/scenarios/run".to_string(),
            route: Some("/api/scenarios/run".to_string()),
            status: 200,
            error_class: None,
            latency_ms: 45.2,
            ip_hash: "deadbeefcafebabe".to_string(),
            access_mode: Some("visitor".to_string()),
            scenario_key: Some("china_tariffs".to_string()),
            portfolio_key: Some("us_tech_growth".to_string()),
            interest_feature: None,
            cache_hit: Some(true),
            synthetic: false,
        },
        LogEntry {
            day: today_key(),
            path: "/api/interest".to_string(),
            route: Some("/api/interest".to_string()),
            status: 200,
            error_class: None,
            latency_ms: 1.2,
            ip_hash: "deadbeefcafebabe".to_string(),
            access_mode: Some("visitor".to_string()),
            scenario_key: None,
            portfolio_key: None,
            interest_feature: Some("portfolio_optimizer".to_string()),
            cache_hit: None,
            synthetic: false,
        },
        LogEntry {
            day: today_key(),
            path: "/api/health".to_string(),
            route: Some("/api/health".to_string()),
            status: 200,
            error_class: None,
            latency_ms: 1.5,
            ip_hash: "1122334455667788".to_string(),
            access_mode: None,
            scenario_key: None,
            portfolio_key: None,
            interest_feature: None,
            cache_hit: None,
            synthetic: true,
        },
    ];
    let entries_clone = entries.clone();
    let h = TestHarness::with_custom(
        Config::default(),
        Some("test-passcode".into()),
        true,
        Arc::new(move |_days| {
            let out = entries_clone.clone();
            Box::pin(async move { Ok(out) })
        }),
    );
    let day = today_key();
    h.store
        .settle_budget(&day, 0.0, 1.23456, 5000, 2500)
        .await
        .unwrap();
    h.store.increment_daily_run(&day).await.unwrap();
    let cookie = h.unlock_admin_cookie().await;

    // GET /api/status hides cost for visitor, shows cost for admin, curated_factors=null
    let st_vis = read_json(h.get("/api/status", None).await).await;
    assert_eq!(st_vis["ready"], true);
    assert!(st_vis["est_cost_today_usd"].is_null());
    assert!(st_vis["curated_factors"].is_null());
    assert_eq!(st_vis["runs_today"], 1);

    let st_adm = read_json(h.get("/api/status", Some(&cookie)).await).await;
    assert!((st_adm["est_cost_today_usd"].as_f64().unwrap() - 1.23456).abs() < 1e-9);

    // GET /api/status stays 200 with ready=false when store fails
    h.store.fail_all.store(true, Ordering::SeqCst);
    let st_down = h.get("/api/status", None).await;
    assert_eq!(st_down.status(), StatusCode::OK);
    assert_eq!(read_json(st_down).await["ready"], false);
    h.store.fail_all.store(false, Ordering::SeqCst);

    // GET /api/usage: visitor 403, admin 200
    assert_eq!(
        h.get("/api/usage", None).await.status(),
        StatusCode::FORBIDDEN
    );
    let usage = read_json(h.get("/api/usage", Some(&cookie)).await).await;
    assert_eq!(usage["runs"], 1);
    assert_eq!(usage["calls"], 1);
    assert_eq!(usage["tokens_in"], 5000);

    // GET /api/metrics: visitor 403, admin 200, clamps days=99 -> 30, never leaks ip_hash
    assert_eq!(
        h.get("/api/metrics", None).await.status(),
        StatusCode::FORBIDDEN
    );
    let met_resp = h.get("/api/metrics?days=99", Some(&cookie)).await;
    assert_eq!(met_resp.status(), StatusCode::OK);
    let met_text = read_text(met_resp).await;
    assert!(!met_text.contains("deadbeefcafebabe"));
    assert!(!met_text.contains("1122334455667788"));
    let met_json: Value = serde_json::from_str(&met_text).unwrap();
    assert_eq!(met_json["days"], 30);
    assert_eq!(met_json["logs_available"], true);
    assert_eq!(met_json["synthetic_excluded"], 1);
    assert_eq!(met_json["totals"]["runs"], 1);
    assert_eq!(met_json["totals"]["interest_unique_visitors"], 1);
    assert_eq!(met_json["totals"]["interest_total_clicks"], 1);
    assert_eq!(
        met_json["interest_signals"][0]["feature"],
        "portfolio_optimizer"
    );
    assert_eq!(met_json["interest_signals"][0]["unique_visitors"], 1);
    assert_eq!(met_json["interest_signals"][0]["clicks"], 1);
    assert_eq!(met_json["cost_daily"].as_array().unwrap().len(), 30);

    // POST /api/interest: accepts allowlisted enum, rejects extra PII fields & oversized bodies
    let ok_interest = h
        .post_json(
            "/api/interest",
            &json!({ "feature": "self_host_repo" }),
            None,
        )
        .await;
    assert_eq!(ok_interest.status(), StatusCode::OK);
    assert_eq!(
        ok_interest
            .headers()
            .get(http::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(read_json(ok_interest).await, json!({ "recorded": true }));

    let pii_rejected = h
        .post_json(
            "/api/interest",
            &json!({ "feature": "custom_portfolios", "email": "user@example.com" }),
            None,
        )
        .await;
    assert_eq!(pii_rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let unknown_feature = h
        .post_json(
            "/api/interest",
            &json!({ "feature": "free_text_reason" }),
            None,
        )
        .await;
    assert_eq!(unknown_feature.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let oversized = h
        .post_json(
            "/api/interest",
            &json!({ "feature": "x".repeat(2048) }),
            None,
        )
        .await;
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // Cross-site Origin on POST /api/interest is blocked by api_csrf_middleware
    let csrf_req = Request::builder()
        .method(Method::POST)
        .uri("/api/interest")
        .header(http::header::HOST, "nami.example")
        .header(http::header::ORIGIN, "https://evil.example")
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"feature":"mcp_integration"}"#))
        .unwrap();
    assert_eq!(h.send(csrf_req).await.status(), StatusCode::FORBIDDEN);

    // Independent log degradation: Cloud Logging error sets logs_available=false, truncates error <= 300 chars, cost still populated
    let long_err = format!("Missing roles/logging.viewer: {}", "x".repeat(400));
    let h_deg = TestHarness::with_custom(
        Config::default(),
        Some("test-passcode".into()),
        true,
        Arc::new(move |_| {
            let msg = long_err.clone();
            Box::pin(async move { Err(NamiError::Forbidden(msg)) })
        }),
    );
    h_deg
        .store
        .settle_budget(&day, 0.0, 2.5, 1000, 500)
        .await
        .unwrap();
    let deg_cookie = h_deg.unlock_admin_cookie().await;
    let deg_resp = h_deg.get("/api/metrics?days=7", Some(&deg_cookie)).await;
    assert_eq!(deg_resp.status(), StatusCode::OK);
    let deg_json = read_json(deg_resp).await;
    assert_eq!(deg_json["logs_available"], false);
    let err_str = deg_json["logs_error"].as_str().unwrap();
    assert_eq!(err_str.chars().count(), 300);
    assert_eq!(
        deg_json["cost_daily"].as_array().unwrap().last().unwrap()["spent_usd"],
        2.5
    );
}

// ---------------------------------------------------------------------------
// 12. Rate limiter 429 X-Error-Code: rate_limited & SPA fallback / compression
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rate_limiter_enforces_coded_429_and_spa_fallback_serves_assets_and_404s() {
    let cfg = Config {
        rate_limit_llm: "2/minute".to_string(),
        ..Config::default()
    };
    let h = TestHarness::with_custom(
        cfg,
        Some("test-passcode".into()),
        false,
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
    );

    let payload = json!({"anchors": {"SPY": -0.05}, "horizon_weeks": 4.0});
    for i in 0..2 {
        let r = h
            .send(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/factors/complete-shocks")
                    .header(CONTENT_TYPE, "application/json")
                    .header("x-forwarded-for", "9.9.9.9")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK, "call {i} should pass");
    }

    let throttled = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/factors/complete-shocks")
                .header(CONTENT_TYPE, "application/json")
                .header("x-forwarded-for", "9.9.9.9")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        throttled.headers().get(ERROR_CODE_HEADER).unwrap(),
        "rate_limited"
    );

    // POST /api/interest uses its own 30/minute bucket (does not collide with llm_limiter)
    let interest_body = json!({ "feature": "multi_horizon" }).to_string();
    for i in 0..30 {
        let r = h
            .send(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/interest")
                    .header(CONTENT_TYPE, "application/json")
                    .header("x-forwarded-for", "9.9.9.9")
                    .body(Body::from(interest_body.clone()))
                    .unwrap(),
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK, "interest call {i} should pass");
    }
    let interest_throttled = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/interest")
                .header(CONTENT_TYPE, "application/json")
                .header("x-forwarded-for", "9.9.9.9")
                .body(Body::from(interest_body))
                .unwrap(),
        )
        .await;
    assert_eq!(interest_throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        interest_throttled.headers().get(ERROR_CODE_HEADER).unwrap(),
        "rate_limited"
    );

    // Different IP is unaffected
    let other_ip = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/factors/complete-shocks")
                .header(CONTENT_TYPE, "application/json")
                .header("x-forwarded-for", "8.8.4.4")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(other_ip.status(), StatusCode::OK);

    // Unknown /api/* returns honest JSON 404
    let unknown_api = h.get("/api/unknown-route", None).await;
    assert_eq!(unknown_api.status(), StatusCode::NOT_FOUND);
    assert_eq!(read_json(unknown_api).await, json!({"detail": "Not found"}));

    // HEAD / returns 200 with no-cache and empty body
    let head_root = h
        .send(
            Request::builder()
                .method(Method::HEAD)
                .uri("/")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(head_root.status(), StatusCode::OK);
    assert_eq!(head_root.headers().get(CACHE_CONTROL).unwrap(), "no-cache");
    assert!(to_bytes(head_root.into_body(), 1024)
        .await
        .unwrap()
        .is_empty());

    // Large static asset gets gzipped and immutable Cache-Control
    let asset = h
        .send(
            Request::builder()
                .method(Method::GET)
                .uri("/assets/app.123.js")
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(
        asset.headers().get(CACHE_CONTROL).unwrap(),
        "public, max-age=31536000, immutable"
    );
    assert_eq!(asset.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
}

#[tokio::test]
async fn status_surfaces_curated_factor_store_health() {
    use indexmap::IndexMap;
    use nami_core::calendar::latest_market_date;
    use nami_core::curated::{
        CuratedManifest, CuratedQaReport, CuratedSnapshotBundle, CURATED_SCHEMA_VERSION,
    };
    use nami_core::events::events_version;
    use nami_core::matrix::{CovarianceMatrix, EventReturnsMatrix};
    use nami_core::traits::CuratedFactorStore;
    use nami_core::universe::factor_universe_version;
    use nami_core::MARKET_CACHE_VERSION;
    use nami_data::InMemoryCuratedFactorStore;

    // 1. No curated store attached -> null
    let h_none = TestHarness::new();
    let r0 = h_none.get("/api/status", None).await;
    assert_eq!(r0.status(), StatusCode::OK);
    let body0 = read_json(r0).await;
    assert!(body0["curated_factors"].is_null());

    // 2. Empty store attached -> unavailable
    let curated = Arc::new(InMemoryCuratedFactorStore::new());
    let h = TestHarness::with_custom_and_curated(
        Config::default(),
        Some("test-passcode".to_string()),
        true,
        Arc::new(|_days| Box::pin(async { Ok(Vec::new()) })),
        Some(curated.clone() as Arc<dyn CuratedFactorStore>),
    );
    let r1 = h.get("/api/status", None).await;
    assert_eq!(r1.status(), StatusCode::OK);
    let body1 = read_json(r1).await;
    assert_eq!(body1["curated_factors"]["status"], "unavailable");

    // 3. Published fresh snapshot -> active with full Phase 55 metadata
    let today = latest_market_date();
    let manifest = CuratedManifest {
        schema_version: CURATED_SCHEMA_VERSION.to_string(),
        as_of_date: today.format("%Y-%m-%d").to_string(),
        generated_at: "2026-12-10T21:15:29Z".to_string(),
        published: false,
        lookback_weeks: 156,
        factor_count: 28,
        event_count: 31,
        fred_series_count: 6,
        fred_as_of_date: Some(today.format("%Y-%m-%d").to_string()),
        jgb_series_count: 5,
        jgb_as_of_date: Some(today.format("%Y-%m-%d").to_string()),
        factor_universe_version: factor_universe_version().to_string(),
        events_version: events_version().unwrap().to_string(),
        market_cache_version: MARKET_CACHE_VERSION.to_string(),
        shrinkage_delta: Some(0.071),
        cov_condition_number: Some(28_450.5),
        cov_min_eigenvalue: Some(1.4e-6),
        storage_bytes_total: 0,
        artifacts: IndexMap::new(),
        qa: CuratedQaReport {
            passed: true,
            blocking_failures: Vec::new(),
            advisory_warnings: Vec::new(),
            checks: Vec::new(),
        },
    };
    let bundle = CuratedSnapshotBundle {
        manifest,
        factor_prices_weekly: TimeSeriesMatrix::empty(),
        factor_returns_weekly: TimeSeriesMatrix::empty(),
        factor_cov_156w: CovarianceMatrix {
            factors: Vec::new(),
            data: Vec::new(),
        },
        orthogonal_diagnostics: Vec::new(),
        event_returns_matrix: EventReturnsMatrix {
            event_ids: Vec::new(),
            factors: Vec::new(),
            rows: Vec::new(),
        },
        regime_indicators: None,
        macro_curves_fred: None,
        macro_curves_jgb: None,
        display_fx_rates: None,
    };
    curated.publish_snapshot(&bundle).await.unwrap();
    h.warm_cache.clear();

    let r2 = h.get("/api/status", None).await;
    assert_eq!(r2.status(), StatusCode::OK);
    let body2 = read_json(r2).await;
    assert_eq!(body2["curated_factors"]["status"], "active");
    assert_eq!(body2["curated_factors"]["factor_count"], 28);
    assert_eq!(body2["curated_factors"]["event_count"], 31);
    assert_eq!(body2["curated_factors"]["fred_series_count"], 6);
    assert_eq!(body2["curated_factors"]["jgb_series_count"], 5);
    assert_eq!(body2["curated_factors"]["qa_passed"], true);
    assert_eq!(body2["curated_factors"]["schema_version"], "v3");
    assert!(body2["curated_factors"]["storage_bytes"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn phase59_horizon_path_endpoints_and_sse_gzip_bypass() {
    let h = TestHarness::new();

    // 1. Zero-LLM /api/factors/complete-horizon-path works for visitors on BOTH sample and custom books.
    let free_payload = json!({
        "portfolio_key": "japan_equity",
        "weight_mode": "buy_and_hold",
        "source_mode": "sandbox",
        "narrative": "BoJ tightening unwinds yen carry across 1W -> 3M -> 1Y.",
        "macro_assumptions": ["USDJPY -8% at 1M", "VIX reverts by 1Y"],
        "checkpoints": [
            {
                "label": "1W",
                "horizon_weeks": 1.0,
                "macro_anchors": { "USDJPY": -0.05, "VIX": 0.45 },
                "overrides": { "EWJ": -0.06 }
            },
            {
                "label": "3M",
                "horizon_weeks": 13.0,
                "macro_anchors": { "USDJPY": -0.09, "TNX": 0.0040, "VIX": 0.25 },
                "overrides": {}
            },
            {
                "label": "1Y",
                "horizon_weeks": 52.0,
                "macro_anchors": { "USDJPY": -0.06, "TNX": 0.0050, "VIX": 0.05 },
                "overrides": {}
            }
        ]
    });
    let resp = h
        .post_json("/api/factors/complete-horizon-path", &free_payload, None)
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = read_json(resp).await;
    let cps = body["checkpoints"].as_array().unwrap();
    assert_eq!(cps.len(), 3);
    assert_eq!(body["summary"]["n_horizons"], 3);
    assert!(!body["holdings_trajectory"].as_array().unwrap().is_empty());

    // Exact 1e-11 attribution reconciliation on every checkpoint.
    for cp in cps {
        let cum_pnl = cp["cumulative_pnl"].as_f64().unwrap();
        let lin_pnl = cp["linear_cumulative_pnl"].as_f64().unwrap();
        let floor_delta = cp["limited_liability_floor_delta"].as_f64().unwrap();
        let macro_pnl = cp["macro_implied_cumulative_pnl"].as_f64().unwrap();
        let ov_pnl = cp["override_delta_cumulative_pnl"].as_f64().unwrap();
        let periph_pnl = cp["periphery_cumulative_pnl"].as_f64().unwrap();
        assert!(((lin_pnl + floor_delta) - cum_pnl).abs() < 1e-11);
        assert!(((macro_pnl + ov_pnl + periph_pnl + floor_delta) - cum_pnl).abs() < 1e-11);
        let factor_sum: f64 = cp["by_factor_cumulative"]
            .as_object()
            .unwrap()
            .values()
            .filter_map(|v| v.as_f64())
            .sum();
        assert!((factor_sum - (lin_pnl - periph_pnl)).abs() < 1e-11);
    }

    // 2. Visitor guards on /api/scenarios/horizon-path reject custom books and backdated as_of_date.
    for bad in [
        json!({
            "scenario_text": "BoJ surprise hike unwinds carry trades across horizons.",
            "portfolio_holdings": { "7203.T": 1.0 }
        }),
        json!({
            "scenario_text": "BoJ surprise hike unwinds carry trades across horizons.",
            "portfolio_key": "japan_equity",
            "as_of_date": "2024-06-14"
        }),
    ] {
        let guarded = h.post_json("/api/scenarios/horizon-path", &bad, None).await;
        assert_eq!(guarded.status(), StatusCode::FORBIDDEN, "payload={bad}");
    }

    // 3. SSE endpoint /api/scenarios/horizon-path-stream must NOT apply gzip compression.
    let sse_req = Request::builder()
        .method(Method::POST)
        .uri("/api/scenarios/horizon-path-stream")
        .header(CONTENT_TYPE, "application/json")
        .header(header::ACCEPT_ENCODING, "gzip")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "scenario_text": "BoJ surprise hike triggers yen carry unwind across horizons.",
                "portfolio_key": "japan_equity",
                "horizons": [
                    { "label": "1M", "horizon_weeks": 4.0 },
                    { "label": "3M", "horizon_weeks": 13.0 }
                ]
            }))
            .unwrap(),
        ))
        .unwrap();
    let sse_resp = h.send(sse_req).await;
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert!(sse_resp.headers().get(CONTENT_ENCODING).is_none());
    let ct = sse_resp
        .headers()
        .get(CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ct.starts_with("text/event-stream"), "content-type={ct}");
}

// ---------------------------------------------------------------------------
// Phase 62: Admin Saved Portfolios CRUD, OAuth 2.1 + PKCE + DCR, & MCP Server
// ---------------------------------------------------------------------------

#[tokio::test]
async fn admin_saved_portfolio_crud_mtm_and_visitor_isolation() {
    let h = TestHarness::new();
    let cookie = h.unlock_admin_cookie().await;

    // 1. Visitor cannot access /api/portfolios CRUD.
    let v_list = h.get("/api/portfolios", None).await;
    assert_eq!(v_list.status(), StatusCode::FORBIDDEN);
    let v_create = h
        .post_json(
            "/api/portfolios",
            &json!({"name": "Forbidden", "holdings": {"AAPL": 1.0}}),
            None,
        )
        .await;
    assert_eq!(v_create.status(), StatusCode::FORBIDDEN);

    // 2. Admin creates a Weights saved portfolio with benchmark, default_nav, tags, is_default.
    let create_resp = h
        .post_json(
            "/api/portfolios",
            &json!({
                "name": "Core Equity",
                "description": "Concentrated large-cap book",
                "holdings_mode": "weights",
                "holdings": { "AAPL": 0.6, "MSFT": 0.4 },
                "benchmark": "spy",
                "default_nav": 250000.0,
                "tags": ["core", "us"],
                "is_default": true
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(create_resp.status(), StatusCode::OK);
    let created = read_json(create_resp).await;
    let pid = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["name"], "Core Equity");
    assert_eq!(created["holdings_mode"], "weights");
    assert_eq!(created["benchmark"], "SPY");
    assert_eq!(created["default_nav"], 250000.0);
    assert_eq!(created["is_default"], true);

    // 3. Admin GET single + PATCH partial update (clearing benchmark via null).
    let get_resp = h
        .get(&format!("/api/portfolios/{pid}"), Some(&cookie))
        .await;
    assert_eq!(get_resp.status(), StatusCode::OK);
    assert_eq!(read_json(get_resp).await["id"], pid);

    let patch_resp = h
        .patch_json(
            &format!("/api/portfolios/{pid}"),
            &json!({
                "name": "Core Equity v2",
                "benchmark": null,
                "holdings": { "AAPL": 0.5, "MSFT": 0.5 }
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patched = read_json(patch_resp).await;
    assert_eq!(patched["name"], "Core Equity v2");
    assert!(patched["benchmark"].is_null());
    assert_eq!(patched["holdings"]["AAPL"], 0.5);

    // 4. Visitor is strictly blocked from referencing saved_portfolio_id or "saved:<id>"
    // on EVERY analytics and scenario endpoint.
    for (path, payload) in [
        (
            "/api/scenarios/run",
            json!({
                "sample_scenario_key": "ai_capex_unwind",
                "saved_portfolio_id": pid
            }),
        ),
        (
            "/api/scenarios/run",
            json!({
                "sample_scenario_key": "ai_capex_unwind",
                "portfolio_key": format!("saved:{pid}")
            }),
        ),
        (
            "/api/scenarios/run",
            json!({
                "sample_scenario_key": "ai_capex_unwind",
                "portfolio_key": format!("SAVED:{pid}")
            }),
        ),
        (
            "/api/scenarios/horizon-path",
            json!({
                "scenario_text": "Broad sovereign yield spike hits global equities.",
                "saved_portfolio_id": pid
            }),
        ),
        (
            "/api/portfolios/profile",
            json!({ "saved_portfolio_id": pid }),
        ),
        (
            "/api/portfolios/events-replay",
            json!({ "saved_portfolio_id": pid }),
        ),
        (
            "/api/portfolios/stress-pack",
            json!({ "saved_portfolio_id": pid }),
        ),
        (
            "/api/factors/complete-shocks",
            json!({ "anchors": { "SPY": -0.1 }, "saved_portfolio_id": pid }),
        ),
        (
            "/api/factors/complete-horizon-path",
            json!({
                "saved_portfolio_id": pid,
                "checkpoints": [{
                    "label": "1M",
                    "horizon_weeks": 4.0,
                    "macro_anchors": { "TNX": 0.005 }
                }]
            }),
        ),
    ] {
        let v_resp = h.post_json(path, &payload, None).await;
        assert_eq!(
            v_resp.status(),
            StatusCode::FORBIDDEN,
            "visitor must get 403 on {path} with {payload}"
        );
    }

    // 5. Admin creates a Shares (MTM) portfolio and runs scenario + zero-LLM profile directly by ID.
    let shares_resp = h
        .post_json(
            "/api/portfolios",
            &json!({
                "name": "Live Shares Book",
                "holdings_mode": "shares",
                "position_quantities": { "AAPL": 100.0, "MSFT": 50.0 },
                "benchmark": "SPY",
                "is_default": true
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(shares_resp.status(), StatusCode::OK);
    let shares_rec = read_json(shares_resp).await;
    let shares_id = shares_rec["id"].as_str().unwrap().to_string();
    assert_eq!(shares_rec["holdings_mode"], "shares");

    // Previous default should have been cleared.
    let prev_after = read_json(
        h.get(&format!("/api/portfolios/{pid}"), Some(&cookie))
            .await,
    )
    .await;
    assert_eq!(prev_after["is_default"], false);

    // Run scenario directly against Shares saved portfolio -> true MTM NAV & inherited benchmark!
    let run_mtm = h
        .post_json(
            "/api/scenarios/run",
            &json!({
                "sample_scenario_key": "ai_capex_unwind",
                "saved_portfolio_id": shares_id
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(run_mtm.status(), StatusCode::OK);
    let run_mtm_body = read_json(run_mtm).await;
    assert_eq!(
        run_mtm_body["result"]["portfolio_key"],
        format!("saved:{shares_id}")
    );
    assert_eq!(run_mtm_body["result"]["portfolio_name"], "Live Shares Book");
    assert_eq!(run_mtm_body["result"]["benchmark_ticker"], "SPY");
    assert!(run_mtm_body["result"]["portfolio_nav"].as_f64().unwrap() > 0.0);

    // Free-engine profile auto-marks Shares saved portfolio to weights seamlessly!
    let prof_mtm = h
        .post_json(
            "/api/portfolios/profile",
            &json!({ "saved_portfolio_id": shares_id }),
            Some(&cookie),
        )
        .await;
    assert_eq!(prof_mtm.status(), StatusCode::OK);
    let prof_body = read_json(prof_mtm).await;
    assert_eq!(prof_body["portfolio_name"], "Live Shares Book");

    // 6. Snapshot create + delete + portfolio delete cascade.
    let snap_date = latest_market_date().format("%Y-%m-%d").to_string();
    let snap_resp = h
        .post_json(
            &format!("/api/portfolios/{pid}/snapshots"),
            &json!({
                "as_of_date": snap_date,
                "holdings": { "AAPL": 0.5, "MSFT": 0.5 },
                "notes": "Quarterly mark"
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(snap_resp.status(), StatusCode::OK);
    let snap_id = read_json(snap_resp).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let del_snap = h
        .delete(
            &format!("/api/portfolios/{pid}/snapshots/{snap_id}"),
            Some(&cookie),
        )
        .await;
    assert_eq!(del_snap.status(), StatusCode::NO_CONTENT);

    let del_port = h
        .delete(&format!("/api/portfolios/{pid}"), Some(&cookie))
        .await;
    assert_eq!(del_port.status(), StatusCode::NO_CONTENT);

    let missing_port = h
        .get(&format!("/api/portfolios/{pid}"), Some(&cookie))
        .await;
    assert_eq!(missing_port.status(), StatusCode::NOT_FOUND);
}

fn extract_hidden_input(html: &str, name: &str) -> String {
    let needle = format!("name=\"{name}\" value=\"");
    let start = html.find(&needle).expect("hidden input present") + needle.len();
    let rest = &html[start..];
    let end = rest.find('"').expect("closing quote");
    rest[..end].to_string()
}

fn query_param_from_url(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            return Some(v.to_string());
        }
    }
    None
}

#[tokio::test]
async fn oauth21_pkce_dcr_full_flow_and_security_guards() {
    let cfg = Config {
        public_base_url: Some("https://nami.example".to_string()),
        ..Config::default()
    };
    let h = TestHarness::with_custom(
        cfg,
        Some("test-passcode".to_string()),
        true,
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
    );

    // 1. Unauthenticated POST/GET/DELETE /mcp (and cookie-only POST /mcp) emit 401.
    let admin_cookie = h.unlock_admin_cookie().await;
    for (method, with_cookie) in [
        (Method::POST, false),
        (Method::POST, true),
        (Method::GET, false),
        (Method::DELETE, false),
    ] {
        let mut req_b = Request::builder().method(method.clone()).uri("/mcp");
        if method == Method::POST {
            req_b = req_b.header(CONTENT_TYPE, "application/json");
        }
        if with_cookie {
            req_b = req_b.header(COOKIE, &admin_cookie);
        }
        let body = if method == Method::POST {
            Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
        } else {
            Body::empty()
        };
        let unauth = h.send(req_b.body(body).unwrap()).await;
        assert_eq!(
            unauth.status(),
            StatusCode::UNAUTHORIZED,
            "method={method} with_cookie={with_cookie} must be 401"
        );
        let www_auth = unauth
            .headers()
            .get(WWW_AUTHENTICATE)
            .expect("WWW-Authenticate header")
            .to_str()
            .unwrap();
        assert!(www_auth.contains("https://nami.example/.well-known/oauth-protected-resource"));
    }

    // 2. Discovery metadata endpoints (RFC 9728 & RFC 8414).
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        let prm = read_json(h.get(path, None).await).await;
        assert_eq!(prm["resource"], "https://nami.example/mcp");
        assert_eq!(prm["authorization_servers"][0], "https://nami.example");
    }
    let asm = read_json(h.get("/.well-known/oauth-authorization-server", None).await).await;
    assert_eq!(asm["issuer"], "https://nami.example");
    assert_eq!(asm["authorization_response_iss_parameter_supported"], true);
    assert_eq!(asm["code_challenge_methods_supported"], json!(["S256"]));

    // 3. DCR rejects insecure redirect_uri and accepts valid HTTPS redirect_uri.
    let bad_reg = h
        .post_json(
            "/oauth/register",
            &json!({
                "client_name": "Bad Client",
                "redirect_uris": ["http://evil.example/cb"]
            }),
            None,
        )
        .await;
    assert_eq!(bad_reg.status(), StatusCode::BAD_REQUEST);

    let redirect_uri = "https://client.example/oauth/callback";
    let reg_resp = h
        .post_json(
            "/oauth/register",
            &json!({
                "client_name": "Remote AI Connector",
                "redirect_uris": [redirect_uri],
                "token_endpoint_auth_method": "none"
            }),
            None,
        )
        .await;
    assert_eq!(reg_resp.status(), StatusCode::CREATED);
    let reg = read_json(reg_resp).await;
    let client_id = reg["client_id"].as_str().unwrap().to_string();

    // 4. GET /oauth/authorize yields consent HTML + CSRF cookie.
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk-extra-entropy-123";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state_param = "opaque-state-42";
    let auth_url = format!(
        "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&state={state_param}&resource=https%3A%2F%2Fnami.example%2Fmcp"
    );
    let consent_resp = h.get(&auth_url, None).await;
    assert_eq!(consent_resp.status(), StatusCode::OK);
    let csrf_cookie = consent_resp
        .headers()
        .get(SET_COOKIE)
        .expect("CSRF cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let html = read_text(consent_resp).await;
    let csrf_token = extract_hidden_input(&html, "csrf_token");

    // 5. Wrong passcode returns 401.
    let build_form = |passcode: &str, decision: &str| {
        format!(
            "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&state={state_param}&resource=https%3A%2F%2Fnami.example%2Fmcp&csrf_token={csrf_token}&passcode={passcode}&decision={decision}"
        )
    };
    let wrong_pw = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/authorize")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(COOKIE, &csrf_cookie)
                .body(Body::from(build_form("wrong-passcode", "approve")))
                .unwrap(),
        )
        .await;
    assert_eq!(wrong_pw.status(), StatusCode::UNAUTHORIZED);

    // 6. Valid passcode redirects with single-use `code`, `state`, and RFC 9207 `iss`.
    let approve = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/authorize")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(COOKIE, &csrf_cookie)
                .body(Body::from(build_form("test-passcode", "approve")))
                .unwrap(),
        )
        .await;
    assert_eq!(approve.status(), StatusCode::FOUND);
    let location = approve
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.starts_with(redirect_uri));
    let code = query_param_from_url(&location, "code").expect("code query param");
    assert_eq!(
        query_param_from_url(&location, "state").as_deref(),
        Some(state_param)
    );
    assert!(location.contains("iss=https%3A%2F%2Fnami.example"));

    // 7. Token exchange fails with wrong PKCE verifier (and consumes code -> re-test clean exchange).
    // First obtain a fresh code so we can test both happy path + replay protection.
    let token_resp = h
        .post_json(
            "/oauth/token",
            &json!({
                "grant_type": "authorization_code",
                "code": code,
                "code_verifier": verifier,
                "redirect_uri": redirect_uri,
                "client_id": client_id,
                "resource": "https://nami.example/mcp"
            }),
            None,
        )
        .await;
    assert_eq!(token_resp.status(), StatusCode::OK);
    let tokens = read_json(token_resp).await;
    let access_token = tokens["access_token"].as_str().unwrap().to_string();
    let refresh_token = tokens["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(tokens["token_type"], "Bearer");

    // 8. Code replay is rejected.
    let replay = h
        .post_json(
            "/oauth/token",
            &json!({
                "grant_type": "authorization_code",
                "code": code,
                "code_verifier": verifier,
                "redirect_uri": redirect_uri,
                "client_id": client_id
            }),
            None,
        )
        .await;
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(replay).await["error"], "invalid_grant");

    // 9. Bearer token authenticates POST /mcp.
    let mcp_ping = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(CONTENT_TYPE, "application/json")
                .header(AUTHORIZATION, format!("Bearer {access_token}"))
                .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(mcp_ping.status(), StatusCode::OK);
    assert_eq!(read_json(mcp_ping).await["result"], json!({}));

    // 10. Refresh token mints a new working access token.
    let refresh_resp = h
        .post_json(
            "/oauth/token",
            &json!({
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
                "client_id": client_id
            }),
            None,
        )
        .await;
    assert_eq!(refresh_resp.status(), StatusCode::OK);
    let refreshed = read_json(refresh_resp).await;
    assert!(refreshed["access_token"].as_str().is_some());
}

#[tokio::test]
async fn mcp_streamable_http_end_to_end_tools_resources_prompts() {
    let cfg = Config {
        mcp_api_key: Some("mcp-static-secret".to_string()),
        public_base_url: Some("https://nami.example".to_string()),
        ..Config::default()
    };
    let h = TestHarness::with_custom(
        cfg,
        Some("test-passcode".to_string()),
        true,
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
    );

    let mcp_call = |payload: Value| {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .header(CONTENT_TYPE, "application/json")
            .header(AUTHORIZATION, "Bearer mcp-static-secret")
            .body(Body::from(payload.to_string()))
            .unwrap();
        h.send(req)
    };

    // 1. Initialize & verify Mcp-Session-Id header.
    let init_resp = mcp_call(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test-client", "version": "1.0" }
        }
    }))
    .await;
    assert_eq!(init_resp.status(), StatusCode::OK);
    assert!(init_resp.headers().get("mcp-session-id").is_some());
    let init_body = read_json(init_resp).await;
    assert_eq!(init_body["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init_body["result"]["serverInfo"]["name"], "nami");

    // 2. Notification returns 202 Accepted with empty body.
    let notif = mcp_call(json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    }))
    .await;
    assert_eq!(notif.status(), StatusCode::ACCEPTED);

    // 3. tools/list in full mode returns all 37 tools (21 core incl. run_monte_carlo + 14 wealth + 2 gateway).
    let tools_body = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .await,
    )
    .await;
    assert_eq!(tools_body["result"]["tools"].as_array().unwrap().len(), 37);

    // 4. Create saved portfolio via MCP, list, get, update + snapshot.
    let created = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "create_portfolio",
                "arguments": {
                    "name": "MCP Core Book",
                    "description": "Created via MCP",
                    "holdings": { "AAPL": 0.6, "MSFT": 0.4 },
                    "benchmark": "SPY",
                    "default_nav": 100000.0,
                    "is_default": true
                }
            }
        }))
        .await,
    )
    .await;
    assert_eq!(created["result"]["isError"], false);
    let pid = created["result"]["structuredContent"]["portfolio"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let listed = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "list_portfolios", "arguments": {} }
        }))
        .await,
    )
    .await;
    assert_eq!(
        listed["result"]["structuredContent"]["saved_portfolios"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let updated = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "update_portfolio",
                "arguments": {
                    "portfolio_id": pid,
                    "holdings": { "AAPL": 0.5, "MSFT": 0.5 },
                    "save_snapshot": true,
                    "snapshot_notes": "Rebalanced 50/50"
                }
            }
        }))
        .await,
    )
    .await;
    assert_eq!(updated["result"]["isError"], false);
    assert!(updated["result"]["structuredContent"]["snapshot"]["id"].is_string());

    // 5. Zero-LLM analytics on saved portfolio via MCP + SSE streaming transport check.
    let sse_profile_resp = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(CONTENT_TYPE, "application/json")
                .header(ACCEPT, "application/json, text/event-stream")
                .header(header::ACCEPT_ENCODING, "gzip")
                .header(AUTHORIZATION, "Bearer mcp-static-secret")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 6,
                        "method": "tools/call",
                        "params": {
                            "name": "profile_portfolio",
                            "arguments": { "portfolio_name": "MCP Core Book" }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(sse_profile_resp.status(), StatusCode::OK);
    assert!(sse_profile_resp.headers().get(CONTENT_ENCODING).is_none());
    let sse_text = read_text(sse_profile_resp).await;
    let sse_frames = parse_sse_events(&sse_text);
    assert_eq!(sse_frames.len(), 1);
    assert_eq!(sse_frames[0]["result"]["isError"], false);
    assert_eq!(
        sse_frames[0]["result"]["structuredContent"]["profile"]["portfolio_name"],
        "MCP Core Book"
    );

    let pack_body = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "run_stress_pack",
                "arguments": { "portfolio_id": pid }
            }
        }))
        .await,
    )
    .await;
    assert_eq!(pack_body["result"]["isError"], false);
    assert_eq!(
        pack_body["result"]["structuredContent"]["stress_pack"]["scenarios"]
            .as_array()
            .unwrap()
            .len(),
        9
    );

    // 6. Metered LLM stress scenario + shock adjustment + horizon scenario via MCP.
    let run_body = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "run_stress_scenario",
                "arguments": {
                    "portfolio_id": pid,
                    "scenario_text": "Global tech valuation reset and rate shock hits equities."
                }
            }
        }))
        .await,
    )
    .await;
    assert_eq!(run_body["result"]["isError"], false);
    assert!(run_body["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains(DISCLAIMER_SHORT));
    let cache_key = run_body["result"]["structuredContent"]["cache_key"]
        .as_str()
        .unwrap()
        .to_string();

    let adj_body = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "adjust_scenario_shocks",
                "arguments": {
                    "cache_key": cache_key,
                    "overrides": { "SPY": -0.20 }
                }
            }
        }))
        .await,
    )
    .await;
    assert_eq!(adj_body["result"]["isError"], false);
    let adj_shocks = adj_body["result"]["structuredContent"]["result"]["factor_shocks"]
        .as_array()
        .unwrap();
    let spy_shock = adj_shocks
        .iter()
        .find(|fs| fs["factor"] == "SPY")
        .and_then(|fs| fs["shock"].as_f64())
        .unwrap();
    assert!((spy_shock - (-0.20)).abs() < 1e-9);
    assert!(adj_shocks.len() >= 2);

    let horizon_body = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "run_horizon_scenario",
                "arguments": {
                    "portfolio_id": pid,
                    "scenario_text": "Multi-horizon sovereign yield repricing across 1M and 3M.",
                    "horizons": [
                        { "label": "1M", "horizon_weeks": 4.0 },
                        { "label": "3M", "horizon_weeks": 13.0 }
                    ]
                }
            }
        }))
        .await,
    )
    .await;
    assert_eq!(horizon_body["result"]["isError"], false);

    // 7. search, fetch, resources, and prompts.
    let search_body = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "search", "arguments": { "query": "MCP Core Book" } }
        }))
        .await,
    )
    .await;
    assert_eq!(search_body["result"]["isError"], false);
    let first_id = search_body["result"]["structuredContent"]["results"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(first_id, format!("portfolio:{pid}"));

    let fetch_body = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": { "name": "fetch", "arguments": { "id": first_id } }
        }))
        .await,
    )
    .await;
    assert_eq!(fetch_body["result"]["isError"], false);

    let res_read = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "resources/read",
            "params": { "uri": format!("nami://portfolios/{pid}") }
        }))
        .await,
    )
    .await;
    assert!(res_read["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .contains("MCP Core Book"));

    let prompt_get = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "prompts/get",
            "params": {
                "name": "stress_test_portfolio",
                "arguments": { "portfolio": "MCP Core Book" }
            }
        }))
        .await,
    )
    .await;
    assert!(prompt_get["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap()
        .contains("MCP Core Book"));

    // 8. Delete safety rail (confirm=false rejected, confirm=true deletes).
    let unconfirmed = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 15,
            "method": "tools/call",
            "params": {
                "name": "delete_portfolio",
                "arguments": { "portfolio_id": pid, "confirm": false }
            }
        }))
        .await,
    )
    .await;
    assert_eq!(unconfirmed["result"]["isError"], true);

    let confirmed = read_json(
        mcp_call(json!({
            "jsonrpc": "2.0",
            "id": 16,
            "method": "tools/call",
            "params": {
                "name": "delete_portfolio",
                "arguments": { "portfolio_id": pid, "confirm": true }
            }
        }))
        .await,
    )
    .await;
    assert_eq!(confirmed["result"]["isError"], false);
    assert_eq!(
        confirmed["result"]["structuredContent"]["deleted"],
        json!(true)
    );

    // 9. Unknown /mcp/*, /oauth/*, /.well-known/* return honest JSON 404 (never SPA HTML).
    for bad_path in ["/mcp/unknown", "/oauth/unknown", "/.well-known/unknown"] {
        let resp = h.get(bad_path, None).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "path={bad_path}");
        assert_eq!(read_json(resp).await["detail"], "Not found");
    }
}

// ---------------------------------------------------------------------------
// 19. Phase 63: Admin-only Factor-Risk & Stress-Aware Portfolio Optimizer (HTTP, SSE, MCP)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn admin_portfolio_optimizer_http_sse_mcp_and_visitor_lockdown() {
    let cfg = Config {
        mcp_api_key: Some("mcp-opt-secret".to_string()),
        ..Config::default()
    };
    let h = TestHarness::with_custom(
        cfg,
        Some("test-passcode".into()),
        false,
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
    );
    let cookie = h.unlock_admin_cookie().await;

    // 1. Visitor is strictly blocked (403) from both HTTP and SSE optimizer endpoints.
    for path in [
        "/api/portfolios/optimize",
        "/api/portfolios/optimize-stream",
    ] {
        let vis = h
            .post_json(
                path,
                &json!({ "portfolio_key": "us_tech_growth", "goal": "min_volatility" }),
                None,
            )
            .await;
        assert_eq!(vis.status(), StatusCode::FORBIDDEN, "visitor path={path}");
    }

    // 2. Create a saved admin portfolio to optimize.
    let created = read_json(
        h.post_json(
            "/api/portfolios",
            &json!({
                "name": "Optimizer Source Book",
                "description": "Tech-heavy book for optimization",
                "holdings": { "AAPL": 0.70, "MSFT": 0.30 },
                "benchmark": "SPY",
                "default_nav": 500000.0
            }),
            Some(&cookie),
        )
        .await,
    )
    .await;
    let pid = created["id"].as_str().unwrap().to_string();

    // 3. Admin HTTP POST /api/portfolios/optimize with Stress-Hardened goal & candidate hedges.
    let opt_resp = h
        .post_json(
            "/api/portfolios/optimize",
            &json!({
                "saved_portfolio_id": pid,
                "goal": "stress_hardened",
                "book_mode": "long_only",
                "candidate_tickers": ["CASH", "GLD"],
                "max_weight": 0.60,
                "include_frontier": true
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(opt_resp.status(), StatusCode::OK);
    let opt_json = read_json(opt_resp).await;
    assert_eq!(opt_json["feasible"], true);
    assert_eq!(opt_json["portfolio_name"], "Optimizer Source Book");
    assert_eq!(opt_json["portfolio_nav"], 500000.0);
    assert_eq!(opt_json["disclaimer"], DISCLAIMER_SHORT);
    assert_eq!(opt_json["stress_comparison"].as_array().unwrap().len(), 9);
    assert!(opt_json["frontier"].as_array().unwrap().len() >= 2);
    assert!(
        opt_json["optimized"]["worst_stress_pnl"].as_f64().unwrap()
            >= opt_json["current"]["worst_stress_pnl"].as_f64().unwrap() - 1e-4
    );

    // 4. Admin SSE POST /api/portfolios/optimize-stream bypasses GZip and streams progress + done.
    let sse_resp = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/portfolios/optimize-stream")
                .header(CONTENT_TYPE, "application/json")
                .header(COOKIE, &cookie)
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(Body::from(
                    json!({
                        "saved_portfolio_id": pid,
                        "goal": "risk_parity",
                        "include_frontier": false
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert!(sse_resp.headers().get(CONTENT_ENCODING).is_none());
    let sse_text = read_text(sse_resp).await;
    assert!(sse_text.starts_with(": connected\n\n"));
    let evs = parse_sse_events(&sse_text);
    assert!(evs.iter().any(|e| e["stage"] == "optimize"));
    assert_eq!(evs.last().unwrap()["stage"], "done");
    assert_eq!(evs.last().unwrap()["result"]["goal"], "risk_parity");

    // 5. MCP `optimize_portfolio` over Streamable HTTP SSE with 1-step `save_as_portfolio_name`.
    let mcp_sse = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(CONTENT_TYPE, "application/json")
                .header(ACCEPT, "application/json, text/event-stream")
                .header(header::ACCEPT_ENCODING, "gzip")
                .header(AUTHORIZATION, "Bearer mcp-opt-secret")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 101,
                        "method": "tools/call",
                        "params": {
                            "name": "optimize_portfolio",
                            "arguments": {
                                "portfolio_id": pid,
                                "goal": "min_volatility",
                                "candidate_tickers": ["CASH", "GLD"],
                                "max_weight": 0.55,
                                "max_turnover": 0.60,
                                "save_as_portfolio_name": "Optimized Core MCP"
                            }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(mcp_sse.status(), StatusCode::OK);
    assert!(mcp_sse.headers().get(CONTENT_ENCODING).is_none());
    let mcp_frames = parse_sse_events(&read_text(mcp_sse).await);
    assert_eq!(mcp_frames.len(), 1);
    assert_eq!(mcp_frames[0]["result"]["isError"], false);
    let md_text = mcp_frames[0]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(md_text.contains(DISCLAIMER_SHORT));
    assert!(md_text.contains("Optimized Core MCP"));
    let saved_id = mcp_frames[0]["result"]["structuredContent"]["saved_portfolio"]["id"]
        .as_str()
        .unwrap();
    let fetched = h
        .get(&format!("/api/portfolios/{saved_id}"), Some(&cookie))
        .await;
    assert_eq!(fetched.status(), StatusCode::OK);
    assert_eq!(read_json(fetched).await["name"], "Optimized Core MCP");

    // 6. Audit log recorded portfolio.optimize.
    let audit = read_json(h.get("/api/audit?limit=30", Some(&cookie)).await).await;
    assert!(audit
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["action"] == "portfolio.optimize"));
}

#[tokio::test]
async fn phase64_security_hardening_oauth_mcp_csrf_path_and_date_guards() {
    // Harness WITHOUT PUBLIC_BASE_URL to verify X-Forwarded-Host spoofing is ignored.
    let cfg = Config {
        public_base_url: None,
        ..Config::default()
    };
    let h = TestHarness::with_custom(
        cfg,
        Some("test-passcode".to_string()),
        true,
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
    );

    // 1. X-Forwarded-Host must be ignored on /.well-known discovery; Vary & Cache-Control: private set.
    let disc = h
        .send(
            Request::builder()
                .method(Method::GET)
                .uri("/.well-known/oauth-protected-resource")
                .header(header::HOST, "trusted.example")
                .header("x-forwarded-host", "evil.attacker.example")
                .header("x-forwarded-proto", "http, https")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(disc.status(), StatusCode::OK);
    assert_eq!(
        disc.headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, max-age=300")
    );
    assert_eq!(
        disc.headers()
            .get(header::VARY)
            .and_then(|v| v.to_str().ok()),
        Some("Host, X-Forwarded-Proto")
    );
    let disc_json = read_json(disc).await;
    assert_eq!(disc_json["resource"], "https://trusted.example/mcp");
    assert_eq!(
        disc_json["authorization_servers"][0],
        "https://trusted.example"
    );

    // 2. Register DCR client, reject unknown OAuth scope, then issue & revoke token.
    let redirect_uri = "https://client.example/oauth/callback";
    let reg = read_json(
        h.post_json(
            "/oauth/register",
            &json!({
                "client_name": "Sec Test Client",
                "redirect_uris": [redirect_uri],
                "token_endpoint_auth_method": "none"
            }),
            None,
        )
        .await,
    )
    .await;
    let client_id = reg["client_id"].as_str().unwrap().to_string();
    let verifier = "verifier-with-sufficient-entropy-for-pkce-s256-test-123456";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

    let bad_scope = h
        .send(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&scope=read_only"
                ))
                .header(header::HOST, "trusted.example")
                .header("x-forwarded-proto", "https")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(bad_scope.status(), StatusCode::BAD_REQUEST);
    let bad_scope_json = read_json(bad_scope).await;
    assert_eq!(bad_scope_json["error"], "invalid_scope");

    // Issue real token via valid consent flow.
    let consent = h
        .send(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "/oauth/authorize?response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&scope=nami%3Aadmin&resource=https%3A%2F%2Ftrusted.example%2Fmcp"
                ))
                .header(header::HOST, "trusted.example")
                .header("x-forwarded-proto", "https")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(consent.status(), StatusCode::OK);
    let csrf_cookie = consent
        .headers()
        .get(SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let html = read_text(consent).await;
    let csrf_token = extract_hidden_input(&html, "csrf_token");

    let approve = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/authorize")
                .header(header::HOST, "trusted.example")
                .header("x-forwarded-proto", "https")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(COOKIE, &csrf_cookie)
                .body(Body::from(format!(
                    "response_type=code&client_id={client_id}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&scope=nami%3Aadmin&resource=https%3A%2F%2Ftrusted.example%2Fmcp&csrf_token={csrf_token}&passcode=test-passcode&decision=approve"
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(approve.status(), StatusCode::FOUND);
    let loc = approve
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let code = query_param_from_url(&loc, "code").unwrap();

    let token_resp = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/token")
                .header(header::HOST, "trusted.example")
                .header("x-forwarded-proto", "https")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "grant_type=authorization_code&code={code}&redirect_uri=https%3A%2F%2Fclient.example%2Foauth%2Fcallback&client_id={client_id}&code_verifier={verifier}&resource=https%3A%2F%2Ftrusted.example%2Fmcp"
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(token_resp.status(), StatusCode::OK);
    let tokens = read_json(token_resp).await;
    let access_token = tokens["access_token"].as_str().unwrap().to_string();
    let refresh_token = tokens["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(tokens["expires_in"], 3600);

    // 3. /mcp rejects cross-origin Origin (DNS-rebinding protection -> 403) and oversized batch (> 16 -> 400).
    let cross_origin_mcp = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::HOST, "trusted.example")
                .header("x-forwarded-proto", "https")
                .header(header::ORIGIN, "https://evil.attacker.example")
                .header(CONTENT_TYPE, "application/json")
                .header(AUTHORIZATION, format!("Bearer {access_token}"))
                .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(cross_origin_mcp.status(), StatusCode::FORBIDDEN);

    let big_batch: Vec<Value> = (0..17)
        .map(|i| json!({"jsonrpc": "2.0", "id": i, "method": "ping"}))
        .collect();
    let batch_resp = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::HOST, "trusted.example")
                .header("x-forwarded-proto", "https")
                .header(CONTENT_TYPE, "application/json")
                .header(AUTHORIZATION, format!("Bearer {access_token}"))
                .body(Body::from(serde_json::to_string(&big_batch).unwrap()))
                .unwrap(),
        )
        .await;
    assert_eq!(batch_resp.status(), StatusCode::BAD_REQUEST);

    // 4. POST /oauth/revoke genuinely invalidates both access_token and refresh_token.
    let revoke = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/revoke")
                .header(header::HOST, "trusted.example")
                .header("x-forwarded-proto", "https")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "token={access_token}&client_id={client_id}"
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(revoke.status(), StatusCode::OK);

    let after_revoke_mcp = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::HOST, "trusted.example")
                .header("x-forwarded-proto", "https")
                .header(CONTENT_TYPE, "application/json")
                .header(AUTHORIZATION, format!("Bearer {access_token}"))
                .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(after_revoke_mcp.status(), StatusCode::UNAUTHORIZED);

    let after_revoke_refresh = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/oauth/token")
                .header(header::HOST, "trusted.example")
                .header("x-forwarded-proto", "https")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "grant_type=refresh_token&refresh_token={refresh_token}&client_id={client_id}"
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(after_revoke_refresh.status(), StatusCode::UNAUTHORIZED);

    // 5. Path-traversal ID on /api/shared-snapshots returns 404 (rejected cleanly).
    let trav = h.get("/api/shared-snapshots/%2e%2e", None).await;
    assert_eq!(trav.status(), StatusCode::NOT_FOUND);

    // 6. Extreme ancient as_of_date returns 422 (no NaiveDate underflow panic).
    let bad_date = h
        .post_json(
            "/api/factors/complete-shocks",
            &json!({
                "anchors": {"SPY": -0.05},
                "horizon_weeks": 4,
                "as_of_date": "-262143-01-01"
            }),
            None,
        )
        .await;
    assert_eq!(bad_date.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 7. Cross-site CSRF guard rejects POST /api/auth/lock with Sec-Fetch-Site: cross-site.
    let csrf_block = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/lock")
                .header(header::HOST, "trusted.example")
                .header("sec-fetch-site", "cross-site")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(csrf_block.status(), StatusCode::FORBIDDEN);

    // 8. Oversized JSON payload (>16 KiB) on /api/auth/unlock returns 413 Payload Too Large.
    let huge_body = format!(r#"{{"passcode":"{}"}}"#, "a".repeat(20_000));
    let too_big = h
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/unlock")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(huge_body))
                .unwrap(),
        )
        .await;
    assert_eq!(too_big.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn phase82_cost_disclosure_and_deterministic_preset_guards() {
    let h = TestHarness::new();
    let cookie = h.unlock_admin_cookie().await;

    // 1. Explicit deterministic_preset on cache miss -> 200 OK, ZERO provider calls,
    //    both non-streaming (/api/scenarios/run) and streaming (/api/scenarios/run-stream).
    let det_payload = json!({
        "sample_scenario_key": "china_tariffs",
        "portfolio_key": "us_tech_growth",
        "execution_mode": "deterministic_preset"
    });
    let r1 = h
        .post_json("/api/scenarios/run", &det_payload, Some(&cookie))
        .await;
    assert_eq!(r1.status(), StatusCode::OK);
    let b1 = read_json(r1).await;
    assert_eq!(b1["result"]["narrative_mode"], "deterministic_preset");
    assert_eq!(
        b1["reproducibility"]["model_id"],
        "deterministic-fixed-shock"
    );
    assert_eq!(
        h.gemini.call_count(),
        0,
        "deterministic_preset cache miss must incur 0 provider calls"
    );

    // 2. Cache hit + duplicate submit -> 200 OK, still 0 provider calls.
    let (r2, r3) = tokio::join!(
        h.post_json("/api/scenarios/run-stream", &det_payload, Some(&cookie)),
        h.post_json("/api/scenarios/run", &det_payload, Some(&cookie)),
    );
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r3.status(), StatusCode::OK);
    let stream_text = String::from_utf8(
        to_bytes(r2.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        stream_text.contains("\"deterministic_preset\""),
        "SSE stream must preserve deterministic_preset mode"
    );
    assert_eq!(
        h.gemini.call_count(),
        0,
        "deterministic_preset cache hit/duplicate must incur 0 provider calls"
    );

    // 3. Expired cache (deleted key) + provider unavailable (503) + quota exhausted -> STILL 200 OK, 0 calls!
    if let Some(ck) = b1["cache_key"].as_str() {
        h.scenario_cache.delete(ck).await.unwrap();
    }
    h.gemini.fail_all.store(true, Ordering::SeqCst);
    h.store
        .inner
        .settle_budget(&today_key(), 0.0, 50.0, 1_000_000, 1_000_000)
        .await
        .unwrap();
    let r_offline = h
        .post_json("/api/scenarios/run", &det_payload, Some(&cookie))
        .await;
    assert_eq!(
        r_offline.status(),
        StatusCode::OK,
        "deterministic_preset must succeed even when provider is down and daily quota is exhausted"
    );
    assert_eq!(h.gemini.call_count(), 0);

    // 4. Custom free text with execution_mode=deterministic_preset -> 422 fail-closed (never falls through to metered AI).
    let r_custom_det = h
        .post_json(
            "/api/scenarios/run",
            &json!({
                "scenario_text": "Custom shock text that is not a preset scenario at all.",
                "portfolio_key": "us_tech_growth",
                "execution_mode": "deterministic_preset"
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(r_custom_det.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(h.gemini.call_count(), 0);

    // 5. Backdated early vintage with no eligible historical analogs -> 422 fail-closed, 0 calls.
    let r_early = h
        .post_json(
            "/api/scenarios/run",
            &json!({
                "sample_scenario_key": "china_tariffs",
                "portfolio_key": "us_tech_growth",
                "as_of_date": "1995-01-10",
                "execution_mode": "deterministic_preset"
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(r_early.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(h.gemini.call_count(), 0);

    // 6. Manual slider adjustment (overrides ONLY, no adjustment_text) succeeds with 0 provider calls
    //    even while daily quota is exhausted and provider is unavailable!
    let det_cache_key = b1["cache_key"].as_str().expect("cache_key");
    let mut full_overrides = serde_json::Map::new();
    for fs in b1["result"]["factor_shocks"]
        .as_array()
        .expect("factor_shocks array")
    {
        let f = fs["factor"].as_str().unwrap().to_string();
        let v = fs["shock"].as_f64().unwrap();
        full_overrides.insert(f, json!(v * 0.9));
    }
    let r_adj = h
        .post_json(
            "/api/scenarios/adjust-shocks",
            &json!({
                "cache_key": det_cache_key,
                "overrides": full_overrides
            }),
            Some(&cookie),
        )
        .await;
    assert_eq!(
        r_adj.status(),
        StatusCode::OK,
        "manual override adjustment must bypass metered_gemini and work at $0 even under quota exhaustion"
    );
    assert_eq!(h.gemini.call_count(), 0);

    // 7. Metered AI preset under exhausted quota -> 429 (0 provider calls).
    let metered_payload = json!({
        "sample_scenario_key": "china_tariffs",
        "portfolio_key": "us_tech_growth",
        "execution_mode": "metered_ai"
    });
    let r_quota = h
        .post_json("/api/scenarios/run", &metered_payload, Some(&cookie))
        .await;
    assert_eq!(r_quota.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(h.gemini.call_count(), 0);

    // 8. Fresh harness: metered_ai preset on cache miss invokes provider (>0 calls),
    //    and subsequent cache hit invokes 0 additional calls.
    let h2 = TestHarness::new();
    let cookie2 = h2.unlock_admin_cookie().await;
    let r_miss = h2
        .post_json("/api/scenarios/run", &metered_payload, Some(&cookie2))
        .await;
    assert_eq!(r_miss.status(), StatusCode::OK);
    let miss_calls = h2.gemini.call_count();
    assert!(
        miss_calls > 0,
        "metered_ai preset cache miss must actually call provider (proving old '$0 Deterministic preset' label was false)"
    );
    let r_hit = h2
        .post_json("/api/scenarios/run", &metered_payload, Some(&cookie2))
        .await;
    assert_eq!(r_hit.status(), StatusCode::OK);
    assert_eq!(
        h2.gemini.call_count(),
        miss_calls,
        "metered_ai cache hit should not invoke provider again"
    );
}
