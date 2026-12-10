use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

use nami_core::calendar::latest_market_date;
use nami_core::errors::{NamiError, Result};
use nami_core::events::{events_version, load_events, HistoricalEvent};
use nami_core::hashing::event_matrix_cache_key;
use nami_core::matrix::{
    BetaMatrix, CachedEventMatrix, CovarianceMatrix, EventReturnsMatrix, TimeSeriesMatrix,
};
use nami_core::schemas::DisplayFxRatesResponse;
use nami_core::traits::{JsonCache, MarketDataProvider};
use nami_core::universe::{
    factor_name_by_ticker, factor_names, factor_tickers, factor_universe_version,
};
use nami_core::MIN_REGRESSION_WEEKS;

use crate::analogs::{fetch_event_returns_matrix, validate_event_ids};
use crate::marking::fetch_fx_to_usd;

pub const EVENT_MATRIX_CACHE_PREFIX: &str = "event_returns";
pub const EVENT_MATRIX_CACHE_TTL_HOURS: u64 = 24 * 30;
pub const DEFAULT_MIN_COMPLETE_HISTORY_ROWS: usize = 52;
pub const MAX_FACTOR_ENTRIES: usize = 8;
pub const MAX_BENCH_ENTRIES: usize = 32;
pub const HOT_SCENARIO_MAX: usize = 128;
pub const HOT_SCENARIO_TTL_SECONDS: u64 = 1800;

pub const REGIME_INDICATOR_TICKERS: &[&str] = &["^VIX", "^VIX3M", "^TNX"];
pub const DISPLAY_FX_CURRENCIES: &[&str] = &["JPY", "EUR", "GBP"];
pub const DISPLAY_FX_SOURCE: &str = "yfinance (USDJPY=X, EURUSD=X, GBPUSD=X)";

/// Fetch weekly returns for all 26 factors, renaming columns from Yahoo tickers to friendly names.
pub async fn fetch_factor_returns(
    market: &dyn MarketDataProvider,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    lookback_weeks: Option<usize>,
) -> Result<TimeSeriesMatrix> {
    let prices = market
        .fetch_weekly_prices(&factor_tickers(), start, end, lookback_weeks)
        .await?;
    let returns = prices.pct_change_weekly();
    Ok(returns.rename_columns(&factor_name_by_ticker()))
}

/// Drop factor columns with fewer than `min_obs` finite observations (for pre-2019 backdating
/// vintages before `XLC` launched). Returns `(kept_matrix, sorted_dropped_names)`.
pub fn select_vintage_factors(
    factor_returns: &TimeSeriesMatrix,
    min_obs: usize,
) -> (TimeSeriesMatrix, Vec<String>) {
    let mut kept = Vec::with_capacity(factor_returns.n_cols());
    let mut dropped = Vec::new();
    for (ci, name) in factor_returns.columns.iter().enumerate() {
        let count = factor_returns
            .rows
            .iter()
            .filter(|r| r[ci].is_finite())
            .count();
        if count >= min_obs {
            kept.push(name.clone());
        } else {
            dropped.push(name.clone());
        }
    }
    dropped.sort();
    (factor_returns.select_columns(&kept, false), dropped)
}

/// Drop any row containing a NaN, require `>= min_complete_rows` surviving rows, and subtract
/// each column's mean. Used as the Conditional Shapley background matrix.
pub fn demean_factor_history(
    raw: &TimeSeriesMatrix,
    min_complete_rows: usize,
) -> Result<TimeSeriesMatrix> {
    let complete = raw.dropna_any_rows();
    if complete.n_rows() < min_complete_rows || complete.n_cols() == 0 {
        return Err(NamiError::Unavailable(format!(
            "Conditional Shapley background needs >={min_complete_rows} complete rows; got {} after dropna across {} factors.",
            complete.n_rows(),
            raw.n_cols()
        )));
    }

    let n_rows = complete.n_rows() as f64;
    let n_cols = complete.n_cols();
    let mut means = vec![0.0_f64; n_cols];
    for row in &complete.rows {
        for (ci, &v) in row.iter().enumerate() {
            means[ci] += v;
        }
    }
    for m in &mut means {
        *m /= n_rows;
    }

    let rows = complete
        .rows
        .iter()
        .map(|r| r.iter().enumerate().map(|(ci, &v)| v - means[ci]).collect())
        .collect();

    Ok(TimeSeriesMatrix {
        dates: complete.dates,
        columns: complete.columns,
        rows,
    })
}

/// Single market-data round-trip returning `(raw_weekly_factor_returns, demeaned_history_or_none)`.
/// On backdated vintages (`end.is_some()`), drops pre-launch thin factors before demeaning.
pub async fn fetch_factor_returns_with_history(
    market: &dyn MarketDataProvider,
    lookback_weeks: usize,
    end: Option<NaiveDate>,
    min_complete_rows: usize,
) -> Result<(TimeSeriesMatrix, Option<TimeSeriesMatrix>)> {
    let mut raw = fetch_factor_returns(market, None, end, Some(lookback_weeks)).await?;
    if end.is_some() && !raw.is_empty() {
        let (vintage, _dropped) = select_vintage_factors(&raw, MIN_REGRESSION_WEEKS);
        if vintage.n_cols() > 0 {
            raw = vintage;
        }
    }
    let history = demean_factor_history(&raw, min_complete_rows).ok();
    Ok((raw, history))
}

/// Best-effort fetch of weekly regime indicator levels (`^VIX`, `^VIX3M`, `^TNX`).
/// Strictly fail-open: returns `None` on any provider error or empty response.
pub async fn fetch_regime_indicators(
    end: Option<NaiveDate>,
    lookback_weeks: usize,
    market: &dyn MarketDataProvider,
) -> Option<TimeSeriesMatrix> {
    let tickers: Vec<String> = REGIME_INDICATOR_TICKERS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    match market
        .fetch_weekly_prices(&tickers, None, end, Some(lookback_weeks))
        .await
    {
        Ok(mat) if !mat.is_empty() => Some(mat),
        Ok(_) => None,
        Err(err) => {
            tracing::warn!("Regime indicator fetch unavailable ({err}) — continuing without");
            None
        }
    }
}

