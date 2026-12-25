use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::json;

use nami_core::curated::{
    CuratedManifest, CuratedQaReport, CuratedSnapshotBundle, CURATED_SCHEMA_VERSION,
};
use nami_core::traits::{
    CuratedFactorStore, GeminiTransport, GenerateContentRequest, GenerateContentResponse,
    GroundingWebChunk, UsageTokens,
};
use nami_core::universe::{factor_unit_for_column, FactorReturnUnit};
use nami_data::{
    fetch_factor_returns, snapshot_object_path, InMemoryCache, InMemoryCuratedFactorStore,
    ARTIFACT_FACTOR_RETURNS_WEEKLY,
};

#[derive(Debug, Clone)]
pub struct WeeklyCallRecord {
    pub tickers: Vec<String>,
    pub start: Option<NaiveDate>,
    pub end: Option<NaiveDate>,
    pub lookback_weeks: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct DailyCallRecord {
    pub tickers: Vec<String>,
    pub start: Option<NaiveDate>,
    pub end: Option<NaiveDate>,
    pub auto_adjust: bool,
}

/// Deterministic synthetic market provider supporting full 28-factor weekly
/// history, regime indicators, historical analog event windows, daily MTM
/// marks, FX series, vintage thin-factor simulation, and targeted failure injection.
pub struct MockMarketProvider {
    pub weekly_calls: StdMutex<Vec<WeeklyCallRecord>>,
    pub daily_calls: StdMutex<Vec<DailyCallRecord>>,
    pub fail_weekly_tickers: StdMutex<HashSet<String>>,
    pub fail_daily_tickers: StdMutex<HashSet<String>>,
    pub thin_factors: StdMutex<HashSet<String>>,
    pub mark_overrides: StdMutex<HashMap<String, f64>>,
    pub stale_mark_offset_days: StdMutex<i64>,
}

impl Default for MockMarketProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl MockMarketProvider {
    pub fn new() -> Self {
        Self {
            weekly_calls: StdMutex::new(Vec::new()),
            daily_calls: StdMutex::new(Vec::new()),
            fail_weekly_tickers: StdMutex::new(HashSet::new()),
            fail_daily_tickers: StdMutex::new(HashSet::new()),
            thin_factors: StdMutex::new(HashSet::new()),
            mark_overrides: StdMutex::new(HashMap::new()),
            stale_mark_offset_days: StdMutex::new(0),
        }
    }

    fn ticker_seed(ticker: &str) -> u64 {
        let mut h: u64 = 14695981039346656037;
        for b in ticker.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(1099511628211);
        }
        h
    }

    /// Deterministic pseudo-Gaussian return for `(ticker, step)` using splitmix64.
    fn synth_weekly_return(ticker: &str, step: usize) -> f64 {
        let common_state = ((step as u64).wrapping_add(1)).wrapping_mul(0x9E3779B97F4A7C15);
        let common_u = Self::splitmix(common_state);
        let common_r = (common_u - 0.5) * 0.03;

        let idio_state =
            Self::ticker_seed(ticker).wrapping_add((step as u64).wrapping_mul(0xBF58476D1CE4E5B9));
        let idio_u = Self::splitmix(idio_state);
        let idio_r = (idio_u - 0.5) * 0.035;

        match ticker {
            "SPY" => common_r + 0.15 * idio_r,
            "^VIX" => -2.0 * common_r + 0.5 * idio_r,
            "^VIX3M" => -1.5 * common_r + 0.4 * idio_r,
            "SHY" => -0.05 * common_r + 0.05 * idio_r,
            "USDJPY=X" => 0.2 * common_r + 0.3 * idio_r,
            _ => 0.7 * common_r + idio_r,
        }
    }

