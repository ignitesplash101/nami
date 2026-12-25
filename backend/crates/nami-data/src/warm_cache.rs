use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

use nami_core::calendar::latest_market_date;
use nami_core::curated::{CuratedManifest, CURATED_SCHEMA_VERSION};
use nami_core::errors::{NamiError, Result};
use nami_core::events::{events_version, load_events, HistoricalEvent};
use nami_core::hashing::event_matrix_cache_key;
use nami_core::matrix::{
    BetaMatrix, CachedEventMatrix, CovarianceMatrix, EventReturnsMatrix, TimeSeriesMatrix,
};
use nami_core::schemas::{CuratedFactorStatus, DisplayFxRatesResponse};
use nami_core::traits::{CuratedFactorStore, JsonCache, MarketDataProvider};
use nami_core::universe::{
    factor_name_by_ticker, factor_names, factor_tickers, factor_universe_version, FACTORS,
};
use nami_core::{MARKET_CACHE_VERSION, MIN_REGRESSION_WEEKS};

use crate::analogs::{fetch_event_returns_matrix, validate_event_ids};
use crate::curated_store::slice_curated_factor_returns_with_history;
use crate::marking::fetch_fx_to_usd;

pub const EVENT_MATRIX_CACHE_PREFIX: &str = "event_returns";
pub const EVENT_MATRIX_CACHE_TTL_HOURS: u64 = 24 * 30;
pub const DEFAULT_MIN_COMPLETE_HISTORY_ROWS: usize = 52;
pub const MAX_FACTOR_ENTRIES: usize = 8;
pub const MAX_BENCH_ENTRIES: usize = 32;
pub const HOT_SCENARIO_MAX: usize = 128;
pub const HOT_SCENARIO_TTL_SECONDS: u64 = 1800;
pub const CURATED_MANIFEST_TTL_FRESH_SECONDS: u64 = 300;
pub const CURATED_MANIFEST_TTL_STALE_SECONDS: u64 = 30;
pub const CURATED_MANIFEST_TTL_ERROR_SECONDS: u64 = 15;

pub const REGIME_INDICATOR_TICKERS: &[&str] = &["^VIX", "^VIX3M", "^TNX"];
pub const DISPLAY_FX_CURRENCIES: &[&str] =
    &["JPY", "EUR", "GBP", "SGD", "HKD", "CAD", "AUD", "CHF"];
pub const DISPLAY_FX_SOURCE: &str =
    "FX closes (USDJPY=X, EURUSD=X, GBPUSD=X, USDSGD=X, USDHKD=X, USDCAD=X, AUDUSD=X, USDCHF=X)";

/// Fetch weekly factor changes for all factors in their configured units
/// (`SimpleReturn` for ETFs, `YieldChange` for `TNX`, `LogReturn` for `VIX`/`OIL`/`DXY`/`USDJPY`),
/// renaming columns from market tickers to canonical factor names.
pub async fn fetch_factor_returns(
    market: &dyn MarketDataProvider,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    lookback_weeks: Option<usize>,
) -> Result<TimeSeriesMatrix> {
    let prices = market
        .fetch_weekly_prices(&factor_tickers(), start, end, lookback_weeks)
        .await?;
    let returns = prices.compute_factor_returns_weekly();
    Ok(returns.rename_columns(&factor_name_by_ticker()))
}