/// Structural health gate for an event returns matrix: exact event & factor axes,
/// no duplicate axes, matching dimensions, and no entirely-NaN event row.
pub fn healthy_event_matrix(matrix: &EventReturnsMatrix, expected_event_ids: &[String]) -> bool {
    let expected_factors = factor_names();
    if matrix.event_ids != expected_event_ids || matrix.factors != expected_factors {
        return false;
    }
    if matrix.rows.len() != matrix.event_ids.len() {
        return false;
    }
    let unique_events: HashSet<&str> = matrix.event_ids.iter().map(String::as_str).collect();
    if unique_events.len() != matrix.event_ids.len() {
        return false;
    }
    let unique_factors: HashSet<&str> = matrix.factors.iter().map(String::as_str).collect();
    if unique_factors.len() != matrix.factors.len() {
        return false;
    }
    for row in &matrix.rows {
        if row.len() != expected_factors.len() {
            return false;
        }
        if !row.iter().any(|v| v.is_finite()) {
            return false;
        }
    }
    true
}

/// Identify event IDs containing transient provider NaN holes: any factor that was observed
/// (finite) in a chronologically earlier event window (by `start_date`) and is NaN in a later
/// window is provably a provider failure rather than a genuine pre-launch ETF gap.
pub fn transient_hole_events(
    matrix: &EventReturnsMatrix,
    registry: &IndexMap<String, HistoricalEvent>,
) -> Vec<String> {
    if matrix
        .event_ids
        .iter()
        .any(|eid| !registry.contains_key(eid.as_str()))
    {
        return matrix.event_ids.clone();
    }

    let mut chronological: Vec<(usize, &str)> = matrix
        .event_ids
        .iter()
        .enumerate()
        .map(|(idx, eid)| (idx, eid.as_str()))
        .collect();
    chronological.sort_by_key(|(_, eid)| registry[*eid].start_date);

    let mut live = vec![false; matrix.factors.len()];
    let mut hole_events = Vec::new();
    for (row_idx, eid) in chronological {
        let mut has_hole = false;
        for (fi, &val) in matrix.rows[row_idx].iter().enumerate() {
            if val.is_finite() {
                live[fi] = true;
            } else if live[fi] {
                has_hole = true;
            }
        }
        if has_hole {
            hole_events.push(eid.to_string());
        }
    }
    hole_events
}

/// Full-registry persistence gate: structurally healthy AND free of transient NaN holes.
pub fn cacheable_event_matrix(
    matrix: &EventReturnsMatrix,
    registry: &IndexMap<String, HistoricalEvent>,
) -> bool {
    let expected_ids: Vec<String> = registry.keys().cloned().collect();
    healthy_event_matrix(matrix, &expected_ids)
        && transient_hole_events(matrix, registry).is_empty()
}

fn canonical_alpha_bits(alpha: f64) -> u64 {
    if alpha == 0.0 {
        0.0_f64.to_bits()
    } else {
        alpha.to_bits()
    }
}

fn round_4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

type FactorCacheKey = (usize, NaiveDate);
type BenchCacheKey = (String, NaiveDate, usize, u64);

/// Process-lifetime in-memory warm cache suite covering all 7 universe/hot caches plus
/// optional 30-day persistent storage for the full historical event returns matrix.
pub struct WarmCache {
    // 1. Single-flight factor returns + demeaned history cache (FIFO, max 8)
    factor_cache: StdRwLock<IndexMap<FactorCacheKey, (TimeSeriesMatrix, TimeSeriesMatrix)>>,
    factor_fetch_lock: AsyncMutex<()>,

    // 2. Ledoit-Wolf shrunk covariance cache (FIFO, max 8)
    cov_cache: StdRwLock<IndexMap<FactorCacheKey, (CovarianceMatrix, f64)>>,
    cov_fetch_lock: AsyncMutex<()>,

    // 3. 30-day event returns matrix cache (single-flight for full matrix only)
    event_cache: StdRwLock<HashMap<String, EventReturnsMatrix>>,
    event_fetch_lock: AsyncMutex<()>,
    event_persistent_cache: Option<Arc<dyn JsonCache>>,

    // 4. Single-flight regime indicators cache (^VIX, ^VIX3M, ^TNX)
    regime_cache: StdRwLock<HashMap<FactorCacheKey, TimeSeriesMatrix>>,
    regime_fetch_lock: AsyncMutex<()>,

    // 5. Single-flight display FX rates cache (JPY, EUR, GBP)
    fx_display_cache: StdRwLock<HashMap<NaiveDate, DisplayFxRatesResponse>>,
    fx_display_fetch_lock: AsyncMutex<()>,

    // 6. Benchmark betas LRU(32)
    bench_betas_cache: StdMutex<IndexMap<BenchCacheKey, BetaMatrix>>,

    // 7. Hot scenario cache LRU(128, 1800s TTL)
    hot_scenario_cache: StdMutex<IndexMap<String, (Instant, Value)>>,
}

impl Default for WarmCache {
    fn default() -> Self {
        Self::new(None)
    }
}

impl WarmCache {
    pub fn new(event_persistent_cache: Option<Arc<dyn JsonCache>>) -> Self {
        Self {
            factor_cache: StdRwLock::new(IndexMap::new()),
            factor_fetch_lock: AsyncMutex::new(()),
            cov_cache: StdRwLock::new(IndexMap::new()),
            cov_fetch_lock: AsyncMutex::new(()),
            event_cache: StdRwLock::new(HashMap::new()),
            event_fetch_lock: AsyncMutex::new(()),
            event_persistent_cache,
            regime_cache: StdRwLock::new(HashMap::new()),
            regime_fetch_lock: AsyncMutex::new(()),
            fx_display_cache: StdRwLock::new(HashMap::new()),
            fx_display_fetch_lock: AsyncMutex::new(()),
            bench_betas_cache: StdMutex::new(IndexMap::new()),
            hot_scenario_cache: StdMutex::new(IndexMap::new()),
        }
    }

    // -----------------------------------------------------------------------
    // 1. Single-flight factor returns with history
    // -----------------------------------------------------------------------