    fn splitmix(mut x: u64) -> f64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D049BB133111EB);
        x = x ^ (x >> 31);
        (x as f64) / (u64::MAX as f64)
    }

    fn base_price(ticker: &str) -> f64 {
        match ticker {
            "^VIX" => 18.0,
            "^VIX3M" => 20.5,
            "^TNX" => 4.2,
            "USDJPY=X" => 150.0,
            "EURUSD=X" => 1.10,
            "GBPUSD=X" => 1.27,
            "AAPL" => 200.0,
            "MSFT" => 400.0,
            "7203.T" => 3000.0,
            _ => 100.0,
        }
    }
}

#[async_trait]
impl MarketDataProvider for MockMarketProvider {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> Result<TimeSeriesMatrix> {
        self.weekly_calls.lock().unwrap().push(WeeklyCallRecord {
            tickers: tickers.to_vec(),
            start,
            end,
            lookback_weeks,
        });

        {
            let failing = self.fail_weekly_tickers.lock().unwrap();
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
            .map(|e| e - Duration::days(1))
            .unwrap_or_else(latest_market_date);
        // Align to a stable weekly grid so portfolio, factors, benchmark, and FX overlap exactly.
        let days_since_monday = anchor_end.weekday().num_days_from_monday() as i64;
        let last_monday = anchor_end - Duration::days(days_since_monday);
        let first_monday = match start {
            Some(s) => {
                let s_off = s.weekday().num_days_from_monday() as i64;
                let s_mon = s - Duration::days(s_off);
                s_mon.min(last_monday - Duration::weeks(n_weeks as i64 - 1))
            }
            None => last_monday - Duration::weeks(n_weeks as i64 - 1),
        };

        let mut dates = Vec::new();
        let mut cur = first_monday;
        while cur <= last_monday {
            dates.push(cur);
            cur += Duration::weeks(1);
        }

        let thin = self.thin_factors.lock().unwrap().clone();
        let n_rows = dates.len();
        let mut rows = vec![vec![0.0_f64; tickers.len()]; n_rows];

        for (ci, ticker) in tickers.iter().enumerate() {
            let mut px = Self::base_price(ticker);
            let is_thin = thin.contains(ticker);
            for (ri, row) in rows.iter_mut().enumerate() {
                if is_thin && ri + 10 < n_rows {
                    row[ci] = f64::NAN;
                } else {
                    let r = Self::synth_weekly_return(ticker, ri);
                    px *= (1.0 + r).max(0.2);
                    row[ci] = px;
                }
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
        auto_adjust: bool,
    ) -> Result<TimeSeriesMatrix> {
        self.daily_calls.lock().unwrap().push(DailyCallRecord {
            tickers: tickers.to_vec(),
            start,
            end,
            auto_adjust,
        });

        {
            let failing = self.fail_daily_tickers.lock().unwrap();
            for t in tickers {
                if failing.contains(t) {
                    return Err(NamiError::Unavailable(format!(
                        "Mock daily failure for {t}"
                    )));
                }
            }
        }

        if !auto_adjust {
            // MTM raw mark fetch: return a single clean close on `as_of - stale_offset`.
            let as_of = end
                .map(|e| e - Duration::days(1))
                .unwrap_or_else(latest_market_date);
            let stale_off = *self.stale_mark_offset_days.lock().unwrap();
            let price_date = as_of - Duration::days(stale_off);
            let overrides = self.mark_overrides.lock().unwrap().clone();
            let row: Vec<f64> = tickers
                .iter()
                .map(|t| {
                    overrides
                        .get(t)
                        .copied()
                        .unwrap_or_else(|| Self::base_price(t))
                })
                .collect();
            return Ok(TimeSeriesMatrix {
                dates: vec![price_date],
                columns: tickers.to_vec(),
                rows: vec![row],
            });
        }

        // Historical analog event window: start & end prices producing deterministic
        // factor moves that vary slightly by event window so p10 < mean < p90.
        let s = start.unwrap_or_else(|| NaiveDate::from_ymd_opt(2020, 2, 19).unwrap());
        let e_inc = end
            .map(|e| e - Duration::days(1))
            .unwrap_or_else(|| s + Duration::days(10));
        let window_hash = (s.num_days_from_ce() as u64)
            .wrapping_mul(31)
            .wrapping_add(e_inc.num_days_from_ce() as u64);

        let mut row_start = Vec::with_capacity(tickers.len());
        let mut row_end = Vec::with_capacity(tickers.len());
        for t in tickers {
            let u = Self::splitmix(Self::ticker_seed(t) ^ window_hash);
            let ret = match t.as_str() {
                "^VIX" => 0.25 + u * 0.60,    // log move [+0.25, +0.85]
                "^TNX" => -0.012 + u * 0.024, // yield change [-120 bps, +120 bps]
                "SPY" => -0.25 + u * 0.20,    // [-0.25, -0.05]
                "XLK" => -0.28 + u * 0.22,    // [-0.28, -0.06]
                "ACWI" => -0.24 + u * 0.19,   // [-0.24, -0.05]
                "SHY" => 0.002 + u * 0.008,   // [+0.002, +0.010]
                _ => -0.20 + u * 0.25,        // [-0.20, +0.05]
            };
            match factor_unit_for_column(t) {
                FactorReturnUnit::YieldChange => {
                    row_start.push(4.0);
                    row_end.push(4.0 + ret * 100.0);
                }
                FactorReturnUnit::LogReturn => {
                    row_start.push(100.0);
                    row_end.push(100.0 * ret.exp());
                }
                FactorReturnUnit::SimpleReturn => {
                    row_start.push(100.0);
                    row_end.push(100.0 * (1.0 + ret));
                }
            }
        }
        Ok(TimeSeriesMatrix {
            dates: vec![s, e_inc],
            columns: tickers.to_vec(),
            rows: vec![row_start, row_end],
        })
    }
}

use chrono::Datelike;

pub type TransportHandler =
    Arc<dyn Fn(&GenerateContentRequest) -> Result<GenerateContentResponse> + Send + Sync>;

/// Dispatching mock Gemini transport capturing every request for assertions.
pub struct DispatchGeminiTransport {
    handler: TransportHandler,
    pub requests: StdMutex<Vec<GenerateContentRequest>>,
}

impl DispatchGeminiTransport {
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(&GenerateContentRequest) -> Result<GenerateContentResponse> + Send + Sync + 'static,
    {
        Self {
            handler: Arc::new(f),
            requests: StdMutex::new(Vec::new()),
        }
    }

    pub fn standard(selected_event_ids: Vec<String>, shocks: Vec<(&str, f64)>) -> Self {
        let shocks_owned: Vec<(String, f64)> = shocks
            .into_iter()
            .map(|(f, v)| (f.to_string(), v))
            .collect();
        Self::new(move |req| {
            if req.use_google_search {
                return Ok(GenerateContentResponse {
                    text: Some("Grounded current-market stress narrative.".to_string()),
                    usage: UsageTokens {
                        tokens_in: 500,
                        tokens_out: 120,
                        thinking: 0,
                    },
                    grounding_chunks: vec![GroundingWebChunk {
                        uri: "https://example.org/report".to_string(),
                        title: Some("Market Report".to_string()),
                        raw: json!({"web": {"uri": "https://example.org/report", "title": "Market Report"}}),
                    }],
                    ..Default::default()
                });
            }

            if req.response_schema.is_none() {
                // Analog-grounded narrative (no Google Search).
                return Ok(GenerateContentResponse {
                    text: Some("Analog-grounded stress narrative.".to_string()),
                    usage: UsageTokens {
                        tokens_in: 400,
                        tokens_out: 100,
                        thinking: 0,
                    },
                    grounding_chunks: Vec::new(),
                    ..Default::default()
                });
            }

            let schema = req.response_schema.as_ref().unwrap();
            let props = schema.get("properties").and_then(Value::as_object).unwrap();
            if props.contains_key("selected_events") {
                let events_json: Vec<Value> = selected_event_ids
                    .iter()
                    .map(|eid| json!({"event_id": eid, "why_relevant": "analog match"}))
                    .collect();
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "selected_events": events_json,
                            "reasoning": "picked stress analogs"
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }

            if props.contains_key("factor_shocks") {
                let factor_shocks: Vec<Value> = shocks_owned
                    .iter()
                    .map(|(f, v)| json!({"factor": f, "shock": v, "reasoning": format!("shock {f}")}))
                    .collect();
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "factor_shocks": factor_shocks,
                            "periphery_shocks": [],
                            "narrative": "echoed"
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }

            if props.contains_key("scope") {
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "scope": "local",
                            "edits": [],
                            "rejection_reason": null
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }

            if props.contains_key("sub_narratives") {
                return Ok(GenerateContentResponse {
                    text: Some(
                        json!({
                            "sub_narratives": ["Rates spike sharply.", "Tech valuations compress."]
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                });
            }

            Err(NamiError::Internal(
                "unexpected schema in mock transport".to_string(),
            ))
        })
    }

    pub fn call_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub fn captured(&self) -> Vec<GenerateContentRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl GeminiTransport for DispatchGeminiTransport {
    async fn generate_content(
        &self,
        req: &GenerateContentRequest,
    ) -> Result<GenerateContentResponse> {
        self.requests.lock().unwrap().push(req.clone());
        (self.handler)(req)
    }

    async fn verify_ready(&self) -> Result<()> {
        Ok(())
    }
}

/// Configurable JSON cache double supporting hot-LRU toggle and outage injection.
pub struct ConfigurableCache {
    pub inner: InMemoryCache,
    pub hot_lru: bool,
    pub fail_get: AtomicBool,
    pub fail_put: AtomicBool,
    pub get_calls: AtomicUsize,
    pub put_calls: AtomicUsize,
}

impl ConfigurableCache {
    pub fn new(hot_lru: bool) -> Self {
        Self {
            inner: InMemoryCache::new(),
            hot_lru,
            fail_get: AtomicBool::new(false),
            fail_put: AtomicBool::new(false),
            get_calls: AtomicUsize::new(0),
            put_calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl JsonCache for ConfigurableCache {
    async fn get_json(&self, key: &str, ttl_hours: u64) -> Result<Option<Value>> {
        self.get_calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_get.load(Ordering::SeqCst) {
            return Err(NamiError::Unavailable(
                "simulated GCS read outage".to_string(),
            ));
        }
        self.inner.get_json(key, ttl_hours).await
    }

    async fn put_json(&self, key: &str, data: &Value) -> Result<()> {
        self.put_calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_put.load(Ordering::SeqCst) {
            return Err(NamiError::Unavailable(
                "simulated GCS write outage".to_string(),
            ));
        }
        self.inner.put_json(key, data).await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.inner.delete(key).await
    }

    fn uses_hot_lru(&self) -> bool {
        self.hot_lru
    }
}

#[derive(Default)]
pub struct RecordingProgress {
    pub stages: StdMutex<Vec<(String, String)>>,
    pub subsets: StdMutex<Vec<(usize, usize)>>,
    pub cache_hits: StdMutex<Vec<bool>>,
}

impl ProgressSink for RecordingProgress {
    fn stage(&self, stage: &str, status: &str) {
        self.stages
            .lock()
            .unwrap()
            .push((stage.to_string(), status.to_string()));
    }

    fn subset(&self, done: usize, total: usize) {
        self.subsets.lock().unwrap().push((done, total));
    }

    fn cache_hit(&self, hit: bool) {
        self.cache_hits.lock().unwrap().push(hit);
    }
}

pub fn two_stock_portfolio(benchmark: Option<&str>) -> Portfolio {
    let mut h = IndexMap::new();
    h.insert("AAPL".to_string(), 0.6);
    h.insert("MSFT".to_string(), 0.4);
    Portfolio::new(
        "Test Book",
        "Two-stock test book",
        h,
        benchmark.map(ToString::to_string),
    )
    .unwrap()
}

pub fn make_deps(
    market: Arc<MockMarketProvider>,
    scenario_cache: Arc<dyn JsonCache>,
) -> ScenarioEngineDeps {
    ScenarioEngineDeps {
        config: Config {
            beta_lookback_weeks: 104,
            ..Config::default()
        },
        market,
        warm_cache: Arc::new(WarmCache::new(None)),
        scenario_cache,
        decomposition_cache: Arc::new(InMemoryCache::new()),
        single_flight: Arc::new(ScenarioSingleFlight::new()),
    }
}

pub const SNAPSHOT_RETURNS_SCALE: f64 = 0.9;

/// Engine whose warm cache reads a curated snapshot of the latest market date. The snapshot's
/// factor returns are the live ones times [`SNAPSHOT_RETURNS_SCALE`], so every figure shows
/// which of the two sources it was calculated from.
pub async fn make_deps_with_snapshot(
    market: Arc<MockMarketProvider>,
) -> (ScenarioEngineDeps, InMemoryCuratedFactorStore) {
    let mut deps = make_deps(market.clone(), Arc::new(InMemoryCache::new()));
    let lookback_weeks = deps.config.beta_lookback_weeks;
    let mut returns = fetch_factor_returns(market.as_ref(), None, None, Some(lookback_weeks))
        .await
        .unwrap();
    for value in returns.rows.iter_mut().flatten() {
        *value *= SNAPSHOT_RETURNS_SCALE;
    }
    let (covariance, shrinkage_delta) = shrunk_covariance(&returns).unwrap();
    let as_of = snapshot_as_of();
    let bundle = CuratedSnapshotBundle {
        manifest: CuratedManifest {
            schema_version: CURATED_SCHEMA_VERSION.to_string(),
            generated_at: format!("{as_of}T21:15:29Z"),
            as_of_date: as_of,
            published: true,
            lookback_weeks,
            factor_count: returns.n_cols(),
            event_count: 0,
            fred_series_count: 0,
            fred_as_of_date: None,
            jgb_series_count: 0,
            jgb_as_of_date: None,
            factor_universe_version: factor_universe_version().to_string(),
            events_version: "without-events".to_string(),
            market_cache_version: nami_core::MARKET_CACHE_VERSION.to_string(),
            shrinkage_delta: Some(shrinkage_delta),
            cov_condition_number: None,
            cov_min_eigenvalue: None,
            storage_bytes_total: 0,
            artifacts: IndexMap::new(),
            qa: CuratedQaReport {
                passed: true,
                blocking_failures: Vec::new(),
                advisory_warnings: Vec::new(),
                checks: Vec::new(),
            },
        },
        factor_prices_weekly: returns.clone(),
        factor_returns_weekly: returns,
        factor_cov_156w: covariance,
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
    let store = InMemoryCuratedFactorStore::new();
    store.publish_snapshot(&bundle).await.unwrap();
    deps.warm_cache = Arc::new(WarmCache::with_curated_store(Arc::new(store.clone())));
    (deps, store)
}

pub fn snapshot_as_of() -> String {
    latest_market_date().format("%Y-%m-%d").to_string()
}

/// Makes the snapshot's factor returns unreadable and returns what [`repair_snapshot`] needs.
pub fn break_snapshot_returns(store: &InMemoryCuratedFactorStore) -> Vec<u8> {
    let path = snapshot_object_path(&snapshot_as_of(), ARTIFACT_FACTOR_RETURNS_WEEKLY);
    let healthy = store.object_bytes(&path).unwrap();
    store.put_raw_bytes(path, b"{".to_vec());
    healthy
}

/// Makes the snapshot readable again and spares the test the wait before the next try.
pub fn repair_snapshot(
    deps: &ScenarioEngineDeps,
    store: &InMemoryCuratedFactorStore,
    healthy: Vec<u8>,
) {
    let path = snapshot_object_path(&snapshot_as_of(), ARTIFACT_FACTOR_RETURNS_WEEKLY);
    store.put_raw_bytes(path, healthy);
    deps.warm_cache.clear();
}