/// Weekly factor returns together with the data source they really came from.
#[derive(Debug, Clone)]
pub struct SourcedFactorReturns {
    pub raw: TimeSeriesMatrix,
    pub history: Option<TimeSeriesMatrix>,
    /// `as_of_date` of the curated snapshot, `None` for live market data.
    pub snapshot_as_of: Option<String>,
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

fn has_display_fx_rate(resp: &DisplayFxRatesResponse, ccy: &str) -> bool {
    resp.rates
        .get(ccy)
        .is_some_and(|&r| r.is_finite() && r > 0.0)
}

fn has_core_display_fx_rates(resp: &DisplayFxRatesResponse) -> bool {
    ["JPY", "EUR", "GBP", "SGD", "HKD"]
        .iter()
        .all(|ccy| has_display_fx_rate(resp, ccy))
}

fn valid_curated_covariance(cov: &CovarianceMatrix) -> bool {
    let n = cov.dim();
    if n < FACTORS.len() || cov.data.len() != n {
        return false;
    }
    cov.data
        .iter()
        .all(|row| row.len() == n && row.iter().all(|v| v.is_finite()))
}

type FactorCacheKey = (usize, NaiveDate);
type CovCacheKey = (usize, NaiveDate, Option<String>);
type BenchCacheKey = (String, NaiveDate, usize, u64, u64);

/// Identifies the exact factor returns of a fit, whichever source they came from.
fn returns_fingerprint(returns: &TimeSeriesMatrix) -> u64 {
    let mut hasher = DefaultHasher::new();
    returns.dates.hash(&mut hasher);
    returns.columns.hash(&mut hasher);
    for value in returns.rows.iter().flatten() {
        value.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

/// One file of the curated snapshot, kept under the snapshot's `as_of_date`. A file that could
/// not be used is requested again only after [`CURATED_MANIFEST_TTL_ERROR_SECONDS`], so that an
/// outage does not make every caller wait for a failing download of its own.
struct SnapshotFile<T> {
    entry: StdRwLock<Option<SnapshotFileEntry<T>>>,
    fetch_lock: AsyncMutex<()>,
}

struct SnapshotFileEntry<T> {
    as_of: String,
    content: Option<T>,
    retry_at: Instant,
}

impl<T: Clone> SnapshotFile<T> {
    fn new() -> Self {
        Self {
            entry: StdRwLock::new(None),
            fetch_lock: AsyncMutex::new(()),
        }
    }

    /// `Some(None)` means that the file could not be used and is not due for another try.
    fn known(&self, as_of: &str) -> Option<Option<T>> {
        let guard = self.entry.read().unwrap_or_else(|e| e.into_inner());
        let entry = guard.as_ref().filter(|entry| entry.as_of == as_of)?;
        (entry.content.is_some() || Instant::now() < entry.retry_at).then(|| entry.content.clone())
    }

    async fn get_or_load(&self, as_of: &str, load: impl Future<Output = Option<T>>) -> Option<T> {
        if let Some(known) = self.known(as_of) {
            return known;
        }
        let _flight = self.fetch_lock.lock().await;
        if let Some(known) = self.known(as_of) {
            return known;
        }
        let content = load.await;
        *self.entry.write().unwrap_or_else(|e| e.into_inner()) = Some(SnapshotFileEntry {
            as_of: as_of.to_string(),
            content: content.clone(),
            retry_at: Instant::now() + Duration::from_secs(CURATED_MANIFEST_TTL_ERROR_SECONDS),
        });
        content
    }

    fn clear(&self) {
        *self.entry.write().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// The content of a snapshot file when it can be used; anything else is logged once per load.
fn usable_snapshot_file<T>(
    file: &str,
    as_of: &str,
    loaded: Result<Option<T>>,
    is_usable: impl FnOnce(&T) -> bool,
) -> Option<T> {
    let problem = match loaded {
        Ok(Some(content)) if is_usable(&content) => return Some(content),
        Ok(Some(_)) => "incomplete".to_string(),
        Ok(None) => "missing".to_string(),
        Err(err) => err.to_string(),
    };
    tracing::warn!(file, as_of, %problem, "Curated snapshot file not usable — continuing without it");
    None
}

/// Process-lifetime in-memory warm cache suite covering all 7 universe/hot caches,
/// optional 30-day persistent storage for the full historical event returns matrix,
/// and optional curated nightly factor store reads with transparent live fallback.
///
/// Factor returns, regime indicators and display FX keep live copies apart from the snapshot's
/// files, and every read asks the snapshot first. A live copy fetched while the snapshot could
/// not be read can therefore never hide it.
pub struct WarmCache {
    // 1. Single-flight live factor returns + demeaned history cache (FIFO, max 8)
    factor_cache: StdRwLock<IndexMap<FactorCacheKey, (TimeSeriesMatrix, TimeSeriesMatrix)>>,
    factor_fetch_lock: AsyncMutex<()>,

    // 2. Computed Ledoit-Wolf shrunk covariances, also keyed by the snapshot their returns
    // came from (FIFO, max 8)
    cov_cache: StdRwLock<IndexMap<CovCacheKey, (CovarianceMatrix, f64)>>,

    // 3. 30-day event returns matrix cache (single-flight for full matrix only)
    event_cache: StdRwLock<HashMap<String, EventReturnsMatrix>>,
    event_fetch_lock: AsyncMutex<()>,
    event_persistent_cache: Option<Arc<dyn JsonCache>>,

    // 4. Single-flight live regime indicators cache (^VIX, ^VIX3M, ^TNX)
    regime_cache: StdRwLock<HashMap<FactorCacheKey, TimeSeriesMatrix>>,
    regime_fetch_lock: AsyncMutex<()>,

    // 5. Single-flight live display FX rates cache
    fx_display_cache: StdRwLock<HashMap<NaiveDate, DisplayFxRatesResponse>>,
    fx_display_fetch_lock: AsyncMutex<()>,

    // 6. Benchmark betas LRU(32)
    bench_betas_cache: StdMutex<IndexMap<BenchCacheKey, BetaMatrix>>,

    // 7. Hot scenario cache LRU(128, 1800s TTL)
    hot_scenario_cache: StdMutex<IndexMap<String, (Instant, Value)>>,

    // 8. Optional curated nightly factor store + TTL-bounded manifest & snapshot files
    curated_store: Option<Arc<dyn CuratedFactorStore>>,
    manifest_cache: StdRwLock<Option<(Instant, Option<CuratedManifest>)>>,
    manifest_fetch_lock: AsyncMutex<()>,
    fred_cache: StdRwLock<Option<(String, TimeSeriesMatrix)>>,
    fred_fetch_lock: AsyncMutex<()>,
    jgb_cache: StdRwLock<Option<(String, TimeSeriesMatrix)>>,
    jgb_fetch_lock: AsyncMutex<()>,
    curated_returns: SnapshotFile<TimeSeriesMatrix>,
    curated_covariance: SnapshotFile<CovarianceMatrix>,
    curated_regime: SnapshotFile<TimeSeriesMatrix>,
    curated_display_fx: SnapshotFile<DisplayFxRatesResponse>,
}

impl Default for WarmCache {
    fn default() -> Self {
        Self::new(None)
    }
}

impl WarmCache {
    pub fn new(event_persistent_cache: Option<Arc<dyn JsonCache>>) -> Self {
        Self::with_stores(event_persistent_cache, None)
    }

    pub fn with_curated_store(store: Arc<dyn CuratedFactorStore>) -> Self {
        Self::with_stores(None, Some(store))
    }

    pub fn with_stores(
        event_persistent_cache: Option<Arc<dyn JsonCache>>,
        curated_store: Option<Arc<dyn CuratedFactorStore>>,
    ) -> Self {
        Self {
            factor_cache: StdRwLock::new(IndexMap::new()),
            factor_fetch_lock: AsyncMutex::new(()),
            cov_cache: StdRwLock::new(IndexMap::new()),
            event_cache: StdRwLock::new(HashMap::new()),
            event_fetch_lock: AsyncMutex::new(()),
            event_persistent_cache,
            regime_cache: StdRwLock::new(HashMap::new()),
            regime_fetch_lock: AsyncMutex::new(()),
            fx_display_cache: StdRwLock::new(HashMap::new()),
            fx_display_fetch_lock: AsyncMutex::new(()),
            bench_betas_cache: StdMutex::new(IndexMap::new()),
            hot_scenario_cache: StdMutex::new(IndexMap::new()),
            curated_store,
            manifest_cache: StdRwLock::new(None),
            manifest_fetch_lock: AsyncMutex::new(()),
            fred_cache: StdRwLock::new(None),
            fred_fetch_lock: AsyncMutex::new(()),
            jgb_cache: StdRwLock::new(None),
            jgb_fetch_lock: AsyncMutex::new(()),
            curated_returns: SnapshotFile::new(),
            curated_covariance: SnapshotFile::new(),
            curated_regime: SnapshotFile::new(),
            curated_display_fx: SnapshotFile::new(),
        }
    }

    pub fn set_curated_store(mut self, store: Arc<dyn CuratedFactorStore>) -> Self {
        self.curated_store = Some(store);
        self
    }

    pub fn curated_store(&self) -> Option<&Arc<dyn CuratedFactorStore>> {
        self.curated_store.as_ref()
    }

    // -----------------------------------------------------------------------
    // 0. Curated manifest cache, status projection, and FRED macro curves
    // -----------------------------------------------------------------------

    async fn get_curated_manifest_for_date(&self, today: NaiveDate) -> Option<CuratedManifest> {
        let store = self.curated_store.as_ref()?;
        let now = Instant::now();
        {
            let guard = self
                .manifest_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((expires_at, manifest)) = guard.as_ref() {
                if now < *expires_at {
                    return manifest.clone();
                }
            }
        }

        let _flight = self.manifest_fetch_lock.lock().await;
        let now = Instant::now();
        {
            let guard = self
                .manifest_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((expires_at, manifest)) = guard.as_ref() {
                if now < *expires_at {
                    return manifest.clone();
                }
            }
        }

        let (result, ttl_secs) = match store.load_latest_manifest().await {
            Ok(Some(manifest)) => {
                let ttl = if manifest.is_fresh_for(today) {
                    CURATED_MANIFEST_TTL_FRESH_SECONDS
                } else {
                    CURATED_MANIFEST_TTL_STALE_SECONDS
                };
                (Some(manifest), ttl)
            }
            Ok(None) => (None, CURATED_MANIFEST_TTL_ERROR_SECONDS),
            Err(err) => {
                // Its date still limits how long the last known manifest can be used.
                let last_known = self
                    .manifest_cache
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .and_then(|(_, manifest)| manifest.clone());
                tracing::warn!(
                    last_known = last_known.as_ref().map(|m| m.as_of_date.as_str()),
                    "Curated manifest fetch failed ({err}) — using the last known one, or live market data without one"
                );
                (last_known, CURATED_MANIFEST_TTL_ERROR_SECONDS)
            }
        };

        let expires_at = Instant::now() + Duration::from_secs(ttl_secs);
        *self
            .manifest_cache
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some((expires_at, result.clone()));
        result
    }

    async fn fresh_curated_manifest(&self, market_date: NaiveDate) -> Option<CuratedManifest> {
        self.get_curated_manifest_for_date(market_date)
            .await
            .filter(|manifest| manifest.is_fresh_for(market_date))
    }

    /// Public/admin status projection for the configured curated factor store.
    /// Returns `None` when no curated store is attached.
    pub async fn curated_factor_status(&self) -> Option<CuratedFactorStatus> {
        self.curated_factor_status_for_date(latest_market_date())
            .await
    }

    pub async fn curated_factor_status_for_date(
        &self,
        today: NaiveDate,
    ) -> Option<CuratedFactorStatus> {
        self.curated_store.as_ref()?;
        match self.get_curated_manifest_for_date(today).await {
            Some(manifest) => Some(manifest.to_status(today)),
            None => Some(CuratedFactorStatus::unavailable()),
        }
    }

    /// Read daily FRED macro curves from the curated store when a published manifest is
    /// available (cached in memory keyed by `manifest.as_of_date`). Returns `None` otherwise.
    pub async fn get_fred_macro_curves(&self) -> Option<TimeSeriesMatrix> {
        let store = self.curated_store.as_ref()?;
        let manifest = self
            .get_curated_manifest_for_date(latest_market_date())
            .await?;
        if !manifest.published || manifest.schema_version != CURATED_SCHEMA_VERSION {
            return None;
        }
        let as_of = manifest.as_of_date.as_str();
        {
            let guard = self.fred_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some((cached_as_of, mat)) = guard.as_ref() {
                if cached_as_of == as_of {
                    return Some(mat.clone());
                }
            }
        }

        let _flight = self.fred_fetch_lock.lock().await;
        {
            let guard = self.fred_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some((cached_as_of, mat)) = guard.as_ref() {
                if cached_as_of == as_of {
                    return Some(mat.clone());
                }
            }
        }

        match store.load_macro_curves_fred(as_of).await {
            Ok(Some(mat)) if !mat.is_empty() => {
                let mut guard = self.fred_cache.write().unwrap_or_else(|e| e.into_inner());
                *guard = Some((as_of.to_string(), mat.clone()));
                Some(mat)
            }
            Ok(_) => None,
            Err(err) => {
                tracing::warn!(
                    "Curated FRED macro curves load failed ({err}) — continuing without"
                );
                None
            }
        }
    }

    /// Read daily MOF Japan JGB benchmark curves from the curated store when a published
    /// manifest is available (cached in memory keyed by `manifest.as_of_date`). Returns `None`
    /// fail-open otherwise.
    pub async fn get_jgb_macro_curves(&self) -> Option<TimeSeriesMatrix> {
        let store = self.curated_store.as_ref()?;
        let manifest = self
            .get_curated_manifest_for_date(latest_market_date())
            .await?;
        if !manifest.published || manifest.schema_version != CURATED_SCHEMA_VERSION {
            return None;
        }
        let as_of = manifest.as_of_date.as_str();
        {
            let guard = self.jgb_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some((cached_as_of, mat)) = guard.as_ref() {
                if cached_as_of == as_of {
                    return Some(mat.clone());
                }
            }
        }

        let _flight = self.jgb_fetch_lock.lock().await;
        {
            let guard = self.jgb_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some((cached_as_of, mat)) = guard.as_ref() {
                if cached_as_of == as_of {
                    return Some(mat.clone());
                }
            }
        }

        match store.load_macro_curves_jgb(as_of).await {
            Ok(Some(mat)) if !mat.is_empty() => {
                let mut guard = self.jgb_cache.write().unwrap_or_else(|e| e.into_inner());
                *guard = Some((as_of.to_string(), mat.clone()));
                Some(mat)
            }
            Ok(_) => None,
            Err(err) => {
                tracing::warn!(
                    "Curated MOF JGB macro curves load failed ({err}) — continuing without"
                );
                None
            }
        }
    }

    /// Curated multi-decade weekly factor archive, reused across live, multi-horizon, and
    /// backdated vintage slices so repeated backdated calls never re-download it.
    async fn curated_factor_archive(&self, as_of: &str) -> Option<TimeSeriesMatrix> {
        let store = self.curated_store.as_ref()?;
        self.curated_returns
            .get_or_load(as_of, async {
                usable_snapshot_file(
                    "factor_returns_weekly",
                    as_of,
                    store.load_factor_returns_weekly(as_of).await,
                    |returns| !returns.is_empty(),
                )
            })
            .await
    }

    /// Read the complete 1999-present curated weekly factor returns matrix (used for rolling
    /// multi-horizon empirical envelopes). Falls back cleanly to `None` when no curated store
    /// is attached or snapshot is absent.
    pub async fn get_curated_full_factor_returns(&self) -> Option<TimeSeriesMatrix> {
        let manifest = self
            .get_curated_manifest_for_date(latest_market_date())
            .await?;
        if !manifest.published || manifest.schema_version != CURATED_SCHEMA_VERSION {
            return None;
        }
        self.curated_factor_archive(&manifest.as_of_date).await
    }

    fn insert_factor_cache(
        &self,
        key: FactorCacheKey,
        raw: TimeSeriesMatrix,
        hist: TimeSeriesMatrix,
    ) {
        let lookback_weeks = key.0;
        let mut guard = self.factor_cache.write().unwrap_or_else(|e| e.into_inner());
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
        guard.insert(key, (raw, hist));
    }

    fn insert_cov_cache(&self, key: CovCacheKey, cov: CovarianceMatrix, delta: f64) {
        let mut guard = self.cov_cache.write().unwrap_or_else(|e| e.into_inner());
        if !guard.contains_key(&key) && guard.len() >= MAX_FACTOR_ENTRIES {
            guard.shift_remove_index(0);
        }
        guard.insert(key, (cov, delta));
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
        let returns = self
            .get_sourced_factor_returns_for_date(lookback_weeks, market_date, market)
            .await?;
        Ok((returns.raw, returns.history))
    }

    pub async fn get_sourced_factor_returns_for_date(
        &self,
        lookback_weeks: usize,
        market_date: NaiveDate,
        market: &dyn MarketDataProvider,
    ) -> Result<SourcedFactorReturns> {
        if let Some(returns) = self
            .snapshot_factor_returns(lookback_weeks, market_date)
            .await
        {
            return Ok(returns);
        }

        let key = (lookback_weeks, market_date);
        if let Some(returns) = self.cached_live_factor_returns(&key) {
            return Ok(returns);
        }
        let _flight = self.factor_fetch_lock.lock().await;
        if let Some(returns) = self.cached_live_factor_returns(&key) {
            return Ok(returns);
        }

        let (raw, history) = fetch_factor_returns_with_history(
            market,
            lookback_weeks,
            market_date.checked_add_days(chrono::Days::new(1)),
            DEFAULT_MIN_COMPLETE_HISTORY_ROWS,
        )
        .await?;

        // NEVER cache degraded `(raw, None)` OR incomplete factor-universe live fetches!
        if raw.n_cols() >= FACTORS.len() {
            if let Some(ref hist) = history {
                self.insert_factor_cache(key, raw.clone(), hist.clone());
            }
        }

        Ok(SourcedFactorReturns {
            raw,
            history,
            snapshot_as_of: None,
        })
    }

    fn cached_live_factor_returns(&self, key: &FactorCacheKey) -> Option<SourcedFactorReturns> {
        let guard = self.factor_cache.read().unwrap_or_else(|e| e.into_inner());
        guard.get(key).map(|(raw, history)| SourcedFactorReturns {
            raw: raw.clone(),
            history: Some(history.clone()),
            snapshot_as_of: None,
        })
    }

    /// Factor returns of the curated snapshot for the window that ends with `market_date`, or
    /// `None` when live data has to be used. Capped strictly at `< market_date + 1 day` so
    /// Monday/holiday open bars past the effective market close never enter the window.
    pub async fn snapshot_factor_returns(
        &self,
        lookback_weeks: usize,
        market_date: NaiveDate,
    ) -> Option<SourcedFactorReturns> {
        let manifest = self.fresh_curated_manifest(market_date).await?;
        let archive = self.curated_factor_archive(&manifest.as_of_date).await?;
        let (raw, history) = slice_curated_factor_returns_with_history(
            &archive,
            market_date.checked_add_days(chrono::Days::new(1)),
            lookback_weeks,
        );
        if raw.n_cols() < FACTORS.len() || history.is_none() {
            tracing::warn!(
                as_of = %manifest.as_of_date,
                cols = raw.n_cols(),
                rows = raw.n_rows(),
                "Curated factor_returns_weekly incomplete — falling back to live fetch"
            );
            return None;
        }
        Some(SourcedFactorReturns {
            raw,
            history,
            snapshot_as_of: Some(manifest.as_of_date),
        })
    }

    /// Curated-first vintage factor returns + demeaned history for backdated runs (`end_exclusive`).
    /// When a published curated snapshot covering `end_exclusive` exists on the live schema and
    /// factor universe, slices the curated multi-decade weekly archive cleanly without hitting
    /// the market data feed; otherwise falls back transparently to live [`fetch_factor_returns_with_history`].
    pub async fn get_vintage_factor_returns_with_history(
        &self,
        lookback_weeks: usize,
        end_exclusive: NaiveDate,
        market: &dyn MarketDataProvider,
    ) -> Result<(TimeSeriesMatrix, Option<TimeSeriesMatrix>)> {
        let returns = self
            .get_sourced_vintage_factor_returns(lookback_weeks, end_exclusive, market)
            .await?;
        Ok((returns.raw, returns.history))
    }

    pub async fn get_sourced_vintage_factor_returns(
        &self,
        lookback_weeks: usize,
        end_exclusive: NaiveDate,
        market: &dyn MarketDataProvider,
    ) -> Result<SourcedFactorReturns> {
        if let Some(returns) = self
            .snapshot_vintage_factor_returns(lookback_weeks, end_exclusive)
            .await
        {
            return Ok(returns);
        }
        let (raw, history) = fetch_factor_returns_with_history(
            market,
            lookback_weeks,
            Some(end_exclusive),
            DEFAULT_MIN_COMPLETE_HISTORY_ROWS,
        )
        .await?;
        Ok(SourcedFactorReturns {
            raw,
            history,
            snapshot_as_of: None,
        })
    }

    /// Factor returns of the curated snapshot before `end_exclusive`, or `None` when live data
    /// has to be used.
    pub async fn snapshot_vintage_factor_returns(
        &self,
        lookback_weeks: usize,
        end_exclusive: NaiveDate,
    ) -> Option<SourcedFactorReturns> {
        let manifest = self
            .get_curated_manifest_for_date(latest_market_date())
            .await?;
        let schema_ok = manifest.published
            && manifest.qa.passed
            && manifest.schema_version == CURATED_SCHEMA_VERSION
            && manifest.factor_universe_version == factor_universe_version();
        let covers_cutoff = NaiveDate::parse_from_str(&manifest.as_of_date, "%Y-%m-%d")
            .is_ok_and(|as_of| as_of + chrono::Duration::days(1) >= end_exclusive);
        if !schema_ok || !covers_cutoff {
            return None;
        }
        let archive = self.curated_factor_archive(&manifest.as_of_date).await?;
        let (raw, history) = slice_curated_factor_returns_with_history(
            &archive,
            Some(end_exclusive),
            lookback_weeks,
        );
        if raw.is_empty() || raw.n_rows() < MIN_REGRESSION_WEEKS {
            tracing::warn!(
                as_of = %manifest.as_of_date,
                end_exclusive = %end_exclusive,
                rows = raw.n_rows(),
                "Curated vintage slice had insufficient depth — falling back to live fetch"
            );
            return None;
        }
        Some(SourcedFactorReturns {
            raw,
            history,
            snapshot_as_of: Some(manifest.as_of_date),
        })
    }

    // -----------------------------------------------------------------------
    // 2. Shrunk covariance cache
    // -----------------------------------------------------------------------

    /// Compute vintage-matched Ledoit-Wolf factor covariance when `end_exclusive` is `Some`,
    /// or reuse the cached live covariance when `None`.
    pub async fn get_factor_covariance_for_vintage<F>(
        &self,
        lookback_weeks: usize,
        end_exclusive: Option<NaiveDate>,
        market: &dyn MarketDataProvider,
        compute_cov: F,
    ) -> Result<(CovarianceMatrix, f64)>
    where
        F: FnOnce(&TimeSeriesMatrix) -> Result<(CovarianceMatrix, f64)>,
    {
        match end_exclusive {
            None => {
                self.get_factor_covariance(lookback_weeks, market, compute_cov)
                    .await
            }
            Some(cutoff) => {
                let (factor_returns, _history) = self
                    .get_vintage_factor_returns_with_history(lookback_weeks, cutoff, market)
                    .await?;
                compute_cov(&factor_returns)
            }
        }
    }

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
        // Curated-first read when lookback matches the curated snapshot and manifest is fresh.
        if let (Some(store), Some(manifest)) = (
            self.curated_store.as_ref(),
            self.fresh_curated_manifest(market_date).await,
        ) {
            let as_of = manifest.as_of_date.as_str();
            let delta = manifest.shrinkage_delta.filter(|d| d.is_finite());
            if let Some(delta) = delta.filter(|_| lookback_weeks == manifest.lookback_weeks) {
                let curated = self
                    .curated_covariance
                    .get_or_load(as_of, async {
                        usable_snapshot_file(
                            "factor_cov_156w",
                            as_of,
                            store.load_factor_covariance(as_of).await,
                            valid_curated_covariance,
                        )
                    })
                    .await;
                if let Some(cov) = curated {
                    return Ok((cov, delta));
                }
            }
        }

        let returns = self
            .get_sourced_factor_returns_for_date(lookback_weeks, market_date, market)
            .await?;
        let key = (lookback_weeks, market_date, returns.snapshot_as_of);
        {
            let guard = self.cov_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&key) {
                return Ok(hit.clone());
            }
        }
        let (cov, delta) = compute_cov(&returns.raw)?;

        self.insert_cov_cache(key, cov.clone(), delta);

        Ok((cov, delta))
    }

    // -----------------------------------------------------------------------
    // 3. 30-day event returns matrix cache
    // -----------------------------------------------------------------------

    fn remember_event_matrix(&self, key: String, matrix: EventReturnsMatrix) {
        let mut guard = self.event_cache.write().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        guard.insert(key, matrix);
    }

    async fn read_curated_event_matrix(
        &self,
        key: &str,
        registry: &IndexMap<String, HistoricalEvent>,
        events_ver: &str,
    ) -> Option<EventReturnsMatrix> {
        let store = self.curated_store.as_ref()?;
        let manifest = self
            .get_curated_manifest_for_date(latest_market_date())
            .await?;
        // Event windows are immutable history: reuse curated artifact whenever versions match,
        // even if daily factor bars in the same manifest have gone stale.
        if !manifest.matches_event_matrix(
            events_ver,
            factor_universe_version(),
            MARKET_CACHE_VERSION,
        ) {
            return None;
        }
        match store.load_event_returns_matrix(&manifest.as_of_date).await {
            Ok(Some(matrix)) => {
                if !cacheable_event_matrix(&matrix, registry) {
                    tracing::warn!(
                        as_of = %manifest.as_of_date,
                        "Curated event_returns_matrix failed structural/hole gate — falling back"
                    );
                    return None;
                }
                self.remember_event_matrix(key.to_string(), matrix.clone());
                Some(matrix)
            }
            Ok(None) => None,
            Err(err) => {
                tracing::warn!("Curated event_returns_matrix load failed ({err}) — falling back");
                None
            }
        }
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

    /// Return the complete event matrix ONLY when already process-, curated-, or GCS-cached.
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
            let guard = self.event_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&key) {
                return Some(hit.clone());
            }
        }
        if let Some(curated) = self
            .read_curated_event_matrix(&key, registry, events_ver)
            .await
        {
            return Some(curated);
        }
        self.read_persistent_event_matrix(&key, registry).await
    }

    /// Single-flight getter for the complete historical event returns matrix.
    /// Checks process cache -> curated snapshot -> 30d persistent cache -> live fetch.
    /// Rejects malformed matrices outright and refuses to memoize/persist matrices with
    /// transient NaN holes.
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
            let guard = self.event_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&key) {
                return Ok(hit.clone());
            }
        }

        let _flight = self.event_fetch_lock.lock().await;
        {
            let guard = self.event_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&key) {
                return Ok(hit.clone());
            }
        }

        if let Some(curated) = self
            .read_curated_event_matrix(&key, registry, events_ver)
            .await
        {
            return Ok(curated);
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
        // Curated-first read whenever the curated manifest is fresh for `market_date`
        // (`as_of_date <= market_date` within freshness window), strictly slicing rows `<= market_date`
        // so there is never look-ahead leakage and date-pinned calls stay wall-clock deterministic.
        if let (Some(store), Some(manifest)) = (
            self.curated_store.as_ref(),
            self.fresh_curated_manifest(market_date).await,
        ) {
            let as_of = manifest.as_of_date.as_str();
            let curated = self
                .curated_regime
                .get_or_load(as_of, async {
                    usable_snapshot_file(
                        "regime_indicators",
                        as_of,
                        store.load_regime_indicators(as_of).await,
                        |levels| !levels.is_empty(),
                    )
                })
                .await;
            if let Some(mat) = curated {
                let mut kept_dates = Vec::with_capacity(mat.dates.len());
                let mut kept_rows = Vec::with_capacity(mat.rows.len());
                for (d, r) in mat.dates.into_iter().zip(mat.rows) {
                    if d <= market_date {
                        kept_dates.push(d);
                        kept_rows.push(r);
                    }
                }
                if !kept_dates.is_empty() {
                    let start = if lookback_weeks > 0 && kept_dates.len() > lookback_weeks {
                        kept_dates.len() - lookback_weeks
                    } else {
                        0
                    };
                    return Some(TimeSeriesMatrix {
                        dates: kept_dates[start..].to_vec(),
                        columns: mat.columns,
                        rows: kept_rows[start..].to_vec(),
                    });
                }
            }
        }

        let key = (lookback_weeks, market_date);
        {
            let guard = self.regime_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&key) {
                return Some(hit.clone());
            }
        }

        let _flight = self.regime_fetch_lock.lock().await;
        {
            let guard = self.regime_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&key) {
                return Some(hit.clone());
            }
        }

        let end_exclusive = market_date.checked_add_days(chrono::Days::new(1));
        let prices = fetch_regime_indicators(end_exclusive, lookback_weeks, market).await;
        if let Some(ref mat) = prices {
            if !mat.is_empty() {
                let mut guard = self.regime_cache.write().unwrap_or_else(|e| e.into_inner());
                if guard.len() >= 16 {
                    guard.clear();
                }
                guard.insert(key, mat.clone());
            }
        }
        prices
    }

    // -----------------------------------------------------------------------
    // 5. Single-flight display FX rates cache (JPY, EUR, GBP, SGD, HKD)
    // -----------------------------------------------------------------------

    pub async fn get_display_fx_rates(
        &self,
        as_of: Option<NaiveDate>,
        market: &dyn MarketDataProvider,
    ) -> DisplayFxRatesResponse {
        self.get_display_fx_rates_for_today(as_of, latest_market_date(), market)
            .await
    }

    pub async fn get_display_fx_rates_for_today(
        &self,
        as_of: Option<NaiveDate>,
        today: NaiveDate,
        market: &dyn MarketDataProvider,
    ) -> DisplayFxRatesResponse {
        let target_day = as_of.unwrap_or(today);

        // Curated-first read for live (as_of=None) requests when snapshot is fresh.
        if as_of.is_none() {
            if let Some(fx) = self.curated_display_fx_rates(today, market).await {
                return fx;
            }
        }

        {
            let guard = self
                .fx_display_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&target_day) {
                return hit.clone();
            }
        }

        let _flight = self.fx_display_fetch_lock.lock().await;
        {
            let guard = self
                .fx_display_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&target_day) {
                return hit.clone();
            }
        }

        let payload = build_display_fx_payload(target_day, market).await;
        // Never cache empty `rates` on full outage!
        if !payload.rates.is_empty() {
            let mut guard = self
                .fx_display_cache
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if guard.len() >= 16 {
                guard.clear();
            }
            guard.insert(target_day, payload.clone());
        }
        payload
    }

    async fn curated_display_fx_rates(
        &self,
        today: NaiveDate,
        market: &dyn MarketDataProvider,
    ) -> Option<DisplayFxRatesResponse> {
        let store = self.curated_store.as_ref()?;
        let manifest = self.fresh_curated_manifest(today).await?;
        let as_of = manifest.as_of_date.as_str();
        self.curated_display_fx
            .get_or_load(as_of, async {
                let mut fx = usable_snapshot_file(
                    "display_fx_rates",
                    as_of,
                    store.load_display_fx_rates(as_of).await,
                    has_core_display_fx_rates,
                )?;
                // Legacy 5-currency curated nightly snapshot: backfill only missing
                // extended currencies (CAD/AUD/CHF) from live market without
                // throwing away the curated core rates.
                let missing: Vec<String> = DISPLAY_FX_CURRENCIES
                    .iter()
                    .filter(|ccy| !has_display_fx_rate(&fx, ccy))
                    .map(|ccy| (*ccy).to_string())
                    .collect();
                if !missing.is_empty() {
                    if let Ok(extra) = fetch_fx_to_usd(&missing, today, market).await {
                        for ccy in &missing {
                            if let Some(&(usd_per_unit, fx_date)) = extra.get(ccy) {
                                if usd_per_unit > 0.0 && usd_per_unit.is_finite() {
                                    fx.rates.insert(ccy.clone(), round_4(1.0 / usd_per_unit));
                                    fx.as_of.insert(
                                        ccy.clone(),
                                        fx_date.format("%Y-%m-%d").to_string(),
                                    );
                                }
                            }
                        }
                    }
                }
                Some(fx)
            })
            .await
    }

    // -----------------------------------------------------------------------
    // 6. Benchmark betas LRU(32)
    // -----------------------------------------------------------------------

    /// Benchmark betas that were fitted on exactly these `factor_returns`.
    pub fn get_cached_benchmark_betas(
        &self,
        benchmark_ticker: &str,
        market_date: NaiveDate,
        lookback_weeks: usize,
        alpha: f64,
        factor_returns: &TimeSeriesMatrix,
    ) -> Option<BetaMatrix> {
        let key = (
            benchmark_ticker.to_ascii_uppercase(),
            market_date,
            lookback_weeks,
            canonical_alpha_bits(alpha),
            returns_fingerprint(factor_returns),
        );
        let mut guard = self
            .bench_betas_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
        factor_returns: &TimeSeriesMatrix,
        betas: BetaMatrix,
    ) {
        let key = (
            benchmark_ticker.to_ascii_uppercase(),
            market_date,
            lookback_weeks,
            canonical_alpha_bits(alpha),
            returns_fingerprint(factor_returns),
        );
        let mut guard = self
            .bench_betas_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
        let mut guard = self
            .hot_scenario_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
        let mut guard = self
            .hot_scenario_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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

    /// Drop all in-process caches (including cached curated manifest and FRED curves).
    pub fn clear(&self) {
        self.factor_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.cov_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.event_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.regime_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.fx_display_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.bench_betas_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.hot_scenario_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self
            .manifest_cache
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self.fred_cache.write().unwrap_or_else(|e| e.into_inner()) = None;
        *self.jgb_cache.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.curated_returns.clear();
        self.curated_covariance.clear();
        self.curated_regime.clear();
        self.curated_display_fx.clear();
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

        let returns = make_weekly_factor_prices(60, d(2024, 1, 1)).pct_change_weekly();
        let remember = |name: &str| {
            wc.remember_benchmark_betas(name, md, 156, 0.1, &returns, mk_beta(name));
        };
        let is_cached = |name: &str| {
            wc.get_cached_benchmark_betas(name, md, 156, 0.1, &returns)
                .is_some()
        };

        for i in 0..33_usize {
            remember(&format!("B{i}"));
        }
        // B0 evicted (LRU size 32), case-insensitive lookup works on b1
        assert!(!is_cached("B0"));
        // Touching b1 promotes it to MRU so adding B33 evicts B2, NOT b1!
        assert!(is_cached("b1"));
        remember("B33");
        assert!(is_cached("B1"));
        assert!(!is_cached("B2"));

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
        assert!(!is_cached("b1"));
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

    // -----------------------------------------------------------------------
    // Curated-first integration & live-fallback tests
    // -----------------------------------------------------------------------

    use crate::curated_store::{
        latest_manifest_object_path, snapshot_object_path, InMemoryCuratedFactorStore,
        ARTIFACT_DISPLAY_FX_RATES, ARTIFACT_FACTOR_COV_156W, ARTIFACT_FACTOR_RETURNS_WEEKLY,
        ARTIFACT_REGIME_INDICATORS,
    };
    use nami_core::curated::{CuratedQaReport, CuratedSnapshotBundle};

    fn make_curated_bundle(
        as_of: &str,
        reg: &IndexMap<String, HistoricalEvent>,
        events_ver: &str,
        complete_fx: bool,
    ) -> CuratedSnapshotBundle {
        let names = factor_names();
        let n_weeks = 200;
        let start = d(2022, 1, 3);
        let dates: Vec<NaiveDate> = (0..n_weeks)
            .map(|i| start + ChronoDuration::days((i as i64) * 7))
            .collect();
        let price_rows: Vec<Vec<f64>> = (0..n_weeks)
            .map(|i| {
                (0..names.len())
                    .map(|c| 100.0 + (i as f64) * (0.4 + 0.02 * (c as f64)))
                    .collect()
            })
            .collect();
        let factor_prices_weekly = TimeSeriesMatrix {
            dates: dates.clone(),
            columns: names.clone(),
            rows: price_rows,
        };
        let factor_returns_weekly = factor_prices_weekly.pct_change_weekly();

        let n = names.len();
        let mut cov_data = vec![vec![0.0001_f64; n]; n];
        for (i, row) in cov_data.iter_mut().enumerate() {
            row[i] = 0.0005;
        }
        let factor_cov_156w = CovarianceMatrix {
            factors: names.clone(),
            data: cov_data,
        };

        let event_ids: Vec<String> = reg.keys().cloned().collect();
        let event_rows = event_ids
            .iter()
            .enumerate()
            .map(|(r, _)| vec![-0.05 - 0.01 * (r as f64); n])
            .collect();
        let event_returns_matrix = EventReturnsMatrix {
            event_ids: event_ids.clone(),
            factors: names.clone(),
            rows: event_rows,
        };

        let regime_indicators = TimeSeriesMatrix {
            dates: (0..80)
                .map(|i| d(2024, 1, 1) + ChronoDuration::days((i as i64) * 7))
                .collect(),
            columns: REGIME_INDICATOR_TICKERS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            rows: (0..80)
                .map(|i| vec![16.0 + (i as f64) * 0.05, 18.0, 4.25])
                .collect(),
        };

        let macro_curves_fred = TimeSeriesMatrix {
            dates: vec![d(2026, 12, 9), d(2026, 12, 10)],
            columns: vec![
                "us2y_yield_pct".to_string(),
                "us10y_yield_pct".to_string(),
                "us2s10s_slope_pct".to_string(),
            ],
            rows: vec![vec![4.10, 4.30, 0.20], vec![4.12, 4.35, 0.23]],
        };

        let mut fx_rates = IndexMap::new();
        fx_rates.insert("JPY".to_string(), 153.25);
        fx_rates.insert("EUR".to_string(), 0.925);
        if complete_fx {
            fx_rates.insert("GBP".to_string(), 0.785);
            fx_rates.insert("SGD".to_string(), 1.315);
            fx_rates.insert("HKD".to_string(), 7.791);
            fx_rates.insert("CAD".to_string(), 1.418);
            fx_rates.insert("AUD".to_string(), 1.567);
            fx_rates.insert("CHF".to_string(), 0.889);
        }
        let mut fx_as_of = IndexMap::new();
        for ccy in fx_rates.keys() {
            fx_as_of.insert(ccy.clone(), as_of.to_string());
        }
        let display_fx_rates = DisplayFxRatesResponse {
            base: "USD".to_string(),
            rates: fx_rates,
            as_of: fx_as_of,
            source: "curated-nightly".to_string(),
        };

        let manifest = CuratedManifest {
            schema_version: CURATED_SCHEMA_VERSION.to_string(),
            as_of_date: as_of.to_string(),
            generated_at: format!("{as_of}T21:15:29Z"),
            published: true,
            lookback_weeks: 156,
            factor_count: names.len(),
            event_count: event_ids.len(),
            fred_series_count: 3,
            fred_as_of_date: Some("2026-12-10".to_string()),
            jgb_series_count: 0,
            jgb_as_of_date: None,
            factor_universe_version: factor_universe_version().to_string(),
            events_version: events_ver.to_string(),
            market_cache_version: MARKET_CACHE_VERSION.to_string(),
            shrinkage_delta: Some(0.0715),
            cov_condition_number: Some(42.0),
            cov_min_eigenvalue: Some(0.0004),
            storage_bytes_total: 0,
            artifacts: IndexMap::new(),
            qa: CuratedQaReport {
                passed: true,
                blocking_failures: Vec::new(),
                advisory_warnings: Vec::new(),
                checks: Vec::new(),
            },
        };

        CuratedSnapshotBundle {
            manifest,
            factor_prices_weekly,
            factor_returns_weekly,
            factor_cov_156w,
            orthogonal_diagnostics: Vec::new(),
            event_returns_matrix,
            regime_indicators: Some(regime_indicators),
            macro_curves_fred: Some(macro_curves_fred),
            macro_curves_jgb: None,
            display_fx_rates: Some(display_fx_rates),
        }
    }

    struct CountingCuratedStore {
        inner: InMemoryCuratedFactorStore,
        manifest_loads: Arc<AtomicUsize>,
        fred_loads: Arc<AtomicUsize>,
        /// Factor returns, covariance, regime indicators and display FX.
        fallback_loads: Arc<AtomicUsize>,
    }

    impl CountingCuratedStore {
        /// Lets another caller run before the load goes on, as a download would.
        async fn count_fallback_load(&self) {
            self.fallback_loads.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
        }
    }

    #[async_trait]
    impl CuratedFactorStore for CountingCuratedStore {
        async fn load_latest_manifest(&self) -> Result<Option<CuratedManifest>> {
            self.manifest_loads.fetch_add(1, Ordering::SeqCst);
            self.inner.load_latest_manifest().await
        }
        async fn load_factor_returns_weekly(
            &self,
            as_of: &str,
        ) -> Result<Option<TimeSeriesMatrix>> {
            self.count_fallback_load().await;
            self.inner.load_factor_returns_weekly(as_of).await
        }
        async fn load_factor_prices_weekly(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
            self.inner.load_factor_prices_weekly(as_of).await
        }
        async fn load_factor_covariance(&self, as_of: &str) -> Result<Option<CovarianceMatrix>> {
            self.count_fallback_load().await;
            self.inner.load_factor_covariance(as_of).await
        }
        async fn load_event_returns_matrix(
            &self,
            as_of: &str,
        ) -> Result<Option<EventReturnsMatrix>> {
            self.inner.load_event_returns_matrix(as_of).await
        }
        async fn load_regime_indicators(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
            self.count_fallback_load().await;
            self.inner.load_regime_indicators(as_of).await
        }
        async fn load_macro_curves_fred(&self, as_of: &str) -> Result<Option<TimeSeriesMatrix>> {
            self.fred_loads.fetch_add(1, Ordering::SeqCst);
            self.inner.load_macro_curves_fred(as_of).await
        }
        async fn load_display_fx_rates(
            &self,
            as_of: &str,
        ) -> Result<Option<DisplayFxRatesResponse>> {
            self.count_fallback_load().await;
            self.inner.load_display_fx_rates(as_of).await
        }
        async fn publish_snapshot(
            &self,
            bundle: &CuratedSnapshotBundle,
        ) -> Result<CuratedManifest> {
            self.inner.publish_snapshot(bundle).await
        }
        async fn record_failed_run(
            &self,
            as_of: &str,
            generated_at: &str,
            manifest: &CuratedManifest,
        ) -> Result<String> {
            self.inner
                .record_failed_run(as_of, generated_at, manifest)
                .await
        }
    }

    struct ZeroCallMarket {
        weekly_calls: Arc<AtomicUsize>,
        daily_calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl MarketDataProvider for ZeroCallMarket {
        async fn fetch_weekly_prices(
            &self,
            tickers: &[String],
            _start: Option<NaiveDate>,
            _end: Option<NaiveDate>,
            _lookback_weeks: Option<usize>,
        ) -> Result<TimeSeriesMatrix> {
            self.weekly_calls.fetch_add(1, Ordering::SeqCst);
            if tickers.len() == REGIME_INDICATOR_TICKERS.len() {
                return Ok(TimeSeriesMatrix {
                    dates: vec![d(2026, 12, 18)],
                    columns: tickers.to_vec(),
                    rows: vec![vec![21.0, 22.0, 4.5]],
                });
            }
            Ok(make_weekly_factor_prices(80, d(2025, 1, 6)))
        }

        async fn fetch_daily_prices(
            &self,
            tickers: &[String],
            _start: Option<NaiveDate>,
            end: Option<NaiveDate>,
            _lookback_days: Option<usize>,
            _auto_adjust: bool,
        ) -> Result<TimeSeriesMatrix> {
            self.daily_calls.fetch_add(1, Ordering::SeqCst);
            let bar_date = end
                .map(|e| e - ChronoDuration::days(1))
                .unwrap_or_else(|| d(2026, 12, 11));
            let mut cols = Vec::new();
            let mut vals = Vec::new();
            for t in tickers {
                cols.push(t.clone());
                vals.push(match t.as_str() {
                    "USDJPY=X" => 150.0,
                    "EURUSD=X" => 1.10,
                    "GBPUSD=X" => 1.25,
                    "USDSGD=X" => 1.3106,
                    "USDHKD=X" => 7.7878,
                    _ => 100.0,
                });
            }
            Ok(TimeSeriesMatrix {
                dates: vec![bar_date],
                columns: cols,
                rows: vec![vals],
            })
        }
    }

    #[tokio::test]
    async fn curated_first_hits_make_zero_market_calls_and_cache_manifest_and_fred() {
        let reg = two_event_registry();
        let inner = InMemoryCuratedFactorStore::new();
        let bundle = make_curated_bundle("2026-12-10", &reg, "ev-v1", true);
        inner.publish_snapshot(&bundle).await.unwrap();

        let manifest_loads = Arc::new(AtomicUsize::new(0));
        let fred_loads = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(CountingCuratedStore {
            inner,
            manifest_loads: manifest_loads.clone(),
            fred_loads: fred_loads.clone(),
            fallback_loads: Arc::new(AtomicUsize::new(0)),
        });

        let wc = WarmCache::with_curated_store(store);
        let weekly_calls = Arc::new(AtomicUsize::new(0));
        let daily_calls = Arc::new(AtomicUsize::new(0));
        let market = ZeroCallMarket {
            weekly_calls: weekly_calls.clone(),
            daily_calls: daily_calls.clone(),
        };
        let today = d(2026, 12, 11);

        // Status reports active
        let status = wc.curated_factor_status_for_date(today).await.unwrap();
        assert_eq!(status.status, "active");
        assert_eq!(status.as_of_date.as_deref(), Some("2026-12-10"));
        assert_eq!(status.factor_count, 28);

        // 1. Factor returns + history (sliced to 156w)
        let (raw, hist) = wc
            .get_factor_returns_with_history_for_date(156, today, &market)
            .await
            .unwrap();
        assert_eq!(raw.n_rows(), 156);
        assert_eq!(raw.n_cols(), 28);
        assert_eq!(hist.unwrap().n_rows(), 156);

        // 2. Covariance hits curated directly (closure NOT invoked!)
        let (cov, delta) = wc
            .get_factor_covariance_for_date(156, today, &market, |_| {
                panic!("curated covariance should bypass compute_cov")
            })
            .await
            .unwrap();
        assert_eq!(cov.dim(), 28);
        assert!((delta - 0.0715).abs() < 1e-12);

        // 3. Event returns matrix hits curated
        let ev = wc
            .get_event_returns_matrix_for_registry(&reg, "ev-v1", &market)
            .await
            .unwrap();
        assert_eq!(ev.event_ids.len(), 2);

        // 4. Regime indicators hits curated and slices to requested 52 weeks
        let regime = wc
            .get_regime_indicators_for_date(52, today, &market)
            .await
            .unwrap();
        assert_eq!(regime.n_rows(), 52);
        assert_eq!(regime.n_cols(), 3);

        // 5. Display FX rates hits curated when as_of = None
        let fx = wc
            .get_display_fx_rates_for_today(None, today, &market)
            .await;
        assert_eq!(fx.source, "curated-nightly");
        assert!((fx.rates["JPY"] - 153.25).abs() < 1e-9);
        assert!((fx.rates["GBP"] - 0.785).abs() < 1e-9);
        assert!((fx.rates["SGD"] - 1.315).abs() < 1e-9);
        assert!((fx.rates["HKD"] - 7.791).abs() < 1e-9);

        // 6. FRED macro curves loaded once and cached by as_of_date
        let fred1 = wc.get_fred_macro_curves().await.unwrap();
        let fred2 = wc.get_fred_macro_curves().await.unwrap();
        assert_eq!(fred1.columns, fred2.columns);
        assert_eq!(fred1.dates.len(), 2);
        assert_eq!(fred_loads.load(Ordering::SeqCst), 1);

        // ZERO live MarketDataProvider calls across all 6 surfaces, and ONLY 1 manifest read!
        assert_eq!(weekly_calls.load(Ordering::SeqCst), 0);
        assert_eq!(daily_calls.load(Ordering::SeqCst), 0);
        assert_eq!(manifest_loads.load(Ordering::SeqCst), 1);

        // Historical as_of = Some(...) skips curated FX and queries live market
        let hist_fx = wc
            .get_display_fx_rates_for_today(Some(d(2026, 10, 15)), today, &market)
            .await;
        assert_eq!(hist_fx.source, DISPLAY_FX_SOURCE);
        assert!((hist_fx.rates["SGD"] - 1.3106).abs() < 1e-9);
        assert!((hist_fx.rates["HKD"] - 7.7878).abs() < 1e-9);
        assert_eq!(daily_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn stale_manifest_falls_back_to_live_but_still_reuses_version_matched_event_matrix() {
        let reg = two_event_registry();
        let store = Arc::new(InMemoryCuratedFactorStore::new());
        // Published 2026-11-01 -> stale by >5 days when today = 2026-12-20!
        let bundle = make_curated_bundle("2026-11-01", &reg, "ev-v1", true);
        store.publish_snapshot(&bundle).await.unwrap();

        let persistent = Arc::new(InMemoryCache::new());
        let wc = WarmCache::new(Some(persistent.clone())).set_curated_store(store);
        let weekly_calls = Arc::new(AtomicUsize::new(0));
        let daily_calls = Arc::new(AtomicUsize::new(0));
        let market = ZeroCallMarket {
            weekly_calls: weekly_calls.clone(),
            daily_calls: daily_calls.clone(),
        };
        let stale_today = d(2026, 12, 20);

        // Status reports "stale"
        let status = wc
            .curated_factor_status_for_date(stale_today)
            .await
            .unwrap();
        assert_eq!(status.status, "stale");

        // Event matrix STILL reuses curated snapshot with ZERO live calls and ZERO GCS event cache hits!
        let ev = wc
            .get_event_returns_matrix_for_registry(&reg, "ev-v1", &market)
            .await
            .unwrap();
        assert_eq!(ev.event_ids.len(), 2);
        assert_eq!(daily_calls.load(Ordering::SeqCst), 0);
        assert_eq!(weekly_calls.load(Ordering::SeqCst), 0);

        // Factor returns fall back to live market (80 prices -> 79 return rows)
        let (raw, hist) = wc
            .get_factor_returns_with_history_for_date(156, stale_today, &market)
            .await
            .unwrap();
        assert_eq!(raw.n_rows(), 79);
        assert!(hist.is_some());
        assert_eq!(weekly_calls.load(Ordering::SeqCst), 1);

        // Covariance falls back to compute_cov closure (invoked!)
        let cov_invoked = Arc::new(AtomicUsize::new(0));
        let ci = cov_invoked.clone();
        let (_cov, delta) = wc
            .get_factor_covariance_for_date(156, stale_today, &market, move |r| {
                ci.fetch_add(1, Ordering::SeqCst);
                Ok((
                    CovarianceMatrix {
                        factors: r.columns.clone(),
                        data: vec![vec![0.0002; r.n_cols()]; r.n_cols()],
                    },
                    0.33,
                ))
            })
            .await
            .unwrap();
        assert_eq!(cov_invoked.load(Ordering::SeqCst), 1);
        assert!((delta - 0.33).abs() < 1e-12);

        // Regime indicators fall back to live market (1 row with VIX=21.0)
        let regime = wc
            .get_regime_indicators_for_date(52, stale_today, &market)
            .await
            .unwrap();
        assert_eq!(regime.n_rows(), 1);
        assert!((regime.rows[0][0] - 21.0).abs() < 1e-12);
        assert_eq!(weekly_calls.load(Ordering::SeqCst), 2);

        // Display FX falls back to live market (JPY=150.0, source=DISPLAY_FX_SOURCE)
        let fx = wc
            .get_display_fx_rates_for_today(None, stale_today, &market)
            .await;
        assert_eq!(fx.source, DISPLAY_FX_SOURCE);
        assert!((fx.rates["JPY"] - 150.0).abs() < 1e-9);
        assert_eq!(daily_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn incomplete_curated_fx_and_incomplete_live_factors_degrade_and_never_poison_cache() {
        let reg = two_event_registry();
        let store = Arc::new(InMemoryCuratedFactorStore::new());
        // Missing GBP in curated display FX -> must fall back to live FX!
        let bundle = make_curated_bundle("2026-12-10", &reg, "ev-v1", false);
        store.publish_snapshot(&bundle).await.unwrap();

        let wc_fx = WarmCache::with_curated_store(store);
        let weekly_calls = Arc::new(AtomicUsize::new(0));
        let daily_calls = Arc::new(AtomicUsize::new(0));
        let market = ZeroCallMarket {
            weekly_calls,
            daily_calls: daily_calls.clone(),
        };
        let fx = wc_fx
            .get_display_fx_rates_for_today(None, d(2026, 12, 11), &market)
            .await;
        assert_eq!(fx.source, DISPLAY_FX_SOURCE);
        assert!(fx.rates.contains_key("GBP"));
        assert_eq!(daily_calls.load(Ordering::SeqCst), 1);

        // Status without curated store -> None; with empty curated store -> Some("unavailable")
        let wc_none = WarmCache::default();
        assert!(wc_none.curated_factor_status().await.is_none());
        assert!(wc_none.get_fred_macro_curves().await.is_none());

        let wc_empty = WarmCache::with_curated_store(Arc::new(InMemoryCuratedFactorStore::new()));
        let empty_status = wc_empty
            .curated_factor_status_for_date(d(2026, 12, 11))
            .await
            .unwrap();
        assert_eq!(empty_status.status, "unavailable");

        // Incomplete live factor fetch (< 28 columns) must NOT be memoized!
        struct PartialColumnMarket {
            calls: Arc<AtomicUsize>,
        }
        #[async_trait]
        impl MarketDataProvider for PartialColumnMarket {
            async fn fetch_weekly_prices(
                &self,
                _tickers: &[String],
                _start: Option<NaiveDate>,
                _end: Option<NaiveDate>,
                _lookback_weeks: Option<usize>,
            ) -> Result<TimeSeriesMatrix> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                let mut full = make_weekly_factor_prices(70, d(2024, 1, 1));
                if n == 1 {
                    // Drop last column -> 27 cols (< 28), still >= 52 complete rows!
                    full.columns.pop();
                    for row in &mut full.rows {
                        row.pop();
                    }
                }
                Ok(full)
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

        let live_calls = Arc::new(AtomicUsize::new(0));
        let partial_market = PartialColumnMarket {
            calls: live_calls.clone(),
        };
        let md = d(2026, 12, 11);
        let (r1, h1) = wc_none
            .get_factor_returns_with_history_for_date(156, md, &partial_market)
            .await
            .unwrap();
        assert_eq!(r1.n_cols(), 27);
        assert!(h1.is_some());
        assert_eq!(live_calls.load(Ordering::SeqCst), 1);

        // Second call retries because 27-column live fetch was NOT cached!
        let (r2, h2) = wc_none
            .get_factor_returns_with_history_for_date(156, md, &partial_market)
            .await
            .unwrap();
        assert_eq!(r2.n_cols(), 28);
        assert!(h2.is_some());
        assert_eq!(live_calls.load(Ordering::SeqCst), 2);

        // Third call hits cache (28-column healthy fetch WAS cached)!
        let (r3, _) = wc_none
            .get_factor_returns_with_history_for_date(156, md, &partial_market)
            .await
            .unwrap();
        assert_eq!(r3.n_cols(), 28);
        assert_eq!(live_calls.load(Ordering::SeqCst), 2);
    }

    const SNAPSHOT_AS_OF: &str = "2026-12-10";
    const SNAPSHOT_FILES_WITH_FALLBACK: [&str; 4] = [
        ARTIFACT_FACTOR_RETURNS_WEEKLY,
        ARTIFACT_FACTOR_COV_156W,
        ARTIFACT_REGIME_INDICATORS,
        ARTIFACT_DISPLAY_FX_RATES,
    ];

    /// What each store with a live fallback handed out. The stand-in market has 79 weekly
    /// returns and one regime row; a covariance that had to be computed consists of zeros and
    /// reports the number of weekly returns it was computed from as its delta.
    #[derive(Debug, PartialEq)]
    struct Used {
        returns_rows: usize,
        first_variance: f64,
        covariance_delta: f64,
        regime_rows: usize,
        fx_source: String,
    }

    impl Used {
        fn live() -> Self {
            Self {
                returns_rows: 79,
                first_variance: 0.0,
                covariance_delta: 79.0,
                regime_rows: 1,
                fx_source: DISPLAY_FX_SOURCE.to_string(),
            }
        }

        fn snapshot() -> Self {
            Self {
                returns_rows: 156,
                first_variance: 0.0005,
                covariance_delta: 0.0715,
                regime_rows: 52,
                fx_source: "curated-nightly".to_string(),
            }
        }
    }

    async fn used_by(wc: &WarmCache) -> Used {
        let today = d(2026, 12, 11);
        let market = ZeroCallMarket {
            weekly_calls: Arc::default(),
            daily_calls: Arc::default(),
        };
        let (returns, _) = wc
            .get_factor_returns_with_history_for_date(156, today, &market)
            .await
            .unwrap();
        let (covariance, covariance_delta) = wc
            .get_factor_covariance_for_date(156, today, &market, covariance_from_rows)
            .await
            .unwrap();
        let regime = wc
            .get_regime_indicators_for_date(52, today, &market)
            .await
            .unwrap();
        let fx = wc
            .get_display_fx_rates_for_today(None, today, &market)
            .await;
        Used {
            returns_rows: returns.n_rows(),
            first_variance: covariance.data[0][0],
            covariance_delta,
            regime_rows: regime.n_rows(),
            fx_source: fx.source,
        }
    }

    fn covariance_from_rows(raw: &TimeSeriesMatrix) -> Result<(CovarianceMatrix, f64)> {
        Ok((
            CovarianceMatrix {
                factors: raw.columns.clone(),
                data: vec![vec![0.0; raw.n_cols()]; raw.n_cols()],
            },
            raw.n_rows() as f64,
        ))
    }

    async fn published_snapshot() -> InMemoryCuratedFactorStore {
        let store = InMemoryCuratedFactorStore::new();
        store
            .publish_snapshot(&make_curated_bundle(
                SNAPSHOT_AS_OF,
                &two_event_registry(),
                "ev-v1",
                true,
            ))
            .await
            .unwrap();
        store
    }

    /// Also returns the counter of the loads of the files that have a live fallback.
    fn counting_cache(inner: InMemoryCuratedFactorStore) -> (WarmCache, Arc<AtomicUsize>) {
        let fallback_loads = Arc::new(AtomicUsize::new(0));
        let wc = WarmCache::with_curated_store(Arc::new(CountingCuratedStore {
            inner,
            manifest_loads: Arc::default(),
            fred_loads: Arc::default(),
            fallback_loads: fallback_loads.clone(),
        }));
        (wc, fallback_loads)
    }

    /// Makes every read of `path` fail and returns the bytes that repair it.
    fn break_object(store: &InMemoryCuratedFactorStore, path: &str) -> Vec<u8> {
        let healthy = store.object_bytes(path).unwrap();
        store.put_raw_bytes(path, b"{".to_vec());
        healthy
    }

    /// Ends every waiting time for the snapshot now.
    fn expire_snapshot_waits(wc: &WarmCache) {
        fn expire<T>(file: &SnapshotFile<T>) {
            if let Some(entry) = file.entry.write().unwrap().as_mut() {
                entry.retry_at = Instant::now();
            }
        }
        if let Some((expires_at, _)) = wc.manifest_cache.write().unwrap().as_mut() {
            *expires_at = Instant::now();
        }
        expire(&wc.curated_returns);
        expire(&wc.curated_covariance);
        expire(&wc.curated_regime);
        expire(&wc.curated_display_fx);
    }

    #[tokio::test]
    async fn a_snapshot_that_becomes_readable_replaces_live_data_in_every_store() {
        let store = published_snapshot().await;
        let healthy = break_object(&store, &latest_manifest_object_path());
        let wc = WarmCache::with_curated_store(Arc::new(store.clone()));
        assert_eq!(used_by(&wc).await, Used::live());

        store.put_raw_bytes(latest_manifest_object_path(), healthy);
        expire_snapshot_waits(&wc);

        assert_eq!(used_by(&wc).await, Used::snapshot());
    }

    #[tokio::test]
    async fn snapshot_files_that_failed_are_read_again() {
        let store = published_snapshot().await;
        let broken = SNAPSHOT_FILES_WITH_FALLBACK.map(|file| {
            let path = snapshot_object_path(SNAPSHOT_AS_OF, file);
            let healthy = break_object(&store, &path);
            (path, healthy)
        });
        let wc = WarmCache::with_curated_store(Arc::new(store.clone()));
        assert_eq!(used_by(&wc).await, Used::live());

        for (path, healthy) in broken {
            store.put_raw_bytes(path, healthy);
        }
        expire_snapshot_waits(&wc);

        assert_eq!(used_by(&wc).await, Used::snapshot());
    }

    #[tokio::test]
    async fn the_next_nightly_snapshot_replaces_every_file_of_the_previous_one() {
        let store = published_snapshot().await;
        let wc = WarmCache::with_curated_store(Arc::new(store.clone()));
        assert_eq!(used_by(&wc).await, Used::snapshot());

        let mut next = make_curated_bundle("2026-12-11", &two_event_registry(), "ev-v1", true);
        next.factor_returns_weekly.dates.truncate(100);
        next.factor_returns_weekly.rows.truncate(100);
        next.factor_cov_156w.data[0][0] = 0.0009;
        next.manifest.shrinkage_delta = Some(0.05);
        let regime = next.regime_indicators.as_mut().unwrap();
        regime.dates.truncate(40);
        regime.rows.truncate(40);
        next.display_fx_rates.as_mut().unwrap().source = "next-night".to_string();
        store.publish_snapshot(&next).await.unwrap();
        expire_snapshot_waits(&wc);

        assert_eq!(
            used_by(&wc).await,
            Used {
                returns_rows: 100,
                first_variance: 0.0009,
                covariance_delta: 0.05,
                regime_rows: 40,
                fx_source: "next-night".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn incomplete_snapshot_files_are_not_used() {
        let mut bundle = make_curated_bundle(SNAPSHOT_AS_OF, &two_event_registry(), "ev-v1", false);
        let one_factor = factor_names()[..1].to_vec();
        bundle.factor_returns_weekly = bundle
            .factor_returns_weekly
            .select_columns(&one_factor, false);
        bundle.factor_cov_156w = CovarianceMatrix {
            factors: one_factor,
            data: vec![vec![0.0005]],
        };
        bundle.regime_indicators = Some(TimeSeriesMatrix::empty());
        let store = InMemoryCuratedFactorStore::new();
        store.publish_snapshot(&bundle).await.unwrap();

        let wc = WarmCache::with_curated_store(Arc::new(store));
        assert_eq!(used_by(&wc).await, Used::live());
    }

    #[tokio::test]
    async fn each_snapshot_file_is_loaded_once_until_the_cache_is_cleared() {
        let (wc, fallback_loads) = counting_cache(published_snapshot().await);

        let (one, other) = tokio::join!(used_by(&wc), used_by(&wc));
        assert_eq!((one, other), (Used::snapshot(), Used::snapshot()));
        assert_eq!(used_by(&wc).await, Used::snapshot());
        assert_eq!(fallback_loads.load(Ordering::SeqCst), 4);

        wc.clear();
        assert_eq!(used_by(&wc).await, Used::snapshot());
        assert_eq!(fallback_loads.load(Ordering::SeqCst), 8);
    }

    #[tokio::test]
    async fn a_failed_manifest_refresh_keeps_the_known_snapshot() {
        let store = published_snapshot().await;
        let wc = WarmCache::with_curated_store(Arc::new(store.clone()));
        let today = d(2026, 12, 11);
        assert_eq!(used_by(&wc).await, Used::snapshot());

        break_object(&store, &latest_manifest_object_path());
        expire_snapshot_waits(&wc);
        assert_eq!(
            wc.curated_factor_status_for_date(today)
                .await
                .unwrap()
                .status,
            "active"
        );
        assert_eq!(used_by(&wc).await, Used::snapshot());
        let (next_try, _) = wc.manifest_cache.read().unwrap().clone().unwrap();
        let longest_wait = Duration::from_secs(CURATED_MANIFEST_TTL_ERROR_SECONDS);
        assert!(next_try <= Instant::now() + longest_wait);

        // A withdrawn snapshot is no failure: nothing of it may be used any more.
        store.remove_object(&latest_manifest_object_path());
        expire_snapshot_waits(&wc);
        assert_eq!(
            wc.curated_factor_status_for_date(today)
                .await
                .unwrap()
                .status,
            "unavailable"
        );
        assert_eq!(used_by(&wc).await, Used::live());
    }

    #[tokio::test]
    async fn an_unreadable_snapshot_file_is_not_requested_by_every_call() {
        let inner = published_snapshot().await;
        for file in SNAPSHOT_FILES_WITH_FALLBACK {
            break_object(&inner, &snapshot_object_path(SNAPSHOT_AS_OF, file));
        }
        let (wc, fallback_loads) = counting_cache(inner);

        for _ in 0..3 {
            assert_eq!(used_by(&wc).await, Used::live());
        }
        assert_eq!(fallback_loads.load(Ordering::SeqCst), 4);

        expire_snapshot_waits(&wc);
        assert_eq!(used_by(&wc).await, Used::live());
        assert_eq!(fallback_loads.load(Ordering::SeqCst), 8);
    }

    #[tokio::test]
    async fn factor_returns_name_the_snapshot_they_came_from() {
        let store = published_snapshot().await;
        let wc = WarmCache::with_curated_store(Arc::new(store.clone()));
        let market = ZeroCallMarket {
            weekly_calls: Arc::default(),
            daily_calls: Arc::default(),
        };
        let today = d(2026, 12, 11);
        let backdated_end = d(2025, 6, 2);

        let current = wc
            .get_sourced_factor_returns_for_date(156, today, &market)
            .await
            .unwrap();
        let backdated = wc
            .get_sourced_vintage_factor_returns(156, backdated_end, &market)
            .await
            .unwrap();
        assert_eq!(current.snapshot_as_of.as_deref(), Some(SNAPSHOT_AS_OF));
        assert_eq!(backdated.snapshot_as_of.as_deref(), Some(SNAPSHOT_AS_OF));
        assert_eq!(market.weekly_calls.load(Ordering::SeqCst), 0);

        break_object(
            &store,
            &snapshot_object_path(SNAPSHOT_AS_OF, ARTIFACT_FACTOR_RETURNS_WEEKLY),
        );
        wc.clear();
        let current = wc
            .get_sourced_factor_returns_for_date(156, today, &market)
            .await
            .unwrap();
        let backdated = wc
            .get_sourced_vintage_factor_returns(156, backdated_end, &market)
            .await
            .unwrap();
        assert_eq!(current.snapshot_as_of, None);
        assert_eq!(backdated.snapshot_as_of, None);
        assert_eq!(market.weekly_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_covariance_of_live_returns_is_not_kept_for_the_snapshot() {
        let store = published_snapshot().await;
        break_object(
            &store,
            &snapshot_object_path(SNAPSHOT_AS_OF, ARTIFACT_FACTOR_COV_156W),
        );
        let manifest = break_object(&store, &latest_manifest_object_path());
        let wc = WarmCache::with_curated_store(Arc::new(store.clone()));
        assert_eq!(used_by(&wc).await.covariance_delta, 79.0);

        store.put_raw_bytes(latest_manifest_object_path(), manifest);
        expire_snapshot_waits(&wc);
        assert_eq!(used_by(&wc).await.covariance_delta, 156.0);
    }

    #[tokio::test]
    async fn covariance_is_computed_once_from_the_snapshot_returns_when_only_its_file_fails() {
        let store = published_snapshot().await;
        break_object(
            &store,
            &snapshot_object_path(SNAPSHOT_AS_OF, ARTIFACT_FACTOR_COV_156W),
        );
        let wc = WarmCache::with_curated_store(Arc::new(store));
        let market = ZeroCallMarket {
            weekly_calls: Arc::default(),
            daily_calls: Arc::default(),
        };
        let computed = AtomicUsize::new(0);

        for _ in 0..2 {
            let (_, delta) = wc
                .get_factor_covariance_for_date(156, d(2026, 12, 11), &market, |raw| {
                    computed.fetch_add(1, Ordering::SeqCst);
                    covariance_from_rows(raw)
                })
                .await
                .unwrap();
            assert!((delta - 156.0).abs() < 1e-12);
        }

        assert_eq!(computed.load(Ordering::SeqCst), 1);
        assert_eq!(market.weekly_calls.load(Ordering::SeqCst), 0);
    }
}