    pub async fn get_factor_returns_with_history(
        &self,
        lookback_weeks: usize,
        market: &dyn MarketDataProvider,
    ) -> Result<(TimeSeriesMatrix, Option<TimeSeriesMatrix>)> {
        self.get_factor_returns_with_history_for_date(lookback_weeks, latest_market_date(), market)
            .await
    }

    pub async fn get_factor_returns_with_history_for_date(
        &self,
        lookback_weeks: usize,
        market_date: NaiveDate,
        market: &dyn MarketDataProvider,
    ) -> Result<(TimeSeriesMatrix, Option<TimeSeriesMatrix>)> {
        let key = (lookback_weeks, market_date);
        {
            let guard = self.factor_cache.read().expect("factor cache read");
            if let Some((raw, hist)) = guard.get(&key) {
                return Ok((raw.clone(), Some(hist.clone())));
            }
        }

        let _flight = self.factor_fetch_lock.lock().await;
        {
            let guard = self.factor_cache.read().expect("factor cache read");
            if let Some((raw, hist)) = guard.get(&key) {
                return Ok((raw.clone(), Some(hist.clone())));
            }
        }

        let (raw, history_opt) = fetch_factor_returns_with_history(
            market,
            lookback_weeks,
            None,
            DEFAULT_MIN_COMPLETE_HISTORY_ROWS,
        )
        .await?;

        // NEVER cache degraded `(raw, None)` results!
        if let Some(ref hist) = history_opt {
            let mut guard = self.factor_cache.write().expect("factor cache write");
            let stale_keys: Vec<FactorCacheKey> = guard
                .keys()
                .copied()
                .filter(|k| k.0 == lookback_weeks && *k != key)
                .collect();
            for stale in stale_keys {
                guard.shift_remove(&stale);
            }
            if !guard.contains_key(&key) && guard.len() >= MAX_FACTOR_ENTRIES {
                guard.shift_remove_index(0);
            }
            guard.insert(key, (raw.clone(), hist.clone()));
        }

        Ok((raw, history_opt))
    }

    // -----------------------------------------------------------------------
    // 2. Shrunk covariance cache
    // -----------------------------------------------------------------------

    pub async fn get_factor_covariance<F>(
        &self,
        lookback_weeks: usize,
        market: &dyn MarketDataProvider,
        compute_cov: F,
    ) -> Result<(CovarianceMatrix, f64)>
    where
        F: FnOnce(&TimeSeriesMatrix) -> Result<(CovarianceMatrix, f64)>,
    {
        self.get_factor_covariance_for_date(
            lookback_weeks,
            latest_market_date(),
            market,
            compute_cov,
        )
        .await
    }

    pub async fn get_factor_covariance_for_date<F>(
        &self,
        lookback_weeks: usize,
        market_date: NaiveDate,
        market: &dyn MarketDataProvider,
        compute_cov: F,
    ) -> Result<(CovarianceMatrix, f64)>
    where
        F: FnOnce(&TimeSeriesMatrix) -> Result<(CovarianceMatrix, f64)>,
    {
        let key = (lookback_weeks, market_date);
        {
            let guard = self.cov_cache.read().expect("cov cache read");
            if let Some(hit) = guard.get(&key) {
                return Ok(hit.clone());
            }
        }

        let _flight = self.cov_fetch_lock.lock().await;
        {
            let guard = self.cov_cache.read().expect("cov cache read");
            if let Some(hit) = guard.get(&key) {
                return Ok(hit.clone());
            }
        }

        let (factor_returns, _history) = self
            .get_factor_returns_with_history_for_date(lookback_weeks, market_date, market)
            .await?;
        let (cov, delta) = compute_cov(&factor_returns)?;

        {
            let mut guard = self.cov_cache.write().expect("cov cache write");
            if !guard.contains_key(&key) && guard.len() >= MAX_FACTOR_ENTRIES {
                guard.shift_remove_index(0);
            }
            guard.insert(key, (cov.clone(), delta));
        }

        Ok((cov, delta))
    }

    // -----------------------------------------------------------------------
    // 3. 30-day event returns matrix cache
    // -----------------------------------------------------------------------

    fn remember_event_matrix(&self, key: String, matrix: EventReturnsMatrix) {
        let mut guard = self.event_cache.write().expect("event cache write");
        guard.clear();
        guard.insert(key, matrix);
    }

    async fn read_persistent_event_matrix(
        &self,
        key: &str,
        registry: &IndexMap<String, HistoricalEvent>,
    ) -> Option<EventReturnsMatrix> {
        let cache = self.event_persistent_cache.as_ref()?;
        let val = cache
            .get_json(key, EVENT_MATRIX_CACHE_TTL_HOURS)
            .await
            .ok()??;
        let payload: CachedEventMatrix = serde_json::from_value(val).ok()?;
        let matrix = EventReturnsMatrix::from_cache_payload(payload)?;
        // Re-gate on read: reject structural drift AND transient provider holes.
        if !cacheable_event_matrix(&matrix, registry) {
            return None;
        }
        self.remember_event_matrix(key.to_string(), matrix.clone());
        Some(matrix)
    }

    /// Return the complete event matrix ONLY when already process- or GCS-cached.
    /// Never acquires the full-matrix fetch lock and never triggers live network calls.
    pub async fn get_cached_event_returns_matrix(&self) -> Option<EventReturnsMatrix> {
        let registry = load_events().ok()?;
        let events_ver = events_version().ok()?;
        self.get_cached_event_returns_matrix_for_registry(registry, events_ver)
            .await
    }

    pub async fn get_cached_event_returns_matrix_for_registry(
        &self,
        registry: &IndexMap<String, HistoricalEvent>,
        events_ver: &str,
    ) -> Option<EventReturnsMatrix> {
        let key = event_matrix_cache_key(events_ver, factor_universe_version());
        {
            let guard = self.event_cache.read().expect("event cache read");
            if let Some(hit) = guard.get(&key) {
                return Some(hit.clone());
            }
        }
        self.read_persistent_event_matrix(&key, registry).await
    }

