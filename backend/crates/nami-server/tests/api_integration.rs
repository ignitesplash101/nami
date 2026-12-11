use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::Router;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use http::header::{
    self, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_ENCODING, CONTENT_TYPE, COOKIE, SET_COOKIE,
};
use http::{Method, Request, Response, StatusCode};
use nami_core::calendar::latest_market_date;
use nami_core::config::Config;
use nami_core::disclaimers::DISCLAIMER_SHORT;
use nami_core::errors::{NamiError, Result};
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::schemas::{
    AuditEntry, DailyUsageDoc, PortfolioSnapshotRecord, PurgeResponse, SavedPortfolioRecord,
    SavedScenarioListItem, SavedScenarioRecord, SharedSnapshotRecord,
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
            "USDJPY=X" | "EURUSD=X" | "GBPUSD=X" => 0.1 * common_r + 0.2 * idio_r,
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
            let is_fx_or_mark = matches!(ticker.as_str(), "USDJPY=X" | "EURUSD=X" | "GBPUSD=X")
                || end_inclusive >= latest_market_date() - ChronoDuration::days(7);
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
    rerun_required_adjust: AtomicBool,
    tokens_per_call: Mutex<(u64, u64)>,
}

impl MockGemini {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            delay_ms: AtomicU64::new(0),
            fail_ready: AtomicBool::new(false),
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
            passcode_override,
            spa_config: SpaConfig::new(spa_guard.0.clone()),
            docs_dir: None,
            metrics_fetcher,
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
    assert_eq!(read_json(factors_resp).await.as_array().unwrap().len(), 26);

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

    // POST /api/portfolio/validate (percent normalization + invalid + unknown field -> 422)
    let val_ok = h
        .post_json(
            "/api/portfolio/validate",
            &json!({"holdings": {"aapl": 60.0, "msft": 40.0}}),
            None,
        )
        .await;
    assert_eq!(val_ok.status(), StatusCode::OK);
    let val_ok_json = read_json(val_ok).await;
    assert_eq!(val_ok_json["ok"], true);
    assert!((val_ok_json["normalized_holdings"]["AAPL"].as_f64().unwrap() - 0.6).abs() < 1e-9);

    let val_bad = h
        .post_json(
            "/api/portfolio/validate",
            &json!({"holdings": {"CASH": 1.0}}),
            None,
        )
        .await;
    assert_eq!(val_bad.status(), StatusCode::OK);
    assert_eq!(read_json(val_bad).await["ok"], false);

    let unknown_field = h
        .post_json(
            "/api/portfolio/validate",
            &json!({"holdings": {"AAPL": 1.0}, "bogus": true}),
            None,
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

    // Visitor custom holdings rejected on profile & events-replay -> 403
    for path in [
        "/api/portfolios/profile",
        "/api/portfolios/profile-stream",
        "/api/portfolios/events-replay",
        "/api/portfolios/events-replay-stream",
    ] {
        let r = h
            .post_json(path, &json!({"portfolio_holdings": {"AAPL": 1.0}}), None)
            .await;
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
    assert_eq!(read_json(prof).await["n_factors"], 26);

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

    // Stress pack: open to visitors on BOTH custom holdings AND default `{}` -> msci_world!
    let custom_sp = h
        .post_json(
            "/api/portfolios/stress-pack",
            &json!({
                "portfolio_name": "Visitor Custom Book",
                "portfolio_holdings": {"AAPL": 0.6, "MSFT": 0.4}
            }),
            None,
        )
        .await;
    assert_eq!(custom_sp.status(), StatusCode::OK);
    let sp_json = read_json(custom_sp).await;
    assert_eq!(sp_json["portfolio_name"], "Visitor Custom Book");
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
    assert!(comp_json["completed_shocks"].as_object().unwrap().len() == 26);
    assert!(comp_json["anchored_pnl"].is_number());
    assert!(comp_json["completed_pnl"].is_number());
    assert!(
        !comp_json["tensioned_shocks"].as_array().unwrap().is_empty(),
        "expected non-empty Phase 54 tensioned_shocks for opposing SPY/XLK anchors"
    );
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
            status: 200,
            latency_ms: 45.2,
            ip_hash: "deadbeefcafebabe".to_string(),
            access_mode: Some("visitor".to_string()),
            scenario_key: Some("china_tariffs".to_string()),
            portfolio_key: Some("us_tech_growth".to_string()),
            cache_hit: Some(true),
            synthetic: false,
        },
        LogEntry {
            day: today_key(),
            path: "/api/health".to_string(),
            status: 200,
            latency_ms: 1.5,
            ip_hash: "1122334455667788".to_string(),
            access_mode: None,
            scenario_key: None,
            portfolio_key: None,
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
    assert_eq!(met_json["cost_daily"].as_array().unwrap().len(), 30);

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
        factor_count: 26,
        event_count: 31,
        fred_series_count: 6,
        fred_as_of_date: Some(today.format("%Y-%m-%d").to_string()),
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
        display_fx_rates: None,
    };
    curated.publish_snapshot(&bundle).await.unwrap();
    h.warm_cache.clear();

    let r2 = h.get("/api/status", None).await;
    assert_eq!(r2.status(), StatusCode::OK);
    let body2 = read_json(r2).await;
    assert_eq!(body2["curated_factors"]["status"], "active");
    assert_eq!(body2["curated_factors"]["factor_count"], 26);
    assert_eq!(body2["curated_factors"]["event_count"], 31);
    assert_eq!(body2["curated_factors"]["fred_series_count"], 6);
    assert_eq!(body2["curated_factors"]["qa_passed"], true);
    assert_eq!(body2["curated_factors"]["schema_version"], "v2");
    assert!(body2["curated_factors"]["storage_bytes"].as_u64().unwrap() > 0);
}