    /// Single-flight getter for the complete historical event returns matrix.
    /// Checks process cache -> 30d persistent cache -> live fetch. Rejects malformed
    /// matrices outright and refuses to memoize/persist matrices with transient NaN holes.
    pub async fn get_event_returns_matrix(
        &self,
        market: &dyn MarketDataProvider,
    ) -> Result<EventReturnsMatrix> {
        let registry = load_events()?;
        let events_ver = events_version()?;
        self.get_event_returns_matrix_for_registry(registry, events_ver, market)
            .await
    }

    pub async fn get_event_returns_matrix_for_registry(
        &self,
        registry: &IndexMap<String, HistoricalEvent>,
        events_ver: &str,
        market: &dyn MarketDataProvider,
    ) -> Result<EventReturnsMatrix> {
        let key = event_matrix_cache_key(events_ver, factor_universe_version());
        let event_ids: Vec<String> = registry.keys().cloned().collect();

        {
            let guard = self.event_cache.read().expect("event cache read");
            if let Some(hit) = guard.get(&key) {
                return Ok(hit.clone());
            }
        }

        let _flight = self.event_fetch_lock.lock().await;
        {
            let guard = self.event_cache.read().expect("event cache read");
            if let Some(hit) = guard.get(&key) {
                return Ok(hit.clone());
            }
        }

        if let Some(persistent) = self.read_persistent_event_matrix(&key, registry).await {
            return Ok(persistent);
        }

        let matrix = fetch_event_returns_matrix(&event_ids, registry, market).await?;
        if !healthy_event_matrix(&matrix, &event_ids) {
            return Err(NamiError::Unavailable(
                "Fetched event-return matrix is incomplete or malformed".to_string(),
            ));
        }

        let holes = transient_hole_events(&matrix, registry);
        if !holes.is_empty() {
            tracing::warn!(
                "Event-return matrix has transient provider gaps for {} — serving uncached",
                holes.join(", ")
            );
            return Ok(matrix);
        }

        self.remember_event_matrix(key.clone(), matrix.clone());
        if let Some(ref cache) = self.event_persistent_cache {
            if let Ok(val) = serde_json::to_value(matrix.to_cache_payload()) {
                let _ = cache.put_json(&key, &val).await;
            }
        }

        Ok(matrix)
    }

    /// Reuse the cached full event matrix when present; otherwise fetch ONLY the requested
    /// `event_ids`. Deliberately opts OUT of the full-matrix fetch lock and validates
    /// `event_ids` against `registry` BEFORE consulting the cache (preserving backdating guards).
    pub async fn get_selected_event_returns_matrix(
        &self,
        event_ids: &[String],
        registry: &IndexMap<String, HistoricalEvent>,
        market: &dyn MarketDataProvider,
    ) -> Result<EventReturnsMatrix> {
        let full_reg = load_events().ok();
        let events_ver = events_version().ok();
        self.get_selected_event_returns_matrix_with_cache_context(
            event_ids, registry, full_reg, events_ver, market,
        )
        .await
    }

    pub async fn get_selected_event_returns_matrix_with_cache_context(
        &self,
        event_ids: &[String],
        registry: &IndexMap<String, HistoricalEvent>,
        full_registry_for_cache: Option<&IndexMap<String, HistoricalEvent>>,
        events_ver_for_cache: Option<&str>,
        market: &dyn MarketDataProvider,
    ) -> Result<EventReturnsMatrix> {
        // Validate non-empty, duplicates, and registry membership BEFORE touching the cache!
        validate_event_ids(event_ids, registry)?;

        if let (Some(full_reg), Some(ver)) = (full_registry_for_cache, events_ver_for_cache) {
            if let Some(full) = self
                .get_cached_event_returns_matrix_for_registry(full_reg, ver)
                .await
            {
                if let Some(subset) = full.subset_events(event_ids) {
                    return Ok(subset);
                }
            }
        }

        let matrix = fetch_event_returns_matrix(event_ids, registry, market).await?;
        if !healthy_event_matrix(&matrix, event_ids) {
            return Err(NamiError::Unavailable(
                "Fetched event-return matrix is incomplete or malformed".to_string(),
            ));
        }
        Ok(matrix)
    }

    // -----------------------------------------------------------------------
    // 4. Single-flight regime indicators cache (^VIX, ^VIX3M, ^TNX)
    // -----------------------------------------------------------------------

    pub async fn get_regime_indicators(
        &self,
        lookback_weeks: usize,
        market: &dyn MarketDataProvider,
    ) -> Option<TimeSeriesMatrix> {
        self.get_regime_indicators_for_date(lookback_weeks, latest_market_date(), market)
            .await
    }

    pub async fn get_regime_indicators_for_date(
        &self,
        lookback_weeks: usize,
        market_date: NaiveDate,
        market: &dyn MarketDataProvider,
    ) -> Option<TimeSeriesMatrix> {
        let key = (lookback_weeks, market_date);
        {
            let guard = self.regime_cache.read().expect("regime cache read");
            if let Some(hit) = guard.get(&key) {
                return Some(hit.clone());
            }
        }

        let _flight = self.regime_fetch_lock.lock().await;
        {
            let guard = self.regime_cache.read().expect("regime cache read");
            if let Some(hit) = guard.get(&key) {
                return Some(hit.clone());
            }
        }

        let prices = fetch_regime_indicators(None, lookback_weeks, market).await;
        if let Some(ref mat) = prices {
            if !mat.is_empty() {
                let mut guard = self.regime_cache.write().expect("regime cache write");
                guard.clear();
                guard.insert(key, mat.clone());
            }
        }
        prices
    }

    // -----------------------------------------------------------------------
    // 5. Single-flight display FX rates cache (JPY, EUR, GBP)
    // -----------------------------------------------------------------------

    pub async fn get_display_fx_rates(
        &self,
        as_of: Option<NaiveDate>,
        market: &dyn MarketDataProvider,
    ) -> DisplayFxRatesResponse {
        let target_day = as_of.unwrap_or_else(latest_market_date);
        {
            let guard = self.fx_display_cache.read().expect("fx display read");
            if let Some(hit) = guard.get(&target_day) {
                return hit.clone();
            }
        }

        let _flight = self.fx_display_fetch_lock.lock().await;
        {
            let guard = self.fx_display_cache.read().expect("fx display read");
            if let Some(hit) = guard.get(&target_day) {
                return hit.clone();
            }
        }

        let payload = build_display_fx_payload(target_day, market).await;
        // Never cache empty `rates` on full outage!
        if !payload.rates.is_empty() {
            let mut guard = self.fx_display_cache.write().expect("fx display write");
            guard.clear();
            guard.insert(target_day, payload.clone());
        }
        payload
    }

    // -----------------------------------------------------------------------
    // 6. Benchmark betas LRU(32)
    // -----------------------------------------------------------------------

    pub fn get_cached_benchmark_betas(
        &self,
        benchmark_ticker: &str,
        market_date: NaiveDate,
        lookback_weeks: usize,
        alpha: f64,
    ) -> Option<BetaMatrix> {
        let key = (
            benchmark_ticker.to_ascii_uppercase(),
            market_date,
            lookback_weeks,
            canonical_alpha_bits(alpha),
        );
        let mut guard = self.bench_betas_cache.lock().expect("bench cache lock");
        let val = guard.shift_remove(&key)?;
        guard.insert(key, val.clone());
        Some(val)
    }

    pub fn remember_benchmark_betas(
        &self,
        benchmark_ticker: &str,
        market_date: NaiveDate,
        lookback_weeks: usize,
        alpha: f64,
        betas: BetaMatrix,
    ) {
        let key = (
            benchmark_ticker.to_ascii_uppercase(),
            market_date,
            lookback_weeks,
            canonical_alpha_bits(alpha),
        );
        let mut guard = self.bench_betas_cache.lock().expect("bench cache lock");
        guard.shift_remove(&key);
        guard.insert(key, betas);
        while guard.len() > MAX_BENCH_ENTRIES {
            guard.shift_remove_index(0);
        }
    }

    // -----------------------------------------------------------------------
    // 7. Hot scenario cache LRU(128, 1800s TTL)
    // -----------------------------------------------------------------------

    pub fn get_hot_scenario(&self, key: &str) -> Option<Value> {
        let now = Instant::now();
        let mut guard = self.hot_scenario_cache.lock().expect("hot scenario lock");
        let (expires_at, payload) = guard.shift_remove(key)?;
        if now >= expires_at {
            return None;
        }
        guard.insert(key.to_string(), (expires_at, payload.clone()));
        Some(payload)
    }

    pub fn put_hot_scenario(&self, key: impl Into<String>, payload: Value) {
        self.put_hot_scenario_with_ttl(key, payload, Duration::from_secs(HOT_SCENARIO_TTL_SECONDS));
    }

    pub fn put_hot_scenario_with_ttl(&self, key: impl Into<String>, payload: Value, ttl: Duration) {
        let key = key.into();
        let expires_at = Instant::now() + ttl;
        let mut guard = self.hot_scenario_cache.lock().expect("hot scenario lock");
        guard.shift_remove(&key);
        guard.insert(key, (expires_at, payload));
        while guard.len() > HOT_SCENARIO_MAX {
            guard.shift_remove_index(0);
        }
    }

    /// Best-effort startup warm of factor returns (never fails startup).
    pub async fn warm(&self, lookback_weeks: usize, market: &dyn MarketDataProvider) {
        let _ = self
            .get_factor_returns_with_history(lookback_weeks, market)
            .await;
    }

    /// Drop all 7 in-process caches.
    pub fn clear(&self) {
        self.factor_cache.write().expect("factor cache").clear();
        self.cov_cache.write().expect("cov cache").clear();
        self.event_cache.write().expect("event cache").clear();
        self.regime_cache.write().expect("regime cache").clear();
        self.fx_display_cache.write().expect("fx cache").clear();
        self.bench_betas_cache.lock().expect("bench cache").clear();
        self.hot_scenario_cache.lock().expect("hot cache").clear();
    }
}

async fn build_display_fx_payload(
    target_day: NaiveDate,
    market: &dyn MarketDataProvider,
) -> DisplayFxRatesResponse {
    let all_ccys: Vec<String> = DISPLAY_FX_CURRENCIES
        .iter()
        .map(|s| (*s).to_string())
        .collect();

    let fx: IndexMap<String, (f64, NaiveDate)> =
        match fetch_fx_to_usd(&all_ccys, target_day, market).await {
            Ok(map) => map,
            Err(batch_err) => {
                // Degrade to per-currency probe so one missing/stale pair doesn't hide others.
                let mut partial = IndexMap::new();
                for &ccy in DISPLAY_FX_CURRENCIES {
                    if let Ok(single) =
                        fetch_fx_to_usd(&[ccy.to_string()], target_day, market).await
                    {
                        if let Some(&entry) = single.get(ccy) {
                            partial.insert(ccy.to_string(), entry);
                        }
                    }
                }
                if partial.is_empty() {
                    tracing::warn!(
                        "Display FX rate fetch unavailable for {}: {batch_err}",
                        target_day.format("%Y-%m-%d")
                    );
                }
                partial
            }
        };

    let mut rates = IndexMap::new();
    let mut as_of = IndexMap::new();
    for &ccy in DISPLAY_FX_CURRENCIES {
        if let Some(&(usd_per_unit, fx_date)) = fx.get(ccy) {
            if usd_per_unit > 0.0 && usd_per_unit.is_finite() {
                rates.insert(ccy.to_string(), round_4(1.0 / usd_per_unit));
                as_of.insert(ccy.to_string(), fx_date.format("%Y-%m-%d").to_string());
            }
        }
    }

    DisplayFxRatesResponse {
        base: "USD".to_string(),
        rates,
        as_of,
        source: DISPLAY_FX_SOURCE.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcs_cache::InMemoryCache;
    use async_trait::async_trait;
    use chrono::Duration as ChronoDuration;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn make_weekly_factor_prices(n_weeks: usize, start: NaiveDate) -> TimeSeriesMatrix {
        let tickers = factor_tickers();
        let dates: Vec<NaiveDate> = (0..n_weeks)
            .map(|i| start + ChronoDuration::days((i as i64) * 7))
            .collect();
        let rows: Vec<Vec<f64>> = (0..n_weeks)
            .map(|i| {
                tickers
                    .iter()
                    .enumerate()
                    .map(|(c, _)| 100.0 + (i as f64) * (0.5 + 0.01 * (c as f64)))
                    .collect()
            })
            .collect();
        TimeSeriesMatrix {
            dates,
            columns: tickers,
            rows,
        }
    }

    struct FactorStubMarket {
        weekly_calls: Arc<AtomicUsize>,
        degrade_first: bool,
        delay_ms: u64,
    }

    #[async_trait]
    impl MarketDataProvider for FactorStubMarket {
        async fn fetch_weekly_prices(
            &self,
            _tickers: &[String],
            _start: Option<NaiveDate>,
            _end: Option<NaiveDate>,
            _lookback_weeks: Option<usize>,
        ) -> Result<TimeSeriesMatrix> {
            let n = self.weekly_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }
            if self.degrade_first && n == 1 {
                // Only 10 weeks -> fewer than 52 complete rows -> history == None (degraded)
                Ok(make_weekly_factor_prices(10, d(2025, 1, 6)))
            } else {
                Ok(make_weekly_factor_prices(60, d(2024, 1, 1)))
            }
        }

        async fn fetch_daily_prices(
            &self,
            _tickers: &[String],
            _start: Option<NaiveDate>,
            _end: Option<NaiveDate>,
            _lookback_days: Option<usize>,
            _auto_adjust: bool,
        ) -> Result<TimeSeriesMatrix> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn factor_cache_never_memoizes_degraded_history_and_is_single_flight() {
        let wc = Arc::new(WarmCache::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let market = FactorStubMarket {
            weekly_calls: calls.clone(),
            degrade_first: true,
            delay_ms: 0,
        };
        let md = d(2026, 5, 29);

        let (_, hist1) = wc
            .get_factor_returns_with_history_for_date(156, md, &market)
            .await
            .unwrap();
        assert!(hist1.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Second call retries because degraded result was NOT cached
        let (_, hist2) = wc
            .get_factor_returns_with_history_for_date(156, md, &market)
            .await
            .unwrap();
        assert!(hist2.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Third call hits cache
        let (_, hist3) = wc
            .get_factor_returns_with_history_for_date(156, md, &market)
            .await
            .unwrap();
        assert!(hist3.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Single-flight under concurrency on a fresh cache
        wc.clear();
        let conc_calls = Arc::new(AtomicUsize::new(0));
        let slow_market = Arc::new(FactorStubMarket {
            weekly_calls: conc_calls.clone(),
            degrade_first: false,
            delay_ms: 40,
        });
        let mut handles = Vec::new();
        for _ in 0..4 {
            let w = wc.clone();
            let m = slow_market.clone();
            handles.push(tokio::spawn(async move {
                w.get_factor_returns_with_history_for_date(156, md, m.as_ref())
                    .await
                    .unwrap()
            }));
        }
        for h in handles {
            let (_, hist) = h.await.unwrap();
            assert!(hist.is_some());
        }
        assert_eq!(conc_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn covariance_cache_memoizes_closure_and_evicts_fifo_at_8() {
        let wc = WarmCache::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let market = FactorStubMarket {
            weekly_calls: calls.clone(),
            degrade_first: false,
            delay_ms: 0,
        };
        let cov_runs = Arc::new(AtomicUsize::new(0));

        for i in 0..9_usize {
            let day = d(2026, 5, 1) + ChronoDuration::days(i as i64);
            let cr = cov_runs.clone();
            let (_cov, delta) = wc
                .get_factor_covariance_for_date(156, day, &market, move |raw| {
                    cr.fetch_add(1, Ordering::SeqCst);
                    Ok((
                        CovarianceMatrix {
                            factors: raw.columns.clone(),
                            data: vec![vec![0.0; raw.n_cols()]; raw.n_cols()],
                        },
                        0.25,
                    ))
                })
                .await
                .unwrap();
            assert!((delta - 0.25).abs() < 1e-12);
        }
        assert_eq!(cov_runs.load(Ordering::SeqCst), 9);

        // Latest day (i=8) is still cached -> 0 new closure invocations
        let cr = cov_runs.clone();
        wc.get_factor_covariance_for_date(156, d(2026, 5, 9), &market, move |_| {
            cr.fetch_add(1, Ordering::SeqCst);
            unreachable!("should be cached");
        })
        .await
        .unwrap();
        assert_eq!(cov_runs.load(Ordering::SeqCst), 9);

        // Oldest day (i=0) was FIFO-evicted when 9th entry was inserted -> recomputes
        let cr = cov_runs.clone();
        wc.get_factor_covariance_for_date(156, d(2026, 5, 1), &market, move |raw| {
            cr.fetch_add(1, Ordering::SeqCst);
            Ok((
                CovarianceMatrix {
                    factors: raw.columns.clone(),
                    data: vec![vec![0.0; raw.n_cols()]; raw.n_cols()],
                },
                0.30,
            ))
        })
        .await
        .unwrap();
        assert_eq!(cov_runs.load(Ordering::SeqCst), 10);
    }

    fn two_event_registry() -> IndexMap<String, HistoricalEvent> {
        // Deliberately NON-chronological insertion order (2020 before 2018) so monotonicity
        // sorting by start_date is genuinely exercised.
        let mut reg = IndexMap::new();
        reg.insert(
            "covid-crash-2020".to_string(),
            HistoricalEvent {
                id: "covid-crash-2020".to_string(),
                name: "COVID".to_string(),
                start_date: d(2020, 2, 19),
                end_date: d(2020, 3, 23),
                tags: vec!["pandemic".to_string()],
                description: "desc".to_string(),
            },
        );
        reg.insert(
            "q4-trade-war-2018".to_string(),
            HistoricalEvent {
                id: "q4-trade-war-2018".to_string(),
                name: "Q4 2018".to_string(),
                start_date: d(2018, 10, 1),
                end_date: d(2018, 12, 24),
                tags: vec!["trade-war".to_string()],
                description: "desc".to_string(),
            },
        );
        reg
    }

    struct EventStubMarket {
        calls: Arc<AtomicUsize>,
        transient_hole_on_first_pass: bool,
    }

    #[async_trait]
    impl MarketDataProvider for EventStubMarket {
        async fn fetch_weekly_prices(
            &self,
            _tickers: &[String],
            _start: Option<NaiveDate>,
            _end: Option<NaiveDate>,
            _lookback_weeks: Option<usize>,
        ) -> Result<TimeSeriesMatrix> {
            unreachable!()
        }

        async fn fetch_daily_prices(
            &self,
            tickers: &[String],
            start: Option<NaiveDate>,
            end: Option<NaiveDate>,
            _lookback_days: Option<usize>,
            _auto_adjust: bool,
        ) -> Result<TimeSeriesMatrix> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let s = start.unwrap();
            let e = end.unwrap();
            let is_2020 = s == d(2020, 2, 19);
            let mut cols = Vec::new();
            let mut r0 = Vec::new();
            let mut r1 = Vec::new();
            for t in tickers {
                if self.transient_hole_on_first_pass && n <= 2 {
                    // First pass: GLD traded in 2018, missing in 2020 -> transient hole!
                    if t == "GLD" && is_2020 {
                        continue;
                    }
                } else {
                    // Healthy pass: GLD missing in 2018 only -> genuine pre-launch gap!
                    if t == "GLD" && !is_2020 {
                        continue;
                    }
                }
                cols.push(t.clone());
                r0.push(100.0);
                r1.push(95.0);
            }
            Ok(TimeSeriesMatrix {
                dates: vec![s, e - ChronoDuration::days(1)],
                columns: cols,
                rows: vec![r0, r1],
            })
        }
    }

    #[tokio::test]
    async fn event_matrix_rejects_transient_holes_but_persists_pre_launch_gaps_and_reuses_selected()
    {
        let reg = two_event_registry();
        let persistent = Arc::new(InMemoryCache::new());
        let wc = WarmCache::new(Some(persistent.clone()));
        let calls = Arc::new(AtomicUsize::new(0));
        let market = EventStubMarket {
            calls: calls.clone(),
            transient_hole_on_first_pass: true,
        };

        // Pass 1: transient hole in 2020 GLD -> served uncached, NOT persisted to GCS!
        let m1 = wc
            .get_event_returns_matrix_for_registry(&reg, "ev-v1", &market)
            .await
            .unwrap();
        let gld_idx = m1.factors.iter().position(|f| f == "GLD").unwrap();
        assert!(m1.rows[0][gld_idx].is_nan());
        assert_eq!(persistent.len(), 0);

        // Pass 2: heals with genuine pre-launch gap in 2018 GLD -> memoized AND persisted!
        let m2 = wc
            .get_event_returns_matrix_for_registry(&reg, "ev-v1", &market)
            .await
            .unwrap();
        assert!(m2.rows[0][gld_idx].is_finite());
        assert!(m2.rows[1][gld_idx].is_nan());
        assert_eq!(persistent.len(), 1);
        let calls_after_heal = calls.load(Ordering::SeqCst);

        // Clear process cache -> reloads from persistent cache with ZERO live calls!
        wc.clear();
        let m3 = wc
            .get_event_returns_matrix_for_registry(&reg, "ev-v1", &market)
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), calls_after_heal);
        assert_eq!(m3.event_ids, m2.event_ids);

        // Selected events reuse cache in exact requested order and enforce registry BEFORE cache!
        let mut filtered_reg = IndexMap::new();
        filtered_reg.insert(
            "q4-trade-war-2018".to_string(),
            reg["q4-trade-war-2018"].clone(),
        );
        // Backdated look-ahead guard: covid-crash-2020 not in filtered_reg -> rejected!
        let err = wc
            .get_selected_event_returns_matrix_with_cache_context(
                &["covid-crash-2020".to_string()],
                &filtered_reg,
                Some(&reg),
                Some("ev-v1"),
                &market,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::Validation(_)));

        // Valid selected subset served from cache with ZERO live calls in requested order!
        let selected = vec![
            "q4-trade-war-2018".to_string(),
            "covid-crash-2020".to_string(),
        ];
        let sub = wc
            .get_selected_event_returns_matrix_with_cache_context(
                &selected,
                &reg,
                Some(&reg),
                Some("ev-v1"),
                &market,
            )
            .await
            .unwrap();
        assert_eq!(sub.event_ids, selected);
        assert_eq!(calls.load(Ordering::SeqCst), calls_after_heal);

        // Poisoned persistent blob (transient hole) is rejected on read and self-healed!
        let key = event_matrix_cache_key("ev-v1", factor_universe_version());
        persistent.put_sync(key, serde_json::to_value(m1.to_cache_payload()).unwrap());
        wc.clear();
        assert!(wc
            .get_cached_event_returns_matrix_for_registry(&reg, "ev-v1")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn display_fx_degrades_per_currency_and_never_caches_empty() {
        struct PartialFxMarket {
            calls: Arc<AtomicUsize>,
            fail_all: bool,
        }
        #[async_trait]
        impl MarketDataProvider for PartialFxMarket {
            async fn fetch_weekly_prices(
                &self,
                _tickers: &[String],
                _start: Option<NaiveDate>,
                _end: Option<NaiveDate>,
                _lookback_weeks: Option<usize>,
            ) -> Result<TimeSeriesMatrix> {
                unreachable!()
            }
            async fn fetch_daily_prices(
                &self,
                tickers: &[String],
                _start: Option<NaiveDate>,
                _end: Option<NaiveDate>,
                _lookback_days: Option<usize>,
                _auto_adjust: bool,
            ) -> Result<TimeSeriesMatrix> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.fail_all {
                    return Err(NamiError::Unavailable("outage".to_string()));
                }
                // Batch fails because GBPUSD=X is missing; single JPY/EUR probes succeed!
                if tickers.iter().any(|t| t == "GBPUSD=X") {
                    return Err(NamiError::Unavailable("GBP down".to_string()));
                }
                let mut cols = Vec::new();
                let mut vals = Vec::new();
                for t in tickers {
                    cols.push(t.clone());
                    vals.push(if t == "USDJPY=X" { 155.12345 } else { 1.08 });
                }
                Ok(TimeSeriesMatrix {
                    dates: vec![d(2026, 5, 29)],
                    columns: cols,
                    rows: vec![vals],
                })
            }
        }

        let wc = WarmCache::default();
        let c_fail = Arc::new(AtomicUsize::new(0));
        let empty_resp = wc
            .get_display_fx_rates(
                Some(d(2026, 5, 29)),
                &PartialFxMarket {
                    calls: c_fail.clone(),
                    fail_all: true,
                },
            )
            .await;
        assert!(empty_resp.rates.is_empty());

        // Because empty rates were NOT cached, a healthy/partial market now populates it!
        let c_ok = Arc::new(AtomicUsize::new(0));
        let partial_resp = wc
            .get_display_fx_rates(
                Some(d(2026, 5, 29)),
                &PartialFxMarket {
                    calls: c_ok.clone(),
                    fail_all: false,
                },
            )
            .await;
        assert_eq!(partial_resp.base, "USD");
        assert!((partial_resp.rates["JPY"] - 155.1235).abs() < 1e-9);
        assert!((partial_resp.rates["EUR"] - round_4(1.0 / 1.08)).abs() < 1e-9);
        assert!(!partial_resp.rates.contains_key("GBP"));

        // Subsequent call hits cache with zero new calls!
        let before = c_ok.load(Ordering::SeqCst);
        let cached = wc
            .get_display_fx_rates(
                Some(d(2026, 5, 29)),
                &PartialFxMarket {
                    calls: c_ok.clone(),
                    fail_all: true,
                },
            )
            .await;
        assert_eq!(c_ok.load(Ordering::SeqCst), before);
        assert_eq!(cached, partial_resp);
    }

    #[test]
    fn benchmark_betas_and_hot_scenario_lrus_evict_and_expire() {
        let wc = WarmCache::default();
        let md = d(2026, 5, 29);
        let mk_beta = |name: &str| BetaMatrix {
            tickers: vec![name.to_string()],
            factors: vec!["SPY".to_string()],
            rows: vec![vec![1.0]],
        };

        for i in 0..33_usize {
            wc.remember_benchmark_betas(&format!("B{i}"), md, 156, 0.1, mk_beta(&format!("B{i}")));
        }
        // B0 evicted (LRU size 32), case-insensitive lookup works on b1
        assert!(wc.get_cached_benchmark_betas("B0", md, 156, 0.1).is_none());
        // Touching b1 promotes it to MRU so adding B33 evicts B2, NOT b1!
        assert!(wc.get_cached_benchmark_betas("b1", md, 156, 0.1).is_some());
        wc.remember_benchmark_betas("B33", md, 156, 0.1, mk_beta("B33"));
        assert!(wc.get_cached_benchmark_betas("B1", md, 156, 0.1).is_some());
        assert!(wc.get_cached_benchmark_betas("B2", md, 156, 0.1).is_none());

        // Hot scenario TTL expiry & LRU
        wc.put_hot_scenario_with_ttl("expired", serde_json::json!({"a": 1}), Duration::ZERO);
        assert!(wc.get_hot_scenario("expired").is_none());

        for i in 0..130_usize {
            wc.put_hot_scenario(format!("k{i}"), serde_json::json!({"i": i}));
        }
        assert!(wc.get_hot_scenario("k0").is_none());
        assert!(wc.get_hot_scenario("k1").is_none());
        // Touching k2 promotes it to MRU so adding k130 evicts k3, NOT k2!
        assert_eq!(wc.get_hot_scenario("k2"), Some(serde_json::json!({"i": 2})));
        wc.put_hot_scenario("k130", serde_json::json!({"i": 130}));
        assert_eq!(wc.get_hot_scenario("k2"), Some(serde_json::json!({"i": 2})));
        assert!(wc.get_hot_scenario("k3").is_none());

        wc.clear();
        assert!(wc.get_hot_scenario("k2").is_none());
        assert!(wc.get_cached_benchmark_betas("b1", md, 156, 0.1).is_none());
    }

    #[tokio::test]
    async fn regime_indicators_cache_is_fail_open_and_memoizes_healthy() {
        struct RegimeMarket {
            calls: Arc<AtomicUsize>,
            fail: bool,
        }
        #[async_trait]
        impl MarketDataProvider for RegimeMarket {
            async fn fetch_weekly_prices(
                &self,
                tickers: &[String],
                _start: Option<NaiveDate>,
                _end: Option<NaiveDate>,
                lookback_weeks: Option<usize>,
            ) -> Result<TimeSeriesMatrix> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(lookback_weeks, Some(52));
                if self.fail {
                    return Err(NamiError::Unavailable("down".to_string()));
                }
                Ok(TimeSeriesMatrix {
                    dates: vec![d(2026, 5, 25)],
                    columns: tickers.to_vec(),
                    rows: vec![vec![15.0, 17.5, 4.25]],
                })
            }
            async fn fetch_daily_prices(
                &self,
                _tickers: &[String],
                _start: Option<NaiveDate>,
                _end: Option<NaiveDate>,
                _lookback_days: Option<usize>,
                _auto_adjust: bool,
            ) -> Result<TimeSeriesMatrix> {
                unreachable!()
            }
        }

        let wc = WarmCache::default();
        let md = d(2026, 5, 29);
        let c1 = Arc::new(AtomicUsize::new(0));
        assert!(wc
            .get_regime_indicators_for_date(
                52,
                md,
                &RegimeMarket {
                    calls: c1,
                    fail: true
                }
            )
            .await
            .is_none());

        let c2 = Arc::new(AtomicUsize::new(0));
        let ok_market = RegimeMarket {
            calls: c2.clone(),
            fail: false,
        };
        let r1 = wc
            .get_regime_indicators_for_date(52, md, &ok_market)
            .await
            .unwrap();
        let r2 = wc
            .get_regime_indicators_for_date(52, md, &ok_market)
            .await
            .unwrap();
        assert_eq!(r1.columns.len(), 3);
        assert_eq!(r2.columns.len(), 3);
        assert_eq!(c2.load(Ordering::SeqCst), 1);
    }
}
